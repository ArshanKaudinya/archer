//! The rows of the list of findings, fitted to the width it is drawn in: the severity, then the
//! title with most of the room, then where the finding is. Text from outside Archer is escaped.

use std::path::Path;

use archer_core::actionable::is_snooze_running;
use archer_core::escape;
use archer_core::finding::{Finding, Gate, State};
use archer_core::time::Timestamp;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::ListItem;

use super::fit;
use super::palette::Palette;
use crate::command::findings::severity_label;
use crate::command::line_suffix;

/// Below this many columns each finding takes two lines: its title, and where it is.
const ONE_LINE_COLUMNS: usize = 58;

const GAP: &str = "  ";
const SEVERITY_COLUMNS: usize = 4;
const MAX_REPOSITORY_COLUMNS: usize = 16;

/// Marks a finding that was sent to an agent.
pub(super) const SENT: &str = "→";
/// Marks a finding that is only listed, and never sent to an agent.
pub(super) const REPORT_ONLY: &str = "○";
/// Marks a finding whose snooze has ended.
pub(super) const SNOOZE_ENDED: &str = "z";

/// What the row of one finding says, before it is fitted.
struct Cells {
    severity: &'static str,
    severity_style: Style,
    id: String,
    mark: Option<&'static str>,
    title: String,
    path: String,
    lines: String,
    /// Named only while findings of several repositories are listed.
    repository: Option<String>,
}

/// A row for each of `findings` at `now`, in `width` columns.
pub(super) fn rows(
    findings: &[&Finding],
    now: Timestamp,
    width: usize,
    palette: Palette,
) -> Vec<ListItem<'static>> {
    let several = findings.windows(2).any(|pair| pair[0].repo != pair[1].repo);
    let cells: Vec<Cells> = findings
        .iter()
        .map(|finding| Cells {
            severity: severity_label(finding.severity),
            severity_style: palette.severity(finding.severity),
            id: format!("#{}", finding.id),
            mark: mark(finding, now),
            title: escape::for_display(&finding.title).into_owned(),
            path: escape::for_display(&finding.path).into_owned(),
            lines: line_suffix(finding),
            repository: several.then(|| {
                fit::cut(&repository_name(&finding.worktree), MAX_REPOSITORY_COLUMNS).into_owned()
            }),
        })
        .collect();
    if width < ONE_LINE_COLUMNS { on_two_lines(cells, width) } else { on_one_line(cells, width) }
}

/// Rows whose columns line up: the severity, the number, the title, and where the finding is.
fn on_one_line(cells: Vec<Cells>, width: usize) -> Vec<ListItem<'static>> {
    let ids = widest(&cells, |cells| fit::width(&cells.id));
    let marks = marks_width(&cells);
    let repositories = widest(&cells, repository_width);
    let before_title = SEVERITY_COLUMNS + GAP.len() + ids + GAP.len() + marks;
    let room = width.saturating_sub(before_title + GAP.len() + repositories);

    let longest_title = widest(&cells, |cells| fit::width(&cells.title));
    let longest_location = widest(&cells, |cells| fit::width(&cells.path) + cells.lines.len());
    let location_room = longest_location.min((room / 3).max(room.saturating_sub(longest_title)));
    let title_room = longest_title.min(room.saturating_sub(location_room));

    cells
        .into_iter()
        .map(|cells| {
            let mut spans = vec![
                severity(&cells),
                Span::raw(after_severity(&cells, SEVERITY_COLUMNS)),
                faint(fit::padded(&cells.id, ids)),
                Span::raw(GAP),
                Span::raw(fit::padded(cells.mark.unwrap_or_default(), marks)),
                Span::raw(fit::padded(&fit::cut(&cells.title, title_room), title_room)),
                Span::raw(GAP),
            ];
            if let Some(repository) = &cells.repository {
                spans.push(Span::raw(fit::padded(repository, repositories)));
            }
            spans.push(faint(location(&cells, location_room)));
            ListItem::new(Line::from(spans))
        })
        .collect()
}

/// Rows of two lines: the severity and the title, then the number and where the finding is.
fn on_two_lines(cells: Vec<Cells>, width: usize) -> Vec<ListItem<'static>> {
    let first = widest(&cells, |cells| fit::width(&cells.id)).max(SEVERITY_COLUMNS);
    let room = width.saturating_sub(first + GAP.len());

    cells
        .into_iter()
        .map(|cells| {
            let title = vec![
                severity(&cells),
                Span::raw(after_severity(&cells, first)),
                Span::raw(fit::cut(&cells.title, room).into_owned()),
            ];
            let mark = cells.mark.map(|mark| format!("{GAP}{mark}")).unwrap_or_default();
            let location_room = room.saturating_sub(repository_width(&cells) + fit::width(&mark));
            let mut place = vec![faint(fit::padded(&cells.id, first)), Span::raw(GAP)];
            if let Some(repository) = &cells.repository {
                place.push(Span::raw(format!("{repository}{GAP}")));
            }
            place.push(faint(location(&cells, location_room)));
            place.push(Span::raw(mark));
            ListItem::new(vec![Line::from(title), Line::from(place)])
        })
        .collect()
}

fn widest(cells: &[Cells], width: impl Fn(&Cells) -> usize) -> usize {
    cells.iter().map(width).max().unwrap_or(0)
}

/// The column of marks and the space after it, or nothing when no finding has one.
fn marks_width(cells: &[Cells]) -> usize {
    match widest(cells, |cells| cells.mark.map_or(0, fit::width)) {
        0 => 0,
        mark => mark + 1,
    }
}

fn repository_width(cells: &Cells) -> usize {
    cells.repository.as_deref().map_or(0, |name| fit::width(name) + GAP.len())
}

fn severity(cells: &Cells) -> Span<'static> {
    Span::styled(cells.severity, cells.severity_style)
}

/// The space between a severity in `columns` columns and what comes after it, which takes none
/// of the severity's style.
fn after_severity(cells: &Cells, columns: usize) -> String {
    " ".repeat(columns.saturating_sub(cells.severity.len()) + GAP.len())
}

fn faint(text: String) -> Span<'static> {
    Span::styled(text, Style::new().add_modifier(Modifier::DIM))
}

/// Where the finding is in at most `room` columns, its lines whole.
fn location(cells: &Cells, room: usize) -> String {
    let path_room = room.saturating_sub(fit::width(&cells.lines));
    format!("{}{}", fit::shortened_path(&cells.path, path_room), cells.lines)
}

/// What sets `finding` apart at `now`, if anything. That it was sent matters more than that a
/// later review would not have sent it.
fn mark(finding: &Finding, now: Timestamp) -> Option<&'static str> {
    match (finding.state, finding.gate) {
        (State::Delivered, _) => Some(SENT),
        (_, Gate::Report) => Some(REPORT_ONLY),
        (State::Snoozed, Gate::Deliver) if !is_snooze_running(finding, now) => Some(SNOOZE_ENDED),
        _ => None,
    }
}

/// The last component of `worktree`, which names a repository well enough in a row.
pub(crate) fn repository_name(worktree: &Path) -> String {
    let name = worktree.file_name().unwrap_or(worktree.as_os_str());
    escape::for_display(&name.to_string_lossy()).into_owned()
}

#[cfg(test)]
mod tests {
    use archer_core::finding::Severity;
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use ratatui::widgets::List;

    use super::*;
    use crate::command::ui::fixture::Fixture;

    /// The rows of `findings` in `width` columns, as text.
    fn drawn(findings: &[Finding], width: u16) -> Vec<String> {
        let mut terminal = Terminal::new(TestBackend::new(width, 6)).unwrap();
        let findings: Vec<&Finding> = findings.iter().collect();
        let list =
            List::new(rows(&findings, Timestamp::now(), usize::from(width), Palette::Colored));
        terminal.draw(|frame| frame.render_widget(list, frame.area())).unwrap();
        let mut lines: Vec<String> = terminal
            .backend()
            .to_string()
            .lines()
            .map(|line| line.trim_matches('"').trim_end().to_owned())
            .collect();
        lines.truncate(lines.iter().rposition(|line| !line.is_empty()).map_or(0, |last| last + 1));
        lines
    }

    fn shop() -> Fixture {
        Fixture::with(&[
            (
                Severity::High,
                "services/billing/handlers/reconcile_orders.ts",
                "Rows are emptied by an assignment in the condition, so nothing reconciles",
            ),
            (Severity::Medium, "README.md", "Install step names the wrong binary"),
        ])
    }

    #[test]
    fn a_long_path_loses_its_folders_so_that_the_title_has_most_of_the_room() {
        let findings = shop().findings();

        assert_eq!(
            drawn(&findings, 78),
            [
                "high  #1  Rows are emptied by an assignment in the co…  reconcile_orders.ts:88",
                "med   #2  Install step names the wrong binary           README.md:88",
            ]
        );
        assert_eq!(
            drawn(&findings, 140)[0],
            "high  #1  Rows are emptied by an assignment in the condition, so nothing \
             reconciles  services/billing/handlers/reconcile_orders.ts:88"
        );
    }

    #[test]
    fn a_narrow_list_gives_each_finding_two_lines() {
        assert_eq!(
            drawn(&shop().findings(), 40),
            [
                "high  Rows are emptied by an assignment…",
                "#1    …/handlers/reconcile_orders.ts:88",
                "med   Install step names the wrong bina…",
                "#2    README.md:88",
            ]
        );
    }

    #[test]
    fn a_wide_character_does_not_push_the_columns_after_it_out_of_line() {
        let fixture = Fixture::with(&[
            (Severity::High, "通知/注文.py", "合計が百分の一になる"),
            (Severity::High, "a.py", "Off by one"),
        ]);

        let rows = drawn(&fixture.findings(), 70);

        let column = |row: &str, text| fit::width(&row[..row.find(text).unwrap()]);
        assert_eq!(column(&rows[0], "通知/"), column(&rows[1], "a.py"));
    }

    #[test]
    fn a_finding_is_marked_when_it_was_sent_or_is_only_listed_or_its_snooze_ended() {
        let mut findings = Fixture::with(&[
            (Severity::High, "a.py", "Sent"),
            (Severity::High, "b.py", "Only listed"),
            (Severity::High, "c.py", "Woken"),
            (Severity::High, "d.py", "New"),
        ])
        .findings();
        findings[0].state = State::Delivered;
        findings[1].gate = Gate::Report;
        findings[2].state = State::Snoozed;

        assert_eq!(
            drawn(&findings, 60),
            [
                "high  #1  → Sent         a.py:88",
                "high  #2  ○ Only listed  b.py:88",
                "high  #3  z Woken        c.py:88",
                "high  #4    New          d.py:88",
            ]
        );
        assert_eq!(drawn(&findings[1..2], 40), ["high  Only listed", "#2    b.py:88  ○"]);
    }

    #[test]
    fn the_repository_is_named_only_while_several_are_listed() {
        let fixture = shop();
        let mut findings = fixture.findings();
        assert!(!drawn(&findings, 78)[1].contains("shop"));

        findings[1].repo = fixture.register("/src/blog/.git");
        findings[1].worktree = "/src/blog".into();

        assert_eq!(
            drawn(&findings, 78)[1],
            "med   #2  Install step names the wrong binary       blog  README.md:88"
        );
        assert_eq!(drawn(&findings, 40)[3], "#2    blog  README.md:88");
    }
}
