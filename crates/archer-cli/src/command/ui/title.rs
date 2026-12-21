//! The line above the findings: how many there are to act on, how severe they are, what the
//! list leaves out, and where in it you are.

use archer_core::escape;
use archer_core::finding::{Gate, Severity};
use ratatui::Frame;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::Style;
use ratatui::text::{Line, Span};

use super::palette::Palette;
use super::screen::Screen;
use super::{fit, rows};
use crate::command::findings::severity_label;

/// What the last drawing left out above and below: findings of the list, or rows of a finding
/// shown in full.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct Unseen {
    pub(crate) above: usize,
    pub(crate) below: usize,
}

/// Draws the line in `area`: the count in `style`, as much of the rest as fits with `about`
/// last, and at the right what is `unseen` and which finding is selected.
pub(crate) fn draw(
    frame: &mut Frame<'_>,
    screen: &Screen,
    unseen: Unseen,
    style: Style,
    about: Option<&str>,
    palette: Palette,
    area: Rect,
) {
    let position = position(screen, unseen);
    let position_width = u16::try_from(fit::width(&position)).unwrap_or(u16::MAX);
    let [left, _, right] = Layout::horizontal([
        Constraint::Fill(1),
        Constraint::Length(2),
        Constraint::Length(position_width),
    ])
    .areas(area);
    let mut rest = left_out(screen);
    rest.extend(by_severity(screen, palette));
    rest.extend(report_only(screen));
    rest.extend(about.map(|about| Line::raw(about.to_owned())));
    let count = Span::styled(count(screen), style);
    frame.render_widget(fit::joined(count, rest, usize::from(left.width)), left);
    frame.render_widget(Line::raw(position), right);
}

fn count(screen: &Screen) -> String {
    let (listed, total) = (screen.listed().len(), screen.total());
    let noun = if total == 1 { "finding" } else { "findings" };
    if listed == total {
        format!("{total} {noun} to act on")
    } else {
        format!("{listed} of {total} {noun}")
    }
}

fn left_out(screen: &Screen) -> Vec<Line<'static>> {
    let mut parts = Vec::new();
    if !screen.filter().is_empty() {
        parts.push(Line::raw(format!("matching {}", escape::for_display(screen.filter()))));
    }
    if screen.hidden_report_only() > 0 {
        parts.push(Line::raw(format!("{} report-only hidden", screen.hidden_report_only())));
    }
    parts
}

/// How many of the findings listed have each severity, as one part, so that a count that does
/// not fit is never missed.
fn by_severity(screen: &Screen, palette: Palette) -> Option<Line<'static>> {
    let listed = screen.listed();
    let mut spans = Vec::new();
    for severity in Severity::ALL.into_iter().rev() {
        let count = listed.iter().filter(|finding| finding.severity == severity).count();
        if count == 0 {
            continue;
        }
        if !spans.is_empty() {
            spans.push(fit::separator());
        }
        spans.push(Span::raw(format!("{count} ")));
        spans.push(Span::styled(severity_label(severity), palette.severity(severity)));
    }
    (!spans.is_empty()).then(|| Line::from(spans))
}

fn report_only(screen: &Screen) -> Option<Line<'static>> {
    let count = screen.listed().iter().filter(|finding| finding.gate == Gate::Report).count();
    (count > 0).then(|| Line::raw(format!("{count} report-only {}", rows::REPORT_ONLY)))
}

fn position(screen: &Screen, unseen: Unseen) -> String {
    let Some(selected) = screen.selected() else {
        return String::new();
    };
    let position = format!("{}/{}", selected + 1, screen.listed().len());
    let unseen: Vec<String> = [("↑", unseen.above), ("↓", unseen.below)]
        .into_iter()
        .filter(|(_, count)| *count > 0)
        .map(|(arrow, count)| format!("{arrow}{count}"))
        .collect();
    if unseen.is_empty() { position } else { format!("{}  {position}", unseen.join(" ")) }
}

#[cfg(test)]
mod tests {
    use archer_core::finding::Finding;
    use archer_core::time::Timestamp;
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use ratatui::buffer::Cell;

    use super::*;
    use crate::command::ui::fixture::Fixture;
    use crate::command::ui::screen::Key;

    fn mixed() -> Vec<Finding> {
        let mut findings = Fixture::with(&[
            (Severity::Critical, "a.rs", "One"),
            (Severity::High, "b.rs", "Two"),
            (Severity::High, "c.rs", "Three"),
            (Severity::Low, "d.rs", "Four"),
        ])
        .findings();
        findings[3].gate = Gate::Report;
        findings
    }

    fn drawn(screen: &Screen, unseen: Unseen, width: u16) -> String {
        let mut terminal = Terminal::new(TestBackend::new(width, 1)).unwrap();
        terminal
            .draw(|frame| {
                draw(
                    frame,
                    screen,
                    unseen,
                    Style::new(),
                    Some("~/src/shop"),
                    Palette::Plain,
                    frame.area(),
                );
            })
            .unwrap();
        let cells = &terminal.backend().buffer().content;
        cells.iter().map(Cell::symbol).collect::<String>().trim_end().to_owned()
    }

    #[test]
    fn it_counts_by_severity_and_the_position_stays_when_the_rest_does_not_fit() {
        let screen = Screen::new(mixed(), Timestamp::now());
        let unseen = Unseen { above: 1, below: 12 };

        for (width, line) in [
            (
                90,
                "4 findings to act on · 1 crit · 2 high · 1 low · 1 report-only ○ · ~/src/shop  ↑1 ↓12  1/4",
            ),
            (64, "4 findings to act on · 1 crit · 2 high · 1 low       ↑1 ↓12  1/4"),
            (40, "4 findings to act on         ↑1 ↓12  1/4"),
            (24, "4 findings…  ↑1 ↓12  1/4"),
        ] {
            assert_eq!(drawn(&screen, unseen, width), line, "{width}");
        }
        assert!(drawn(&screen, Unseen::default(), 40).ends_with("  1/4"));
    }

    #[test]
    fn it_counts_the_findings_listed_and_says_what_is_left_out() {
        let screen = Screen::new(mixed(), Timestamp::now());

        let (hidden, _) = screen.on_key(Key::Char('o'));

        assert_eq!(
            drawn(&hidden, Unseen::default(), 80).split("  ").next(),
            Some("3 of 4 findings · 1 report-only hidden · 1 crit · 2 high · ~/src/shop")
        );
    }
}
