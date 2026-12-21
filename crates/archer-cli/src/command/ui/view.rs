//! Drawing a [`Screen`]. It decides nothing: the list holds the findings `archer findings`
//! prints, in rows fitted to the width, and a finding in full is what `archer show` prints.
//! Both escape text from outside Archer, as this escapes the reason being typed. No color is
//! used, so `NO_COLOR` holds; the selection is shown in reverse video.

use archer_core::escape;
use archer_core::finding::FindingId;
use ratatui::Frame;
use ratatui::layout::{Constraint, Layout, Position, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Text};
use ratatui::widgets::{HighlightSpacing, List, ListState, Paragraph, Wrap};

use super::keys::{self, Hint};
use super::screen::{Mode, Screen};
use super::{fit, rows};
use crate::command::show::{self, Shown};
use crate::command::snippet::Snippet;

/// From this many columns on, the selected finding is drawn in full beside the list.
const SIDE_BY_SIDE_COLUMNS: u16 = 110;
/// A list beside a finding is no wider, since its rows then take two lines each.
const MAX_LIST_COLUMNS: u16 = 56;

/// Before the selected row, which is also in reverse video.
const SELECTED: &str = "> ";

/// What the help page says of the keys that are `archer ui`'s own.
const OWN_HELP: &[Hint] =
    &[Hint("?", "show these keys"), Hint("q", "quit; on the list, esc does too")];

/// What stays the same from one frame to the next of `archer ui`.
pub(super) struct View {
    /// The worktree whose repository's findings are shown, as people read it.
    worktree: String,
    findings: FindingsView,
}

impl View {
    pub(super) fn new(worktree: String) -> View {
        View { worktree, findings: FindingsView::default() }
    }

    /// Draws `screen`, with the code `snippet` of the finding in full, and says how far that
    /// can scroll at this size.
    pub(super) fn draw(
        &mut self,
        frame: &mut Frame<'_>,
        screen: &Screen,
        snippet: Option<&Snippet>,
    ) -> u16 {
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
            keys::draw_help(frame, &[keys::FINDINGS_HELP, OWN_HELP, keys::MARKS_HELP], body);
            frame.render_widget(keys::of(keys::HELP), keys);
            return 0;
        }
        let scroll_limit = self.findings.draw(frame, screen, snippet, body);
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

/// Whether a screen `width` columns wide shows the list and the selected finding at once.
fn shows_both(width: u16) -> bool {
    width >= SIDE_BY_SIDE_COLUMNS
}

/// The list of findings, or one of them in full, as every screen of findings draws it.
#[derive(Default)]
pub(crate) struct FindingsView {
    /// Where the list is scrolled to, which ratatui keeps so that it scrolls only when the
    /// selection leaves the rows shown.
    list: ListState,
}

impl FindingsView {
    /// Draws the list, or the finding shown in full with the code `snippet`, in `area`, or
    /// both side by side where it is wide enough, and says how far a finding shown in full can
    /// scroll there.
    pub(crate) fn draw(
        &mut self,
        frame: &mut Frame<'_>,
        screen: &Screen,
        snippet: Option<&Snippet>,
        area: Rect,
    ) -> u16 {
        let beside = shows_both(area.width);
        let scroll = match screen.mode() {
            Mode::Detail { scroll, .. } => Some(*scroll),
            Mode::List | Mode::Reason { .. } => None,
        };
        let Some(finding) = screen.in_full(beside) else {
            self.draw_list(frame, screen, area);
            return 0;
        };
        let lines = show::describe(finding, snippet, screen.read_at());
        let detail = if beside { self.draw_list_beside(frame, screen, area) } else { area };
        if let Some(scroll) = scroll {
            return draw_detail(frame, lines, scroll, detail);
        }
        draw_start(frame, lines, detail);
        0
    }

    /// Draws the list on the left of `area` and a rule after it, and gives what is left.
    fn draw_list_beside(&mut self, frame: &mut Frame<'_>, screen: &Screen, area: Rect) -> Rect {
        let [list, rule, rest] = Layout::horizontal([
            Constraint::Length((area.width * 2 / 5).min(MAX_LIST_COLUMNS)),
            Constraint::Length(3),
            Constraint::Fill(1),
        ])
        .areas(area);
        self.draw_list(frame, screen, list);
        let bar = Line::styled(" │", faint());
        frame.render_widget(Paragraph::new(vec![bar; usize::from(rule.height)]), rule);
        rest
    }

    fn draw_list(&mut self, frame: &mut Frame<'_>, screen: &Screen, area: Rect) {
        if screen.findings().is_empty() {
            frame.render_widget(Line::raw("Nothing to act on."), area);
            return;
        }
        let room = usize::from(area.width).saturating_sub(fit::width(SELECTED));
        let selected = Style::new().add_modifier(Modifier::REVERSED).remove_modifier(Modifier::DIM);
        let list = List::new(rows::rows(screen.findings(), screen.read_at(), room))
            .highlight_symbol(SELECTED)
            .highlight_spacing(HighlightSpacing::Always)
            .highlight_style(selected);
        self.list.select(screen.selected());
        frame.render_stateful_widget(list, area, &mut self.list);
    }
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

/// Draws `lines`, a finding in full, from row `scroll`, and says how far they can scroll.
fn draw_detail(frame: &mut Frame<'_>, lines: Vec<Shown>, scroll: u16, area: Rect) -> u16 {
    let (paragraph, rows) = in_full(lines, area.width);
    let limit = u16::try_from(rows.saturating_sub(usize::from(area.height))).unwrap_or(u16::MAX);
    frame.render_widget(paragraph.scroll((scroll.min(limit), 0)), area);
    limit
}

/// Draws as many of `lines`, a finding in full, as fit in `area`, and says how to read the
/// rest when they do not all fit.
fn draw_start(frame: &mut Frame<'_>, lines: Vec<Shown>, area: Rect) {
    let (paragraph, rows) = in_full(lines, area.width);
    if rows <= usize::from(area.height) {
        frame.render_widget(paragraph, area);
        return;
    }
    let [start, more] = Layout::vertical([Constraint::Fill(1), Constraint::Length(1)]).areas(area);
    frame.render_widget(paragraph, start);
    let hidden = rows - usize::from(start.height);
    let more_text = format!("↓ {hidden} more rows, enter to scroll");
    frame.render_widget(Line::styled(more_text, faint()), more);
}

/// `lines`, a finding in full, wrapped to `width`, and how many rows they take. Its own code is
/// shown whole, going on under its start and not under the line's number, and a line around it
/// is cut.
fn in_full(lines: Vec<Shown>, width: u16) -> (Paragraph<'static>, usize) {
    let mut drawn = Vec::new();
    for line in lines {
        match line {
            Shown::Title(title) => {
                drawn.push(Line::styled(title, Style::new().add_modifier(Modifier::BOLD)));
            }
            Shown::Place(text) | Shown::Body(text) => drawn.push(Line::raw(text)),
            Shown::About(text) => drawn.push(Line::styled(text, faint())),
            Shown::Code { gutter, code, of_finding } => {
                let gutter_width = fit::width(&gutter);
                let room = usize::from(width).saturating_sub(gutter_width);
                if !of_finding {
                    let code = fit::cut(&code, room);
                    drawn.push(Line::styled(format!("{gutter}{code}"), faint()));
                    continue;
                }
                for (i, piece) in fit::wrapped(&code, room).into_iter().enumerate() {
                    let gutter = if i == 0 { gutter.clone() } else { " ".repeat(gutter_width) };
                    drawn.push(Line::raw(format!("{gutter}{piece}")));
                }
            }
        }
    }
    let paragraph = Paragraph::new(Text::from(drawn)).wrap(Wrap { trim: false });
    let rows = paragraph.line_count(width);
    (paragraph, rows)
}

fn faint() -> Style {
    Style::new().add_modifier(Modifier::DIM)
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
    use crate::command::snippet::CodeLine;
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
        terminal.draw(|frame| limit = view.draw(frame, screen, None)).unwrap();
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
    fn the_list_shows_a_row_a_finding_with_the_selection_marked() {
        let fixture = shop();
        let screen = press(Screen::new(fixture.findings(), Timestamp::now()), &[Key::Down]);

        let (buffer, limit) = draw(&screen, 6);

        assert_eq!(
            text(&buffer),
            [
                "Archer: 2 findings to act on in /src/shop",
                "  high  #1  Refund can exceed the captured amount  payments/refund.py:88",
                "> low   #2  Install step names the wrong binary    README.md:88",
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
    fn a_finding_is_shown_in_full_with_its_evidence_when_there_is_no_code_and_scrolls() {
        let fixture = shop();
        let screen = press(Screen::new(fixture.findings(), Timestamp::now()), &[Key::Enter]);

        let (rows, limit) = drawn(&screen, 8);

        assert_eq!(
            rows,
            [
                "Archer: 2 findings to act on in /src/shop",
                "high  #1  Refund can exceed the captured amount",
                "payments/refund.py:88",
                "",
                "Why Refund can exceed the captured amount.",
                "",
                "",
                "a accept  f fixed  r reject  n/p next  esc back  s snooze  ? help  q quit",
            ]
        );
        // `show` prints 11 lines, and 5 rows show them.
        assert_eq!(limit, 6);

        let scrolled = press(screen.with_scroll_limit(limit), &[Key::Down; 9]);
        let (rows, _) = drawn(&scrolled, 8);
        assert_eq!(
            rows[1..6],
            [
                "    evidence of Refund can exceed the captured amount",
                "",
                "State open, confidence 0.80, category logic",
                "Repository /src/shop, commit 9fceb02",
                "Model qwen2.5-coder:14b",
            ]
        );
    }

    fn code() -> Snippet {
        let line = |number, text: &str| CodeLine {
            number,
            text: text.to_owned(),
            of_finding: number == 100,
        };
        Snippet {
            lines: vec![
                line(99, "def refund(order, amount, card, reason, requested_by):"),
                line(100, "    if amount <= order.total and order.currency == card.currency:"),
            ],
        }
    }

    fn drawn_with_code(screen: &Screen, width: u16, height: u16) -> Vec<String> {
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        let mut view = View::new(WORKTREE.to_owned());
        terminal
            .draw(|frame| {
                view.draw(frame, screen, Some(&code()));
            })
            .unwrap();
        text(terminal.backend().buffer())
    }

    #[test]
    fn the_code_has_line_numbers_and_only_the_finding_s_own_lines_are_wrapped() {
        let fixture = shop();
        let screen = press(Screen::new(fixture.findings(), Timestamp::now()), &[Key::Enter]);

        let rows = drawn_with_code(&screen, 50, 12);

        assert_eq!(
            rows[6..9],
            [
                "   99 │ def refund(order, amount, card, reason, r…",
                "> 100 │     if amount <= order.total and order.cur",
                "        rency == card.currency:",
            ]
        );
    }

    #[test]
    fn a_wide_screen_shows_the_selected_finding_beside_the_list() {
        let fixture = shop();
        let list = Screen::new(fixture.findings(), Timestamp::now());

        let rows = drawn_with_code(&list, 110, 15);
        assert_eq!(
            rows[1..3],
            [
                "> high  Refund can exceed the captured amou… │ high  #1  Refund can exceed the captured amount",
                "  #1    payments/refund.py:88                │ payments/refund.py:88",
            ]
        );
        assert!(rows[7].contains("│ > 100 │     if amount <= order.total"));
        let moved = drawn_with_code(&press(list.clone(), &[Key::Down]), 110, 15);
        assert!(moved[1].ends_with("│ low  #2  Install step names the wrong binary"), "{moved:?}");

        let short = drawn_with_code(&list, 110, 8);
        assert!(short[5].ends_with("│ ↓ 8 more rows, enter to scroll"), "{short:?}");
        let narrow = drawn_with_code(&list, 109, 15);
        assert!(!narrow[1].contains('│'), "{narrow:?}");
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
                view.draw(frame, &screen, None);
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

        let (rows, _) = drawn(&screen, 15);

        assert_eq!(rows[1], "↑↓ j k  move, or scroll the finding shown");
        assert_eq!(rows[9], "q       quit; on the list, esc does too");
        assert_eq!(rows[14], "any key goes back");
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

        assert_eq!(rows[1], "> high  #1  Wipes \\u{001B}[2J the screen  src/a\\u{001B}[2J.rs:88");
        assert_eq!(
            detail[1..3],
            ["high  #1  Wipes \\u{001B}[2J the screen", "src/a\\u{001B}[2J.rs:88"]
        );
    }
}
