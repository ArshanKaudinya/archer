//! What the keys do, as the bottom line and the help page of a screen say it. `archer ui` and
//! the live screen of `archer` share the keys that work on findings and add their own.

use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;

use super::{fit, rows};

/// A key, or a few that belong together, and what it does.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Hint(pub(crate) &'static str, pub(crate) &'static str);

const GAP: &str = "  ";

/// Drawn at the end of the line at any width, since they lead to every other key.
const ALWAYS: [Hint; 2] = [Hint("?", "help"), Hint("q", "quit")];

pub(crate) const ACCEPT: Hint = Hint("a", "accept");
pub(crate) const FIXED: Hint = Hint("f", "fixed");
pub(crate) const REJECT: Hint = Hint("r", "reject");
pub(crate) const SHOW: Hint = Hint("enter", "show");
pub(crate) const SNOOZE: Hint = Hint("s", "snooze");
pub(crate) const MOVE: Hint = Hint("↑↓", "move");
pub(crate) const SCROLL: Hint = Hint("↑↓", "scroll");

pub(crate) const FILTER: Hint = Hint("/", "filter");
pub(crate) const REPORT_ONLY: Hint = Hint("o", "report-only");

pub(crate) const LIST: &[Hint] = &[ACCEPT, FIXED, REJECT, SHOW, SNOOZE, FILTER, MOVE, REPORT_ONLY];
pub(crate) const DETAIL: &[Hint] =
    &[ACCEPT, FIXED, REJECT, Hint("n/p", "next"), Hint("esc", "back"), SNOOZE, SCROLL];
pub(crate) const REASON: &[Hint] = &[Hint("enter", "reject"), Hint("esc", "cancel")];
pub(crate) const TYPING_FILTER: &[Hint] = &[Hint("enter", "keep"), Hint("esc", "clear")];

pub(crate) const HELP: &[Hint] = &[Hint("any key", "goes back")];

/// What the help page says of the keys that work on findings.
pub(crate) const FINDINGS_HELP: &[Hint] = &[
    Hint("↑↓ j k", "move, or scroll the finding shown"),
    Hint("pgup pgdn", "a page; g and G go to either end"),
    Hint("enter", "show the finding in full; esc goes back"),
    Hint("n p", "the next or previous finding, in full"),
    Hint("a", "accept it: it is real, and still to fix"),
    Hint("f", "mark it fixed, which is final"),
    Hint("r", "reject it, with a reason you type"),
    Hint("s S", "snooze it for a day, or a week"),
    Hint("/", "filter by title or path; esc clears"),
    Hint("o", "hide or show report-only findings"),
];

/// What the help page says of the marks in the list.
pub(crate) const MARKS_HELP: &[Hint] = &[
    Hint(rows::SENT, "marks a finding sent to an agent"),
    Hint(rows::REPORT_ONLY, "one only listed here, never sent"),
    Hint(rows::SNOOZE_ENDED, "one whose snooze has ended"),
];

/// As many of `hints` as fit in `width` columns, the first ones first, and then help and quit
/// whatever the width.
pub(crate) fn line(hints: &[Hint], width: u16) -> Line<'static> {
    let room = usize::from(width);
    let mut taken = columns(&ALWAYS);
    let mut shown: Vec<Hint> = Vec::new();
    for hint in hints {
        let wanted = columns(&[*hint]) + GAP.len();
        if taken + wanted <= room {
            taken += wanted;
            shown.push(*hint);
        }
    }
    shown.extend(ALWAYS);
    of(&shown)
}

/// Every one of `hints`, for a question or a page that has few and no help of its own.
pub(crate) fn of(hints: &[Hint]) -> Line<'static> {
    let dim = Style::new().add_modifier(Modifier::DIM);
    let mut spans = Vec::new();
    for (i, Hint(key, does)) in hints.iter().enumerate() {
        if i > 0 {
            spans.push(Span::raw(GAP));
        }
        spans.push(Span::raw(*key));
        spans.push(Span::styled(format!(" {does}"), dim));
    }
    Line::from(spans)
}

fn columns(hints: &[Hint]) -> usize {
    of(hints).width()
}

/// Draws a page of `rows`, one key a line.
pub(crate) fn draw_help(frame: &mut Frame<'_>, rows: &[&[Hint]], area: Rect) {
    let rows: Vec<&Hint> = rows.iter().copied().flatten().collect();
    let widest = rows.iter().map(|Hint(key, _)| fit::width(key)).max().unwrap_or(0);
    let bold = Style::new().add_modifier(Modifier::BOLD);
    let lines: Vec<Line<'_>> = rows
        .into_iter()
        .map(|Hint(key, does)| {
            let gap = " ".repeat(widest - fit::width(key) + GAP.len());
            Line::from(vec![Span::styled(*key, bold), Span::raw(gap), Span::raw(*does)])
        })
        .collect();
    frame.render_widget(Paragraph::new(lines), area);
}

#[cfg(test)]
mod tests {
    use super::{DETAIL, LIST, line};

    #[test]
    fn help_and_quit_are_drawn_at_any_width_and_the_others_as_they_fit() {
        for (width, shown) in [
            (0, "? help  q quit"),
            (30, "a accept  ? help  q quit"),
            (50, "a accept  f fixed  r reject  ? help  q quit"),
            (60, "a accept  f fixed  r reject  enter show  ? help  q quit"),
            (80, "a accept  f fixed  r reject  enter show  s snooze  / filter  ? help  q quit"),
        ] {
            assert_eq!(line(LIST, width).to_string(), shown, "{width}");
        }
        assert!(line(DETAIL, 80).to_string().contains("esc back"));
    }
}
