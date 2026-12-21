//! Drawing a [`Screen`]. It decides nothing: the rows are those `archer findings` prints,
//! after the repository's name when the list holds every repository's, a finding in full is
//! what `archer show` prints, and both escape text from outside Archer, as this escapes the
//! reason being typed and the repository's name. No color is used, so `NO_COLOR` holds; the
//! selection is shown in reverse video.

use std::path::Path;

use archer_core::escape;
use archer_core::finding::{Finding, FindingId};
use ratatui::Frame;
use ratatui::layout::{Constraint, Layout, Position, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Text};
use ratatui::widgets::{HighlightSpacing, List, ListState, Paragraph, Wrap};

use super::keys::{self, Hint};
use super::screen::{Mode, Screen};
use crate::command::{findings, show};

/// What the help page says of the keys that are `archer ui`'s own.
const OWN_HELP: &[Hint] =
    &[Hint("?", "show these keys"), Hint("q", "quit; on the list, esc does too")];

/// Whose findings a list holds, which decides whether each row names its repository.
pub(crate) enum Listing {
    /// One repository's, so no row names it.
    OneRepository,
    /// Every repository's, so each row names its own.
    AllRepositories,
}

/// What stays the same from one frame to the next of `archer ui`.
pub(super) struct View {
    /// The worktree whose repository's findings are shown, as people read it.
    worktree: String,
    findings: FindingsView,
}

impl View {
    pub(super) fn new(worktree: String) -> View {
        View { worktree, findings: FindingsView::new(Listing::OneRepository) }
    }

    /// Draws `screen`, and says how far a finding shown in full can scroll at this size.
    pub(super) fn draw(&mut self, frame: &mut Frame<'_>, screen: &Screen) -> u16 {
        let [header, body, status, keys] = Layout::vertical([
            Constraint::Length(1),
            Constraint::Min(0),
            Constraint::Length(1),
            Constraint::Length(1),
        ])
        .areas(frame.area());

        frame.render_widget(
            Line::styled(self.header(screen), Style::new().add_modifier(Modifier::BOLD)),
            header,
        );
        if screen.shows_help() {
            keys::draw_help(frame, &[keys::FINDINGS_HELP, OWN_HELP], body);
            frame.render_widget(keys::of(keys::HELP), keys);
            return 0;
        }
        let scroll_limit = self.findings.draw(frame, screen, body);
        draw_status(frame, screen, status);
        let hints = match screen.mode() {
            Mode::List => keys::line(keys::LIST, keys.width),
            Mode::Detail { .. } => keys::line(keys::DETAIL, keys.width),
            Mode::Reason { .. } => keys::of(keys::REASON),
        };
        frame.render_widget(hints, keys);
        scroll_limit
    }

    fn header(&self, screen: &Screen) -> String {
        let count = screen.findings().len();
        let noun = if count == 1 { "finding" } else { "findings" };
        format!("Archer: {count} {noun} to act on in {}", self.worktree)
    }
}

/// The list of findings, or one of them in full, as every screen of findings draws it.
pub(crate) struct FindingsView {
    listing: Listing,
    /// Where the list is scrolled to, which ratatui keeps so that it scrolls only when the
    /// selection leaves the rows shown.
    list: ListState,
}

impl FindingsView {
    pub(crate) fn new(listing: Listing) -> FindingsView {
        FindingsView { listing, list: ListState::default() }
    }

    /// Draws the list, or the finding shown in full, in `area`, and says how far a finding
    /// shown in full can scroll there.
    pub(crate) fn draw(&mut self, frame: &mut Frame<'_>, screen: &Screen, area: Rect) -> u16 {
        match screen.mode() {
            Mode::List | Mode::Reason { .. } => {
                self.draw_list(frame, screen, area);
                0
            }
            Mode::Detail { id, scroll } => draw_detail(frame, screen, *id, *scroll, area),
        }
    }

    fn draw_list(&mut self, frame: &mut Frame<'_>, screen: &Screen, area: Rect) {
        if screen.findings().is_empty() {
            frame.render_widget(Line::raw("Nothing to act on."), area);
            return;
        }
        let rows = findings::table(screen.findings(), screen.read_at());
        let rows = match self.listing {
            Listing::OneRepository => rows,
            Listing::AllRepositories => with_repositories(screen.findings(), rows),
        };
        let list = List::new(rows)
            .highlight_symbol("> ")
            .highlight_spacing(HighlightSpacing::Always)
            .highlight_style(Style::new().add_modifier(Modifier::REVERSED));
        self.list.select(screen.selected());
        frame.render_stateful_widget(list, area, &mut self.list);
    }
}

/// Each of `rows` after the name of its finding's repository, in a column as wide as the
/// longest name.
fn with_repositories(findings: &[Finding], rows: Vec<String>) -> Vec<String> {
    let names: Vec<String> =
        findings.iter().map(|finding| repository_name(&finding.worktree)).collect();
    let width = names.iter().map(|name| name.chars().count()).max().unwrap_or(0);
    names.into_iter().zip(rows).map(|(name, row)| format!("{name:<width$}  {row}")).collect()
}

/// The last component of `worktree`, which names a repository well enough in a row.
pub(crate) fn repository_name(worktree: &Path) -> String {
    let name = worktree.file_name().unwrap_or(worktree.as_os_str());
    escape::for_display(&name.to_string_lossy()).into_owned()
}

/// Draws the question of why a finding is rejected while one is asked, or else the outcome
/// of the last change.
pub(crate) fn draw_status(frame: &mut Frame<'_>, screen: &Screen, area: Rect) {
    match screen.mode() {
        Mode::Reason { id, input } => draw_reason(frame, *id, input, area),
        Mode::List | Mode::Detail { .. } => {
            frame.render_widget(Line::raw(screen.status().unwrap_or_default()), area);
        }
    }
}

/// Draws finding `id` in full from row `scroll`, and says how far it can scroll.
fn draw_detail(
    frame: &mut Frame<'_>,
    screen: &Screen,
    id: FindingId,
    scroll: u16,
    area: Rect,
) -> u16 {
    let Some(finding) = screen.finding(id) else {
        return 0;
    };
    let lines: Vec<Line<'_>> =
        show::describe(finding, screen.read_at()).into_iter().map(Line::from).collect();
    let paragraph = Paragraph::new(Text::from(lines)).wrap(Wrap { trim: false });
    let rows = paragraph.line_count(area.width);
    let limit = u16::try_from(rows.saturating_sub(usize::from(area.height))).unwrap_or(u16::MAX);
    frame.render_widget(paragraph.scroll((scroll.min(limit), 0)), area);
    limit
}

/// Draws the question of why finding `id` is rejected, with the answer typed so far and the
/// cursor after it.
fn draw_reason(frame: &mut Frame<'_>, id: FindingId, input: &str, area: Rect) {
    let line = Line::from(format!("Why reject #{id}? {}", escape::for_display(input)));
    let end = u16::try_from(line.width()).unwrap_or(u16::MAX);
    frame.render_widget(line, area);
    let x = area.x.saturating_add(end).min(area.right().saturating_sub(1));
    frame.set_cursor_position(Position { x, y: area.y });
}

#[cfg(test)]
mod tests {
    use archer_core::finding::Severity;
    use archer_core::time::Timestamp;
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use ratatui::buffer::{Buffer, Cell};

    use super::*;
    use crate::command::ui::fixture::{Fixture, WORKTREE};
    use crate::command::ui::screen::Key;

    const WIDTH: u16 = 80;

    fn press(screen: Screen, keys: &[Key]) -> Screen {
        keys.iter().fold(screen, |screen, &key| screen.on_key(key).0)
    }

    /// The text of each row of `screen` drawn at `WIDTH` by `height`, without trailing
    /// spaces, and the scroll limit the drawing reported.
    fn drawn(screen: &Screen, height: u16) -> (Vec<String>, u16) {
        let (buffer, limit) = draw(screen, height);
        (text(&buffer), limit)
    }

    fn draw(screen: &Screen, height: u16) -> (Buffer, u16) {
        let mut terminal = Terminal::new(TestBackend::new(WIDTH, height)).unwrap();
        let mut view = View::new(WORKTREE.to_owned());
        let mut limit = 0;
        terminal.draw(|frame| limit = view.draw(frame, screen)).unwrap();
        (terminal.backend().buffer().clone(), limit)
    }

    fn text(buffer: &Buffer) -> Vec<String> {
        let width = usize::from(buffer.area.width);
        buffer
            .content
            .chunks(width)
            .map(|row| row.iter().map(Cell::symbol).collect::<String>().trim_end().to_owned())
            .collect()
    }

    fn shop() -> Fixture {
        Fixture::with(&[
            (Severity::High, "payments/refund.py", "Refund can exceed the captured amount"),
            (Severity::Low, "README.md", "Install step names the wrong binary"),
        ])
    }

    #[test]
    fn the_list_shows_archer_findings_rows_with_the_selection_marked() {
        let fixture = shop();
        let screen = press(Screen::new(fixture.findings(), Timestamp::now()), &[Key::Down]);

        let (buffer, limit) = draw(&screen, 6);

        assert_eq!(
            text(&buffer),
            [
                "Archer: 2 findings to act on in /src/shop",
                "  #1  high  payments/refund.py:88  Refund can exceed the captured amount",
                "> #2  low   README.md:88           Install step names the wrong binary",
                "",
                "",
                "a accept  f fixed  r reject  enter show  s snooze  ↑↓ move  ? help  q quit",
            ]
        );
        assert_eq!(limit, 0);
        let selected = buffer.cell((4, 2)).unwrap().modifier;
        let other = buffer.cell((4, 1)).unwrap().modifier;
        assert!(selected.contains(Modifier::REVERSED) && !other.contains(Modifier::REVERSED));
    }

    #[test]
    fn an_empty_list_says_there_is_nothing_to_act_on() {
        let screen = Screen::new(Vec::new(), Timestamp::now());

        let (rows, _) = drawn(&screen, 4);

        assert_eq!(rows[..2], ["Archer: 0 findings to act on in /src/shop", "Nothing to act on."]);
    }

    #[test]
    fn a_finding_is_shown_in_full_as_archer_show_prints_it_and_scrolls() {
        let fixture = shop();
        let screen = press(Screen::new(fixture.findings(), Timestamp::now()), &[Key::Enter]);

        let (rows, limit) = drawn(&screen, 8);

        assert_eq!(
            rows,
            [
                "Archer: 2 findings to act on in /src/shop",
                "#1 Refund can exceed the captured amount",
                "payments/refund.py:88",
                "Repository /src/shop",
                "Severity high, confidence 0.80, category logic, state open",
                "Commit 9fceb02, model qwen2.5-coder:14b",
                "",
                "a accept  f fixed  r reject  esc back  s snooze  ↑↓ scroll  ? help  q quit",
            ]
        );
        // `show` prints 10 lines, and 5 rows show them.
        assert_eq!(limit, 5);

        let scrolled = press(screen.with_scroll_limit(limit), &[Key::Down; 9]);
        let (rows, _) = drawn(&scrolled, 8);
        assert_eq!(
            rows[1..6],
            [
                "",
                "Why Refund can exceed the captured amount.",
                "",
                "Evidence:",
                "    evidence of Refund can exceed the captured amount",
            ]
        );
    }

    #[test]
    fn rejecting_asks_for_a_reason_on_the_status_line_with_the_cursor_after_it() {
        let fixture = shop();
        let screen = press(
            Screen::new(fixture.findings(), Timestamp::now()),
            &[Key::Char('r'), Key::Char('n'), Key::Char('o')],
        );
        let mut terminal = Terminal::new(TestBackend::new(WIDTH, 5)).unwrap();
        let mut view = View::new(WORKTREE.to_owned());

        terminal
            .draw(|frame| {
                view.draw(frame, &screen);
            })
            .unwrap();

        let rows = text(terminal.backend().buffer());
        assert_eq!(rows[3..], ["Why reject #1? no", "enter reject  esc cancel"]);
        assert_eq!(terminal.get_cursor_position().unwrap(), Position { x: 17, y: 3 });
    }

    #[test]
    fn question_mark_shows_the_keys_in_place_of_the_findings() {
        let fixture = shop();
        let screen = press(Screen::new(fixture.findings(), Timestamp::now()), &[Key::Char('?')]);

        let (rows, _) = drawn(&screen, 11);

        assert_eq!(rows[1], "↑↓ j k  move, or scroll the finding shown");
        assert_eq!(rows[8], "q       quit; on the list, esc does too");
        assert_eq!(rows[10], "any key goes back");
    }

    #[test]
    fn the_status_line_shows_the_outcome_of_the_last_change() {
        let fixture = shop();
        let screen = Screen::new(fixture.findings(), Timestamp::now())
            .changed("#1 is fixed, which is final.".to_owned());

        let (rows, _) = drawn(&screen, 5);

        assert_eq!(rows[3], "#1 is fixed, which is final.");
    }

    #[test]
    fn text_from_the_model_is_drawn_escaped() {
        let fixture =
            Fixture::with(&[(Severity::High, "src/a\u{1b}[2J.rs", "Wipes \u{1b}[2J the screen")]);
        let screen = Screen::new(fixture.findings(), Timestamp::now());

        let (rows, _) = drawn(&screen, 4);
        let (detail, _) = drawn(&press(screen, &[Key::Enter]), 6);

        assert_eq!(rows[1], "> #1  high  src/a\\u{001B}[2J.rs:88  Wipes \\u{001B}[2J the screen");
        assert_eq!(detail[1..3], ["#1 Wipes \\u{001B}[2J the screen", "src/a\\u{001B}[2J.rs:88"]);
    }
}
