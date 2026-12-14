//! Deciding which items of a chunk's context fit the model's context window.

use std::cmp::Reverse;

use serde::Serialize;

use super::item::{Item, Tier};
use super::token_ratio::TokenRatio;

/// The share of the window left spare, as one part in this many.
const SPARE_PARTS: u64 = 20;

/// What one model call has room for.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Window {
    /// The model's context window in tokens, shared by the prompt and the answer.
    pub(crate) context_tokens: u32,
    /// The tokens kept for the answer.
    pub(crate) answer_tokens: u32,
    /// How many bytes of prompt make a token for the model.
    pub(crate) ratio: TokenRatio,
}

impl Window {
    /// The tokens the prompt may take: the window less 5% spare, rounded up, and the answer.
    #[must_use]
    pub(crate) fn prompt_capacity(&self) -> u64 {
        let window = u64::from(self.context_tokens);
        (window - window.div_ceil(SPARE_PARTS)).saturating_sub(u64::from(self.answer_tokens))
    }
}

/// One chunk's prompt, before its context is fitted.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Chunk<'a> {
    /// The bytes of the system prompt and the diff's delimiters.
    pub(crate) fixed_bytes: usize,
    /// The bytes of the chunk's rendered diff.
    pub(crate) diff_bytes: usize,
    /// The items that apply to the chunk, each source's most relevant first.
    pub(crate) items: &'a [Item],
    /// The bytes an item takes in the prompt, its delimiters included.
    pub(crate) item_bytes: fn(&Item) -> usize,
}

/// The items of a chunk that fit, as indexes into [`Chunk::items`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Packed {
    /// The items kept, in prompt order: by source, most important first, then as given.
    pub(crate) kept: Vec<usize>,
    /// The items left out, in the order they were dropped.
    pub(crate) dropped: Vec<Dropped>,
    /// The tokens of the whole prompt: fixed parts, diff and the items kept.
    pub(crate) prompt_tokens: u64,
}

/// An item left out of a chunk.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Dropped {
    /// Its index in [`Chunk::items`].
    pub(crate) item: usize,
    /// Why it was left out.
    pub(crate) reason: DropReason,
}

/// Why an item was left out of a chunk.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum DropReason {
    /// The window had no room for it.
    OverBudget,
}

/// The diff, the intent and the scoped notes alone do not fit the window, so the chunk must
/// be split further.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Overflow {
    /// The tokens of the parts that are never dropped.
    pub(crate) essential_tokens: u64,
    /// The tokens the prompt may take.
    pub(crate) capacity_tokens: u64,
}

/// Fits `chunk`'s items into `window`, dropping them in the order of `docs/context.md` and,
/// within a source, the last given first, until the prompt fits.
///
/// # Errors
///
/// [`Overflow`] if the items that are never dropped do not fit even alone.
pub(crate) fn pack(window: &Window, chunk: &Chunk<'_>) -> Result<Packed, Overflow> {
    let ratio = window.ratio;
    let capacity_tokens = window.prompt_capacity();
    let tokens: Vec<u64> =
        chunk.items.iter().map(|item| ratio.tokens((chunk.item_bytes)(item))).collect();

    let mut droppable: Vec<(Tier, usize)> = Vec::new();
    let mut essential_tokens = ratio.tokens(chunk.fixed_bytes) + ratio.tokens(chunk.diff_bytes);
    for (index, item) in chunk.items.iter().enumerate() {
        match item.tier() {
            Some(tier) => droppable.push((tier, index)),
            None => essential_tokens += tokens[index],
        }
    }
    if essential_tokens > capacity_tokens {
        return Err(Overflow { essential_tokens, capacity_tokens });
    }

    let mut prompt_tokens =
        essential_tokens + droppable.iter().map(|&(_, index)| tokens[index]).sum::<u64>();
    droppable.sort_by_key(|&(tier, index)| (tier, Reverse(index)));
    let mut dropped = Vec::new();
    for (_, index) in droppable {
        if prompt_tokens <= capacity_tokens {
            break;
        }
        prompt_tokens -= tokens[index];
        dropped.push(Dropped { item: index, reason: DropReason::OverBudget });
    }

    let mut kept: Vec<usize> = (0..chunk.items.len())
        .filter(|index| !dropped.iter().any(|dropped| dropped.item == *index))
        .collect();
    kept.sort_by_key(|&index| chunk.items[index].source());
    Ok(Packed { kept, dropped, prompt_tokens })
}

/// The most tokens of diff one chunk may hold. Half of what the prompt has room for after its
/// fixed parts, because a diff's context is usually about as long as the diff, and a smaller
/// diff reviewed with its context finds more than a larger one reviewed without.
#[must_use]
pub(crate) fn diff_capacity(window: &Window, fixed_bytes: usize) -> u64 {
    window.prompt_capacity().saturating_sub(window.ratio.tokens(fixed_bytes)) / 2
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::context::item::Source;

    /// At the default three bytes per token, 300 bytes are 100 tokens.
    const HUNDRED_TOKENS: usize = 300;

    /// A window whose prompt may take exactly `prompt_tokens`: 20,000 tokens less 1,000
    /// spare and the answer.
    fn window(prompt_tokens: u32) -> Window {
        Window {
            context_tokens: 20_000,
            answer_tokens: 19_000 - prompt_tokens,
            ratio: TokenRatio::DEFAULT,
        }
    }

    fn item(source: Source, title: &str) -> Item {
        Item::new(source, title.to_owned(), Vec::new(), "x".repeat(HUNDRED_TOKENS))
    }

    fn callers_beyond_first(title: &str) -> Item {
        Item::callers_beyond_first(title.to_owned(), Vec::new(), "x".repeat(HUNDRED_TOKENS))
    }

    fn chunk(items: &[Item]) -> Chunk<'_> {
        Chunk {
            fixed_bytes: HUNDRED_TOKENS,
            diff_bytes: HUNDRED_TOKENS,
            items,
            item_bytes: |item| item.text().len(),
        }
    }

    fn titles(items: &[Item], indexes: impl IntoIterator<Item = usize>) -> Vec<&str> {
        indexes.into_iter().map(|index| items[index].title()).collect()
    }

    fn dropped_titles<'a>(items: &'a [Item], packed: &Packed) -> Vec<&'a str> {
        titles(items, packed.dropped.iter().map(|dropped| dropped.item))
    }

    /// One item of every droppable tier, given in prompt order.
    fn one_of_each() -> Vec<Item> {
        vec![
            item(Source::ChangedSymbols, "changed_symbols"),
            item(Source::Callers, "first callers"),
            callers_beyond_first("callers beyond first"),
            item(Source::Rules, "rules"),
            item(Source::StaticAnalysis, "static_analysis"),
            item(Source::PastFindings, "past_findings"),
            item(Source::Tests, "tests"),
            item(Source::RelatedNotes, "related_notes"),
            item(Source::Definitions, "definitions"),
            item(Source::LineHistory, "line_history"),
        ]
    }

    #[test]
    fn keeps_everything_that_fits_in_prompt_order() {
        let items = vec![
            item(Source::LineHistory, "line_history"),
            item(Source::Notes, "notes"),
            item(Source::Intent, "intent"),
            item(Source::Callers, "callers"),
        ];

        let packed = pack(&window(600), &chunk(&items)).unwrap();

        assert_eq!(
            titles(&items, packed.kept.iter().copied()),
            ["intent", "notes", "callers", "line_history"]
        );
        assert!(packed.dropped.is_empty());
        assert_eq!(packed.prompt_tokens, 600);
    }

    #[test]
    fn drops_each_tier_in_the_order_of_context_md() {
        let items = one_of_each();
        let expected = [
            "line_history",
            "definitions",
            "callers beyond first",
            "related_notes",
            "tests",
            "past_findings",
            "static_analysis",
            "rules",
            "first callers",
            "changed_symbols",
        ];

        for dropped in 1..=items.len() {
            let room = 200 + 100 * (items.len() - dropped);
            let packed = pack(&window(u32::try_from(room).unwrap()), &chunk(&items)).unwrap();

            assert_eq!(dropped_titles(&items, &packed), expected[..dropped]);
            assert_eq!(packed.prompt_tokens, u64::try_from(room).unwrap());
        }
    }

    #[test]
    fn drops_callers_beyond_the_first_three_early_and_the_first_three_late() {
        let items = vec![
            item(Source::Callers, "first callers of refund"),
            callers_beyond_first("more callers of refund"),
            item(Source::Rules, "rules"),
            item(Source::RelatedNotes, "related_notes"),
        ];

        let packed = pack(&window(300), &chunk(&items)).unwrap();

        assert_eq!(
            dropped_titles(&items, &packed),
            ["more callers of refund", "related_notes", "rules"]
        );
        assert_eq!(titles(&items, packed.kept.iter().copied()), ["first callers of refund"]);
    }

    #[test]
    fn drops_the_last_item_of_a_source_first() {
        let items = vec![
            item(Source::Tests, "most relevant test"),
            item(Source::Tests, "second test"),
            item(Source::Tests, "least relevant test"),
        ];

        let packed = pack(&window(300), &chunk(&items)).unwrap();

        assert_eq!(dropped_titles(&items, &packed), ["least relevant test", "second test"]);
        assert_eq!(titles(&items, packed.kept.iter().copied()), ["most relevant test"]);
    }

    #[test]
    fn keeps_the_diff_intent_and_scoped_notes_when_everything_else_goes() {
        let mut items = one_of_each();
        items.push(item(Source::Diff, "diff"));
        items.push(item(Source::Notes, "notes"));
        items.push(item(Source::Intent, "intent"));

        let packed = pack(&window(500), &chunk(&items)).unwrap();

        assert_eq!(titles(&items, packed.kept.iter().copied()), ["diff", "intent", "notes"]);
        assert_eq!(packed.dropped.len(), 10);
        assert!(packed.dropped.iter().all(|dropped| dropped.reason == DropReason::OverBudget));
        assert_eq!(packed.prompt_tokens, 500);
    }

    #[test]
    fn overflows_when_the_parts_never_dropped_do_not_fit_alone() {
        let items = vec![item(Source::Intent, "intent"), item(Source::Tests, "tests")];

        let result = pack(&window(299), &chunk(&items));

        assert_eq!(result, Err(Overflow { essential_tokens: 300, capacity_tokens: 299 }));
    }

    #[test]
    fn leaves_five_percent_of_the_window_spare_exactly() {
        let items = vec![item(Source::Tests, "tests")];
        let at_the_limit =
            Window { context_tokens: 20_000, answer_tokens: 18_700, ratio: TokenRatio::DEFAULT };
        let one_over = Window { answer_tokens: 18_701, ..at_the_limit };

        let fits = pack(&at_the_limit, &chunk(&items)).unwrap();
        let does_not = pack(&one_over, &chunk(&items)).unwrap();

        assert_eq!((fits.prompt_tokens, fits.dropped.len()), (300, 0));
        assert_eq!(dropped_titles(&items, &does_not), ["tests"]);
    }

    #[test]
    fn rounds_the_spare_tokens_up() {
        let odd = Window { context_tokens: 20_001, answer_tokens: 0, ratio: TokenRatio::DEFAULT };

        assert_eq!(odd.prompt_capacity(), 19_000);
    }

    #[test]
    fn gives_the_diff_half_of_the_room_left_by_the_fixed_parts() {
        assert_eq!(diff_capacity(&window(1000), HUNDRED_TOKENS), 450);
        assert_eq!(diff_capacity(&window(50), HUNDRED_TOKENS), 0);
    }
}
