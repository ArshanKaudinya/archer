//! Fitting text to the columns of a terminal, where a character such as `通` takes two.

use std::borrow::Cow;

use ratatui::style::Style;
use ratatui::text::Span;

const CUT_MARK: &str = "…";

/// How many columns `text` takes.
pub(crate) fn width(text: &str) -> usize {
    Span::raw(text).width()
}

/// `text` in at most `room` columns, its end replaced by `…` when it is cut.
pub(crate) fn cut(text: &str, room: usize) -> Cow<'_, str> {
    if width(text) <= room {
        return Cow::Borrowed(text);
    }
    match room.checked_sub(width(CUT_MARK)) {
        Some(kept) => Cow::Owned(format!("{}{CUT_MARK}", start(text, kept).trim_end())),
        None => Cow::Borrowed(""),
    }
}

/// The longest start of `text` that takes at most `room` columns.
pub(crate) fn start(text: &str, room: usize) -> &str {
    let mut taken = 0;
    let mut end = 0;
    for grapheme in Span::raw(text).styled_graphemes(Style::new()) {
        taken += width(grapheme.symbol);
        if taken > room {
            break;
        }
        end += grapheme.symbol.len();
    }
    &text[..end]
}

/// As many of `parts` as fit in `room` columns with `separator` between them, in order. The
/// first is always there, cut if it must be, and a part that does not fit is left out whole.
pub(crate) fn joined(parts: &[String], separator: &str, room: usize) -> String {
    let Some((first, rest)) = parts.split_first() else {
        return String::new();
    };
    let mut line = cut(first, room).into_owned();
    for part in rest {
        if width(&line) + width(separator) + width(part) <= room {
            line.push_str(separator);
            line.push_str(part);
        }
    }
    line
}

#[cfg(test)]
mod tests {
    use super::{cut, joined, start, width};

    #[test]
    fn text_that_fits_is_kept_and_longer_text_ends_in_a_mark_within_the_room() {
        assert_eq!(cut("refund", 6), "refund");
        assert_eq!(cut("refunds", 6), "refun…");
        assert_eq!(cut("a refund", 3), "a…", "no space before the mark");
        assert_eq!((cut("refund", 1), cut("refund", 0)), ("…".into(), "".into()));
    }

    #[test]
    fn a_wide_character_takes_two_columns_and_is_never_split() {
        assert_eq!(width("通知.py"), 7);
        assert_eq!(cut("注文確認", 6), "注文…");
        assert_eq!(start("注文確認", 3), "注");
    }

    #[test]
    fn an_accent_stays_with_its_letter() {
        assert_eq!(start("e\u{301}te", 1), "e\u{301}");
    }

    #[test]
    fn parts_that_do_not_fit_are_left_out_whole_but_the_first_is_cut() {
        let parts = ["Reviewing", "2 queued", "a long model name", "v1"].map(str::to_owned);

        assert_eq!(joined(&parts, " · ", 80), "Reviewing · 2 queued · a long model name · v1");
        assert_eq!(joined(&parts, " · ", 25), "Reviewing · 2 queued · v1");
        assert_eq!(joined(&parts, " · ", 5), "Revi…");
        assert_eq!(joined(&[], " · ", 5), "");
    }
}
