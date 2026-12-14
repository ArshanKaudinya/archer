//! Finding notes by the words they share with a query, for when they cannot be found by
//! meaning.

use std::collections::BTreeSet;
use std::ops::Bound;

use super::Note;

/// Shorter words, such as `a`, `is` or `id`, say too little to find a note by.
const MIN_WORD_CHARS: usize = 3;

/// Words of at least this many characters that differ only in their last
/// [`MAX_ENDING_CHARS`] match, as `refund`, `refunds` and `refunded` do, and `captured` and
/// `captures`; `cap` and `capture` do not.
const MIN_STEM_CHARS: usize = 4;
const MAX_ENDING_CHARS: usize = 2;

/// Words common enough in English to find almost every note.
const COMMON_WORDS: [&str; 32] = [
    "all", "and", "any", "are", "but", "can", "does", "for", "from", "had", "has", "have", "how",
    "into", "its", "not", "our", "should", "that", "the", "their", "then", "there", "this", "was",
    "were", "what", "when", "which", "who", "why", "with",
];

/// At most `k` of `notes` that share a word with `query`, those sharing the most of its
/// distinct words first, ties by path. A note's words are those of its name, its type, its
/// tags and its body, compared without regard to case.
#[must_use]
pub fn search_by_words<'n>(notes: &[&'n Note], query: &str, k: usize) -> Vec<&'n Note> {
    let wanted = words(query);
    if wanted.is_empty() {
        return Vec::new();
    }
    let mut scored: Vec<(usize, &Note)> = notes
        .iter()
        .filter_map(|&note| {
            let shared = shared_words(&wanted, &note_words(note));
            (shared > 0).then_some((shared, note))
        })
        .collect();
    scored.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.path.cmp(&b.1.path)));
    scored.truncate(k);
    scored.into_iter().map(|(_, note)| note).collect()
}

fn note_words(note: &Note) -> BTreeSet<String> {
    let mut found = words(&note.name);
    found.extend(words(note.kind.as_str()));
    for tag in &note.tags {
        found.extend(words(tag));
    }
    found.extend(words(&note.body));
    found
}

/// How many of `wanted` have a form among `have`.
fn shared_words(wanted: &BTreeSet<String>, have: &BTreeSet<String>) -> usize {
    wanted.iter().filter(|word| has_a_form_of(have, word)).count()
}

/// Whether `have` holds `word`, or a word that differs from it only in the last
/// [`MAX_ENDING_CHARS`] characters of each, both being at least [`MIN_STEM_CHARS`] long.
fn has_a_form_of(have: &BTreeSet<String>, word: &str) -> bool {
    let chars = word.chars().count();
    if chars < MIN_STEM_CHARS {
        return have.contains(word);
    }
    let stem_chars = chars.saturating_sub(MAX_ENDING_CHARS).max(MIN_STEM_CHARS);
    let stem_end = word.char_indices().nth(stem_chars).map_or(word.len(), |(end, _)| end);
    let stem = &word[..stem_end];
    have.range::<str, _>((Bound::Included(stem), Bound::Unbounded))
        .take_while(|form| form.starts_with(stem))
        .any(|form| {
            let common = form.chars().zip(word.chars()).take_while(|(a, b)| a == b).count();
            form.chars().count() - common <= MAX_ENDING_CHARS
        })
}

/// The distinct words of `text` worth searching by, in lower case.
fn words(text: &str) -> BTreeSet<String> {
    text.split(|c: char| !c.is_alphanumeric())
        .filter(|word| word.chars().count() >= MIN_WORD_CHARS)
        .map(str::to_lowercase)
        .filter(|word| !COMMON_WORDS.contains(&word.as_str()))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::search_by_words;
    use crate::context::notes::{Note, NoteKind};

    fn note(path: &str, kind: NoteKind, tags: &[&str], body: &str) -> Note {
        let name = path.rsplit('/').next().unwrap().trim_end_matches(".md").to_owned();
        Note {
            name,
            path: path.to_owned(),
            scope: Vec::new(),
            kind,
            tags: tags.iter().map(|tag| (*tag).to_owned()).collect(),
            body: body.to_owned(),
            links: Vec::new(),
        }
    }

    fn paths<'n>(found: &[&'n Note]) -> Vec<&'n str> {
        found.iter().map(|note| note.path.as_str()).collect()
    }

    #[test]
    fn notes_sharing_more_of_the_query_words_come_first_and_ties_go_by_path() {
        let refunds = note(
            "n/refunds.md",
            NoteKind::Invariant,
            &[],
            "A refund never exceeds the captured amount.",
        );
        let captures =
            note("n/captures.md", NoteKind::Decision, &[], "Captures happen at shipping.");
        let amounts = note("n/amounts.md", NoteKind::Convention, &[], "Amounts are in cents.");
        let unrelated = note("n/logging.md", NoteKind::Gotcha, &[], "Logs rotate daily.");

        let found = search_by_words(
            &[&unrelated, &amounts, &captures, &refunds],
            "refund of a captured amount",
            5,
        );

        assert_eq!(paths(&found), ["n/refunds.md", "n/amounts.md", "n/captures.md"]);
    }

    #[test]
    fn the_name_type_and_tags_count_as_words_of_the_note() {
        let by_name = note("n/rate-limits.md", NoteKind::Decision, &[], "Body.");
        let by_tag = note("n/b.md", NoteKind::Decision, &["throttling"], "Body.");
        let by_type = note("n/c.md", NoteKind::Gotcha, &[], "Body.");

        assert_eq!(paths(&search_by_words(&[&by_name, &by_tag], "rate", 5)), ["n/rate-limits.md"]);
        assert_eq!(paths(&search_by_words(&[&by_name, &by_tag], "throttling", 5)), ["n/b.md"]);
        assert_eq!(paths(&search_by_words(&[&by_name, &by_type], "gotcha", 5)), ["n/c.md"]);
    }

    #[test]
    fn a_word_finds_its_other_endings_but_not_words_it_only_starts() {
        let refunds = note("n/a.md", NoteKind::Invariant, &[], "Refunds are capped.");
        let capture = note("n/b.md", NoteKind::Invariant, &[], "Captures come first.");

        assert_eq!(paths(&search_by_words(&[&refunds, &capture], "refunded", 5)), ["n/a.md"]);
        assert_eq!(paths(&search_by_words(&[&refunds, &capture], "captured", 5)), ["n/b.md"]);
        assert!(search_by_words(&[&refunds, &capture], "cap", 5).is_empty());
        assert!(search_by_words(&[&refunds, &capture], "captain", 5).is_empty());
    }

    #[test]
    fn case_short_words_and_common_words_do_not_matter() {
        let refunds = note("n/a.md", NoteKind::Invariant, &[], "the REFUND is an ID");

        assert_eq!(paths(&search_by_words(&[&refunds], "Refund", 5)), ["n/a.md"]);
        assert!(search_by_words(&[&refunds], "the is an id", 5).is_empty());
    }

    #[test]
    fn at_most_k_notes_are_found() {
        let a = note("n/a.md", NoteKind::Invariant, &[], "money");
        let b = note("n/b.md", NoteKind::Invariant, &[], "money");
        let c = note("n/c.md", NoteKind::Invariant, &[], "money");

        assert_eq!(paths(&search_by_words(&[&c, &b, &a], "money", 2)), ["n/a.md", "n/b.md"]);
    }
}
