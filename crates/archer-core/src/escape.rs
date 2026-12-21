//! Making text from outside Archer safe to print on one line.
//!
//! Text from a repository, a model or another process can hold characters that end a line,
//! move the cursor, recolour the terminal, reorder what is shown or not show at all. Before
//! such text reaches an error, a log line or the terminal, these are written as escapes:
//!
//! - `\n`, `\r` and `\t` as themselves;
//! - every other control character (C0, DEL and C1), the line and paragraph separators
//!   U+2028 and U+2029, the bidirectional controls, and the characters [`needs_escape`]
//!   lists as drawn as nothing or as a blank, as `\u{XXXX}`;
//! - the zero-width joiner and non-joiner, which emoji and some scripts need, only where the
//!   characters beside them are ASCII or missing, so that they join nothing.
//!
//! Everything else, backslashes and variation selectors U+FE00 to U+FE0F included, is kept.
//! This is for reading, not a reversible encoding. Prompts escape text by rules of their own.

use std::borrow::Cow;
use std::error::Error;
use std::fmt::Write as _;

use crate::truncate::CUT_MARK;

/// `text`, with every character that could break or disguise a line escaped.
#[must_use]
pub fn for_display(text: &str) -> Cow<'_, str> {
    if !marked(text).any(|(_, escape)| escape) {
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

/// `error` and each of its [`new_causes`], joined with `: ` and escaped onto one line.
#[must_use]
pub fn error_line(error: &dyn Error) -> String {
    let mut text = error.to_string();
    for cause in new_causes(error) {
        text.push_str(": ");
        text.push_str(&cause);
    }
    for_display(&text).into_owned()
}

/// The messages of `error`'s causes, outermost first, leaving out each that the error's
/// message or an earlier cause already says. They are not escaped.
#[must_use]
pub fn new_causes(error: &dyn Error) -> Vec<String> {
    let mut said = error.to_string();
    let mut causes = Vec::new();
    let mut cause = error.source();
    while let Some(source) = cause {
        let text = source.to_string();
        if !said.contains(&text) {
            said.push_str(&text);
            causes.push(text);
        }
        cause = source.source();
    }
    causes
}

fn push_escaped(out: &mut String, text: &str) {
    for (c, escape) in marked(text) {
        match c {
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if escape => {
                let _ = write!(out, "\\u{{{:04X}}}", u32::from(c));
            }
            c => out.push(c),
        }
    }
}

/// Each character of `text`, and whether to escape it.
fn marked(text: &str) -> impl Iterator<Item = (char, bool)> {
    let is_joiner = |c: char| matches!(c, '\u{200C}' | '\u{200D}');
    let mut before = None;
    let mut joins_nothing = None;
    text.char_indices().map(move |(at, c)| {
        if !is_joiner(c) {
            before = Some(c);
            joins_nothing = None;
            return (c, needs_escape(c));
        }
        // Decided once for a run of joiners, so that a long one is read only once.
        let escape = *joins_nothing.get_or_insert_with(|| {
            let after = text[at..].chars().find(|&c| !is_joiner(c));
            [before, after].iter().all(|beside| beside.is_none_or(|c| c.is_ascii()))
        });
        (c, escape)
    })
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
                // Drawn as nothing or a blank, so they hide text or make two names look the
                // same. The first range holds the other bidirectional controls.
                | '\u{2060}'..='\u{206F}'
                | '\u{00AD}'
                | '\u{034F}'
                | '\u{115F}'
                | '\u{1160}'
                | '\u{180E}'
                | '\u{200B}'
                | '\u{3164}'
                | '\u{FEFF}'
                | '\u{FFA0}'
                | '\u{FFF9}'..='\u{FFFB}'
                | '\u{1D173}'..='\u{1D17A}'
                | '\u{E0000}'..='\u{E0FFF}'
        )
}

#[cfg(test)]
mod tests {
    use std::borrow::Cow;
    use std::error::Error;
    use std::fmt;

    use super::{error_line, for_display, for_display_truncated, new_causes};

    #[derive(Debug)]
    struct Layer(&'static str, Option<Box<Layer>>);

    impl fmt::Display for Layer {
        fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.write_str(self.0)
        }
    }

    impl Error for Layer {
        fn source(&self) -> Option<&(dyn Error + 'static)> {
            self.1.as_deref().map(|layer| layer as &(dyn Error + 'static))
        }
    }

    #[test]
    fn a_cause_the_message_or_an_earlier_cause_already_says_is_not_repeated() {
        let error = Layer(
            "could not open the database: disk full",
            Some(Box::new(Layer(
                "disk full",
                Some(Box::new(Layer("errno 28", Some(Box::new(Layer("errno 28", None)))))),
            ))),
        );

        assert_eq!(new_causes(&error), ["errno 28"]);
        assert_eq!(error_line(&error), "could not open the database: disk full: errno 28");
    }

    #[test]
    fn an_error_line_joins_new_causes_and_escapes_them() {
        let error = Layer("bad ref \u{1b}[2J", Some(Box::new(Layer("line\nbreak", None))));
        let error = Layer("cannot run\u{2028}git", Some(Box::new(error)));

        assert_eq!(error_line(&error), r"cannot run\u{2028}git: bad ref \u{001B}[2J: line\nbreak");
    }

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
    }

    #[test]
    fn invisible_characters_are_escaped() {
        for c in [
            '\u{00AD}',
            '\u{034F}',
            '\u{115F}',
            '\u{1160}',
            '\u{180E}',
            '\u{200B}',
            '\u{2060}',
            '\u{2064}',
            '\u{2065}',
            '\u{206A}',
            '\u{206F}',
            '\u{3164}',
            '\u{FEFF}',
            '\u{FFA0}',
            '\u{FFF9}',
            '\u{FFFB}',
            '\u{1D173}',
            '\u{1D17A}',
            '\u{E0000}',
            '\u{E0061}',
            '\u{E007F}',
            '\u{E0100}',
            '\u{E0FFF}',
        ] {
            let escaped = for_display(&format!("a{c}.py")).into_owned();
            assert_eq!(escaped, format!("a\\u{{{:04X}}}.py", u32::from(c)));
        }
    }

    #[test]
    fn the_joiners_that_scripts_and_emoji_need_are_kept() {
        let text = "\u{0645}\u{06CC}\u{200C}\u{062E}\u{0648}\u{0627}\u{0647}\u{0645} \u{1F469}\u{200D}\u{1F4BB}";

        assert_eq!(for_display(text), text);
    }

    #[test]
    fn the_selectors_of_emoji_and_text_style_are_kept() {
        let text = "\u{2764}\u{FE0F} \u{2764}\u{FE0E} \u{845B}\u{FE00}";

        assert_eq!(for_display(text), text);
    }

    #[test]
    fn a_joiner_with_nothing_to_join_is_escaped() {
        assert_eq!(for_display("pay\u{200D}ment.rs"), r"pay\u{200D}ment.rs");
        assert_eq!(for_display("a\u{200C}\u{200D}b"), r"a\u{200C}\u{200D}b");
        assert_eq!(for_display("a.rs\u{200D}"), r"a.rs\u{200D}");
        assert_eq!(for_display("a\u{200D}\u{1F4BB}\u{200D}b"), "a\u{200D}\u{1F4BB}\u{200D}b");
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
