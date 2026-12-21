//! Fitting text to the columns of a terminal, where a character such as `通` takes two.

use std::borrow::Cow;

use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};

const CUT_MARK: &str = "…";
const SEPARATOR: &str = " · ";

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

/// `text` in pieces of at most `room` columns, one at least.
pub(crate) fn wrapped(text: &str, room: usize) -> Vec<&str> {
    let mut pieces = Vec::new();
    let mut rest = text;
    loop {
        let piece = start(rest, room);
        if piece.len() == rest.len() || piece.is_empty() {
            pieces.push(rest);
            return pieces;
        }
        pieces.push(piece);
        rest = &rest[piece.len()..];
    }
}

/// The longest end of `text` that takes at most `room` columns.
fn end(text: &str, room: usize) -> &str {
    let span = Span::raw(text);
    let graphemes: Vec<&str> =
        span.styled_graphemes(Style::new()).map(|grapheme| grapheme.symbol).collect();
    let mut taken = 0;
    let mut length = 0;
    for grapheme in graphemes.iter().rev() {
        taken += width(grapheme);
        if taken > room {
            break;
        }
        length += grapheme.len();
    }
    &text[text.len() - length..]
}

/// `text` with spaces after it up to `columns`.
pub(crate) fn padded(text: &str, columns: usize) -> String {
    format!("{text}{}", " ".repeat(columns.saturating_sub(width(text))))
}

/// `path` in at most `room` columns, or as few as it can take. It loses folders first,
/// starting with the outermost, and only then the middle of the file's name.
pub(crate) fn shortened_path(path: &str, room: usize) -> Cow<'_, str> {
    if width(path) <= room {
        return Cow::Borrowed(path);
    }
    let without_folders = path
        .match_indices('/')
        .map(|(slash, _)| format!("{CUT_MARK}{}", &path[slash..]))
        .find(|short| width(short) <= room);
    if let Some(short) = without_folders {
        return Cow::Owned(short);
    }
    let name = path.rsplit('/').next().unwrap_or(path);
    if width(name) <= room {
        return Cow::Borrowed(name);
    }
    let kept = room.saturating_sub(width(CUT_MARK));
    let tail = kept / 3;
    Cow::Owned(format!("{}{CUT_MARK}{}", start(name, kept - tail), end(name, tail)))
}

/// `first`, cut if it must be, and after it as many of `rest` as fit in `room` columns, with a
/// faint dot between them. A part that does not fit is left out whole.
pub(crate) fn joined(
    mut first: Span<'static>,
    rest: Vec<Line<'static>>,
    room: usize,
) -> Line<'static> {
    first.content = cut(&first.content, room).into_owned().into();
    let mut line = Line::from(first);
    for part in rest {
        if line.width() + width(SEPARATOR) + part.width() <= room {
            line.push_span(separator());
            line.extend(part.spans);
        }
    }
    line
}

/// What stands between two parts of a line.
pub(crate) fn separator() -> Span<'static> {
    Span::styled(SEPARATOR, Style::new().add_modifier(Modifier::DIM))
}

#[cfg(test)]
mod tests {
    use ratatui::text::{Line, Span};

    use super::{cut, joined, padded, shortened_path, start, width, wrapped};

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
    fn text_is_wrapped_at_the_last_character_that_fits() {
        assert_eq!(wrapped("abcde", 2), ["ab", "cd", "e"]);
        assert_eq!(wrapped("注文x", 3), ["注", "文x"]);
        assert_eq!((wrapped("", 3), wrapped("注文", 1)), (vec![""], vec!["注文"]));
    }

    #[test]
    fn padding_counts_columns() {
        assert_eq!(padded("通知", 6), "通知  ");
        assert_eq!(padded("refund", 3), "refund");
    }

    #[test]
    fn a_path_loses_its_outer_folders_first_and_then_the_middle_of_its_name() {
        let path = "services/billing/handlers/reconcile_orders.ts";
        for (room, short) in [
            (45, path),
            (44, "…/billing/handlers/reconcile_orders.ts"),
            (30, "…/handlers/reconcile_orders.ts"),
            (29, "…/reconcile_orders.ts"),
            (19, "reconcile_orders.ts"),
            (13, "reconcil…s.ts"),
            (1, "…"),
        ] {
            assert_eq!(shortened_path(path, room), short, "{room}");
        }
        assert_eq!(shortened_path("src/通知/注文確認.py", 14), "…/注文確認.py");
    }

    #[test]
    fn parts_that_do_not_fit_are_left_out_whole_but_the_first_is_cut() {
        let line = |room| {
            let rest = ["2 queued", "a long model name", "v1"].map(Line::raw);
            joined(Span::raw("Reviewing"), rest.to_vec(), room).to_string()
        };

        assert_eq!(line(80), "Reviewing · 2 queued · a long model name · v1");
        assert_eq!(line(25), "Reviewing · 2 queued · v1");
        assert_eq!(line(5), "Revi…");
    }
}
