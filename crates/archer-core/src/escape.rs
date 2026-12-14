//! Making text from outside Archer safe to print on one line.
//!
//! Text from a repository, a model or another process can hold characters that end a line,
//! move the cursor, recolour the terminal or reorder what is shown. Before such text reaches
//! an error, a log line or the terminal, these are written as escapes:
//!
//! - `\n`, `\r` and `\t` as themselves;
//! - every other control character (C0, DEL and C1), the line and paragraph separators
//!   U+2028 and U+2029, and the bidirectional controls as `\u{XXXX}`.
//!
//! Everything else, backslashes included, is kept. This is for reading, not a reversible
//! encoding. Prompts use their own rules, in [`crate::diff`].

use std::borrow::Cow;
use std::fmt::Write as _;

use crate::truncate::CUT_MARK;

/// `text`, with every character that could break or disguise a line escaped.
#[must_use]
pub fn for_display(text: &str) -> Cow<'_, str> {
    if !text.chars().any(needs_escape) {
        return Cow::Borrowed(text);
    }
    let mut escaped = String::with_capacity(text.len() + 8);
    push_escaped(&mut escaped, text);
    Cow::Owned(escaped)
}

/// Like [`for_display`], keeping at most `max_chars` characters of `text` and appending `…`
/// when it cuts.
#[must_use]
pub fn for_display_truncated(text: &str, max_chars: usize) -> Cow<'_, str> {
    match text.char_indices().nth(max_chars) {
        None => for_display(text),
        Some((cut, _)) => {
            let mut escaped = String::with_capacity(cut + 8);
            push_escaped(&mut escaped, &text[..cut]);
            escaped.push(CUT_MARK);
            Cow::Owned(escaped)
        }
    }
}

fn push_escaped(out: &mut String, text: &str) {
    for c in text.chars() {
        match c {
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if needs_escape(c) => {
                let _ = write!(out, "\\u{{{:04X}}}", u32::from(c));
            }
            c => out.push(c),
        }
    }
}

fn needs_escape(c: char) -> bool {
    c.is_control()
        || matches!(
            c,
            '\u{2028}'
                | '\u{2029}'
                | '\u{061C}'
                | '\u{200E}'
                | '\u{200F}'
                | '\u{202A}'..='\u{202E}'
                | '\u{2066}'..='\u{2069}'
        )
}

#[cfg(test)]
mod tests {
    use std::borrow::Cow;

    use super::{for_display, for_display_truncated};

    #[test]
    fn clean_text_is_borrowed_unchanged() {
        let text = r"src/naïve path\with backslash.rs";
        assert!(matches!(for_display(text), Cow::Borrowed(borrowed) if borrowed == text));
    }

    #[test]
    fn line_breaks_and_tabs_are_written_as_their_usual_escapes() {
        assert_eq!(for_display("a\nb\rc\td"), r"a\nb\rc\td");
    }

    #[test]
    fn other_control_characters_are_written_as_unicode_escapes() {
        assert_eq!(for_display("\u{1b}[31mred"), r"\u{001B}[31mred");
        assert_eq!(for_display("nul\0del\u{7f}"), r"nul\u{0000}del\u{007F}");
        assert_eq!(for_display("next\u{85}line"), r"next\u{0085}line");
    }

    #[test]
    fn unicode_line_separators_are_escaped() {
        assert_eq!(for_display("a\u{2028}b\u{2029}c"), r"a\u{2028}b\u{2029}c");
    }

    #[test]
    fn bidirectional_controls_are_escaped() {
        for c in
            ['\u{061C}', '\u{200E}', '\u{200F}', '\u{202A}', '\u{202E}', '\u{2066}', '\u{2069}']
        {
            let escaped = for_display(&c.to_string()).into_owned();
            assert_eq!(escaped, format!("\\u{{{:04X}}}", u32::from(c)));
        }
        assert_eq!(for_display("\u{2065}"), "\u{2065}");
    }

    #[test]
    fn truncation_keeps_text_at_the_limit_whole() {
        assert_eq!(for_display_truncated("abcd", 4), "abcd");
    }

    #[test]
    fn truncation_cuts_one_character_over_the_limit() {
        assert_eq!(for_display_truncated("abcde", 4), "abcd…");
    }

    #[test]
    fn truncation_never_splits_a_multibyte_character() {
        assert_eq!(for_display_truncated("ééé", 2), "éé…");
    }

    #[test]
    fn truncation_counts_input_characters_not_escaped_output() {
        assert_eq!(for_display_truncated("\n\n\nabc", 3), r"\n\n\n…");
    }
}
