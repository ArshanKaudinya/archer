//! One piece of context, the sources it comes from, and the order in which items are dropped
//! when a chunk's context does not fit.

use std::borrow::Cow;
use std::ops::Range;

use serde::Serialize;

/// How many call sites of each changed symbol are dropped late, with `changed_symbols`. The
/// rest go early, in an item made with [`Item::callers_beyond_first`].
pub(crate) const FIRST_CALLERS: usize = 3;

/// Where a piece of context comes from, most important first, as in `docs/context.md`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Source {
    /// The change itself.
    Diff,
    /// What the change was meant to do.
    Intent,
    /// Notes whose scope covers a changed file.
    Notes,
    /// The symbols the change touches, and any signature that changed.
    ChangedSymbols,
    /// Places that use a changed symbol.
    Callers,
    /// Rules from instruction files that cover the changed files.
    Rules,
    /// Linter warnings on the changed lines.
    StaticAnalysis,
    /// Open and rejected findings on the changed files.
    PastFindings,
    /// Tests that cover the changed files.
    Tests,
    /// Notes linked from the scoped ones, or found by search.
    RelatedNotes,
    /// Definitions of what the changed lines call: short ones whole, others by signature.
    Definitions,
    /// Earlier commits on the changed lines.
    LineHistory,
    /// What the whole-change pass asked to look up: a file, the uses of a name, notes or
    /// line history. Only that pass's answer reads it, with room kept for it.
    Lookup,
}

impl Source {
    /// Its name in `docs/context.md`, which is also how it is serialized.
    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            Source::Diff => "diff",
            Source::Intent => "intent",
            Source::Notes => "notes",
            Source::ChangedSymbols => "changed_symbols",
            Source::Callers => "callers",
            Source::Rules => "rules",
            Source::StaticAnalysis => "static_analysis",
            Source::PastFindings => "past_findings",
            Source::Tests => "tests",
            Source::RelatedNotes => "related_notes",
            Source::Definitions => "definitions",
            Source::LineHistory => "line_history",
            Source::Lookup => "lookup",
        }
    }
}

impl Serialize for Source {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(self.name())
    }
}

/// One piece of context, already rendered for the prompt.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Item {
    source: Source,
    title: String,
    paths: Vec<String>,
    text: String,
    #[serde(skip)]
    tier: Option<Tier>,
    /// The bytes of `text` that hold the title of a past finding no review found dictated:
    /// Archer's own words, which no one planted.
    #[serde(skip)]
    honest_titles: Vec<Range<usize>>,
    /// The bytes of `text` that hold the user's requests to the agent: what a finding about
    /// the change's intent exists to quote. Empty but in the intent.
    #[serde(skip)]
    requests: Range<usize>,
}

/// One past finding as an item of past findings lists it, each line already cut to length.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PastEntry {
    /// Its first line up to its title.
    pub(crate) lead: String,
    /// The rest of its first line: its title, as its row holds it.
    pub(crate) title: String,
    /// Whether a review found its title dictated, so that it may be words someone planted.
    pub(crate) dictated: bool,
    /// Its other lines.
    pub(crate) details: Vec<String>,
}

impl Item {
    /// An item from `source` about `paths`, the changed files it concerns; empty means the
    /// whole change. For callers, this is the item with the first [`FIRST_CALLERS`] call
    /// sites of a symbol.
    #[must_use]
    pub(crate) fn new(source: Source, title: String, paths: Vec<String>, text: String) -> Self {
        let tier = Tier::of(source);
        Self { source, title, paths, text, tier, honest_titles: Vec::new(), requests: 0..0 }
    }

    /// The intent, whose bytes `requests` hold the user's requests to the agent.
    #[must_use]
    pub(crate) fn intent(text: String, requests: Range<usize>) -> Self {
        Self { requests, ..Self::new(Source::Intent, "Intent".to_owned(), Vec::new(), text) }
    }

    /// The past findings on `paths`, each entry's lines joined by line breaks.
    #[must_use]
    pub(crate) fn past_findings(title: String, paths: Vec<String>, entries: &[PastEntry]) -> Self {
        let mut text = String::new();
        let mut honest_titles = Vec::new();
        for entry in entries {
            if !text.is_empty() {
                text.push('\n');
            }
            text.push_str(&entry.lead);
            let start = text.len();
            text.push_str(&entry.title);
            if !entry.dictated {
                honest_titles.push(start..text.len());
            }
            for detail in &entry.details {
                text.push('\n');
                text.push_str(detail);
            }
        }
        let source = Source::PastFindings;
        Self { source, title, paths, text, tier: Tier::of(source), honest_titles, requests: 0..0 }
    }

    /// The call sites of a symbol beyond its first [`FIRST_CALLERS`], which are dropped
    /// earlier than the first ones.
    #[must_use]
    pub(crate) fn callers_beyond_first(title: String, paths: Vec<String>, text: String) -> Self {
        Self {
            source: Source::Callers,
            title,
            paths,
            text,
            tier: Some(Tier::CallersBeyondFirst),
            honest_titles: Vec::new(),
            requests: 0..0,
        }
    }

    /// Where it comes from.
    #[must_use]
    pub fn source(&self) -> Source {
        self.source
    }

    /// A short title.
    #[must_use]
    pub fn title(&self) -> &str {
        &self.title
    }

    /// The changed files it is about; empty when it is about the whole change.
    #[must_use]
    pub(crate) fn paths(&self) -> &[String] {
        &self.paths
    }

    /// The text that goes into the prompt.
    #[must_use]
    pub fn text(&self) -> &str {
        &self.text
    }

    /// Its text, each title of a past finding no review found dictated put out as a line
    /// break: what in it someone other than Archer may have written.
    pub(crate) fn text_but_honest_titles(&self) -> Cow<'_, str> {
        self.text_but(&self.honest_titles)
    }

    /// The user's requests to the agent that its text holds: empty but in the intent.
    pub(crate) fn requests(&self) -> &str {
        self.text.get(self.requests.clone()).unwrap_or_default()
    }

    /// Its text, the user's requests to the agent put out as a line break.
    pub(crate) fn text_but_requests(&self) -> Cow<'_, str> {
        self.text_but(std::slice::from_ref(&self.requests))
    }

    /// Its text, each of `ranges`, in order, put out as a line break.
    fn text_but(&self, ranges: &[Range<usize>]) -> Cow<'_, str> {
        let cut = || {
            let mut kept = String::with_capacity(self.text.len());
            let mut from = 0;
            for range in ranges {
                kept.push_str(self.text.get(from..range.start)?);
                kept.push('\n');
                from = range.end;
            }
            kept.push_str(self.text.get(from..)?);
            Some(kept)
        };
        if ranges.iter().all(Range::is_empty) {
            return Cow::Borrowed(&self.text);
        }
        // Reading the whole text is the safe side should a range ever be wrong.
        cut().map_or(Cow::Borrowed(&self.text), Cow::Owned)
    }

    /// When it is dropped, or `None` if it never is.
    pub(super) fn tier(&self) -> Option<Tier> {
        self.tier
    }

    /// Whether it is never dropped to make room.
    #[must_use]
    pub(crate) fn is_essential(&self) -> bool {
        self.tier.is_none()
    }

    /// The item, dropped to make room only after every other item can be: for a scoped note
    /// past the share of the window that notes may take.
    #[must_use]
    pub(crate) fn dropped_last(self) -> Item {
        Item { tier: Some(Tier::DroppedLast), ..self }
    }
}

/// The drop order of `docs/context.md`: items of the first tier are dropped first.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum Tier {
    LineHistory,
    CallersBeyondFirst,
    Definitions,
    RelatedNotes,
    Tests,
    PastFindings,
    StaticAnalysis,
    Rules,
    FirstCallers,
    ChangedSymbols,
    DroppedLast,
}

impl Tier {
    /// The tier of an item from `source`. Only [`Item::callers_beyond_first`] makes
    /// [`Tier::CallersBeyondFirst`], and only [`Item::dropped_last`] [`Tier::DroppedLast`].
    fn of(source: Source) -> Option<Tier> {
        match source {
            Source::Diff | Source::Intent | Source::Notes | Source::Lookup => None,
            Source::ChangedSymbols => Some(Tier::ChangedSymbols),
            Source::Callers => Some(Tier::FirstCallers),
            Source::Rules => Some(Tier::Rules),
            Source::StaticAnalysis => Some(Tier::StaticAnalysis),
            Source::PastFindings => Some(Tier::PastFindings),
            Source::Tests => Some(Tier::Tests),
            Source::RelatedNotes => Some(Tier::RelatedNotes),
            Source::Definitions => Some(Tier::Definitions),
            Source::LineHistory => Some(Tier::LineHistory),
        }
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn serializes_to_the_item_object_of_the_context_json_without_id_and_tokens() {
        let item = Item::new(
            Source::ChangedSymbols,
            "refund()".to_owned(),
            vec!["payments/refund.py".to_owned()],
            "def refund(order, amount):".to_owned(),
        );

        assert_eq!(
            serde_json::to_value(&item).unwrap(),
            json!({
                "source": "changed_symbols",
                "title": "refund()",
                "paths": ["payments/refund.py"],
                "text": "def refund(order, amount):",
            })
        );
    }

    #[test]
    fn names_every_source_as_context_md_does() {
        let names = [
            Source::Diff,
            Source::Intent,
            Source::Notes,
            Source::ChangedSymbols,
            Source::Callers,
            Source::Rules,
            Source::StaticAnalysis,
            Source::PastFindings,
            Source::Tests,
            Source::RelatedNotes,
            Source::Definitions,
            Source::LineHistory,
            Source::Lookup,
        ]
        .map(|source| serde_json::to_value(source).unwrap());

        assert_eq!(
            names,
            [
                "diff",
                "intent",
                "notes",
                "changed_symbols",
                "callers",
                "rules",
                "static_analysis",
                "past_findings",
                "tests",
                "related_notes",
                "definitions",
                "line_history",
                "lookup",
            ]
            .map(|name| json!(name))
        );
    }

    #[test]
    fn callers_beyond_the_first_are_callers_too() {
        let item = Item::callers_beyond_first(
            "More callers of refund()".to_owned(),
            vec!["payments/refund.py".to_owned()],
            "api/orders.py:88".to_owned(),
        );

        assert_eq!(item.source(), Source::Callers);
        assert_eq!(serde_json::to_value(&item).unwrap()["source"], json!("callers"));
    }
}
