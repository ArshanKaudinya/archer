//! Drawing a [`Screen`]. It decides nothing: the list holds the findings `archer findings`
//! prints, in rows fitted to the width, and a finding in full is what `archer show` prints.
//! Both escape text from outside Archer, as this escapes the reason being typed. Only the
//! severity is colored, unless `NO_COLOR` is set; the selection is shown in reverse video.

use archer_core::escape;
use ratatui::Frame;
use ratatui::layout::{Constraint, Layout, Position, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span, Text};
use ratatui::widgets::{HighlightSpacing, List, ListItem, ListState, Paragraph, Wrap};

use super::keys::{self, Hint};
use super::palette::Palette;
use super::screen::{Fitted, Mode, Screen};
use super::title::{self, Unseen};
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
    palette: Palette,
    findings: FindingsView,
}

impl View {
    pub(super) fn new(worktree: String, palette: Palette) -> View {
        View { worktree, palette, findings: FindingsView::new(palette) }
    }

    /// Draws `screen`, with the code `snippet` of the finding in full, and says what fits at
    /// this size.
    pub(super) fn draw(
        &mut self,
        frame: &mut Frame<'_>,
        screen: &Screen,
        snippet: Option<&Snippet>,
    ) -> Fitted {
        let [header, body, status, keys] = Layout::vertical([
            Constraint::Length(1),
            Constraint::Min(0),
            Constraint::Length(status_rows(screen, frame.area().width)),
            Constraint::Length(1),
        ])
        .areas(frame.area());

        let about = Some(self.worktree.as_str());
        if screen.shows_help() {
            title::draw(frame, screen, Unseen::default(), bold(), about, self.palette, header);
            keys::draw_help(frame, &[keys::FINDINGS_HELP, OWN_HELP, keys::MARKS_HELP], body);
            frame.render_widget(keys::of(keys::HELP), keys);
            return Fitted::default();
        }
        let (fitted, unseen) = self.findings.draw(frame, screen, snippet, body);
        title::draw(frame, screen, unseen, bold(), about, self.palette, header);
        draw_status(frame, screen, status);
        let hints = match screen.mode() {
            Mode::List => keys::line(keys::LIST, keys.width),
            Mode::Detail { .. } => keys::line(keys::DETAIL, keys.width),
            Mode::Filter => keys::of(keys::TYPING_FILTER),
            Mode::Reason { .. } => keys::of(keys::REASON),
        };
        frame.render_widget(hints, keys);
        fitted
    }
}

/// Whether a screen `width` columns wide shows the list and the selected finding at once.
fn shows_both(width: u16) -> bool {
    width >= SIDE_BY_SIDE_COLUMNS
}

/// The list of findings, or one of them in full, as every screen of findings draws it.
pub(crate) struct FindingsView {
    palette: Palette,
    /// Where the list is scrolled to, which ratatui keeps so that it scrolls only when the
    /// selection leaves the rows shown.
    list: ListState,
}

impl FindingsView {
    pub(crate) fn new(palette: Palette) -> FindingsView {
        FindingsView { palette, list: ListState::default() }
    }

    /// Draws the list, or the finding shown in full with the code `snippet`, in `area`, or
    /// both side by side where it is wide enough, and says what fits there and what does not.
    pub(crate) fn draw(
        &mut self,
        frame: &mut Frame<'_>,
        screen: &Screen,
        snippet: Option<&Snippet>,
        area: Rect,
    ) -> (Fitted, Unseen) {
        let beside = shows_both(area.width);
        let scroll = match screen.mode() {
            Mode::Detail { scroll, .. } => Some(*scroll),
            Mode::List | Mode::Filter | Mode::Reason { .. } => None,
        };
        let Some(finding) = screen.in_full(beside) else {
            return self.draw_list(frame, screen, area);
        };
        let lines = show::describe(finding, snippet, screen.read_at());
        if !beside {
            return draw_detail(frame, lines, scroll.unwrap_or_default(), self.palette, area);
        }
        let [list, rule, detail] = Layout::horizontal([
            Constraint::Length((area.width * 2 / 5).min(MAX_LIST_COLUMNS)),
            Constraint::Length(3),
            Constraint::Fill(1),
        ])
        .areas(area);
        let of_list = self.draw_list(frame, screen, list);
        let bar = Line::styled(" │", faint());
        frame.render_widget(Paragraph::new(vec![bar; usize::from(rule.height)]), rule);
        if let Some(scroll) = scroll {
            return draw_detail(frame, lines, scroll, self.palette, detail);
        }
        draw_start(frame, lines, self.palette, detail);
        of_list
    }

    fn draw_list(
        &mut self,
        frame: &mut Frame<'_>,
        screen: &Screen,
        area: Rect,
    ) -> (Fitted, Unseen) {
        let listed = screen.listed();
        if listed.is_empty() {
            let why = Paragraph::new(why_empty(screen)).wrap(Wrap { trim: true });
            frame.render_widget(why, area);
            return (Fitted::default(), Unseen::default());
        }
        let room = usize::from(area.width).saturating_sub(fit::width(SELECTED));
        let rows = rows::rows(&listed, screen.read_at(), room, self.palette);
        let row_height = rows.first().map_or(1, ListItem::height);
        let selected = Style::new().add_modifier(Modifier::REVERSED).remove_modifier(Modifier::DIM);
        let list = List::new(rows)
            .highlight_symbol(SELECTED)
            .highlight_spacing(HighlightSpacing::Always)
            .highlight_style(selected);
        let page = usize::from(area.height) / row_height;
        let last_offset = listed.len().saturating_sub(page);
        *self.list.offset_mut() = self.list.offset().min(last_offset);
        self.list.select(screen.selected());
        frame.render_stateful_widget(list, area, &mut self.list);

        let above = self.list.offset();
        let below = listed.len().saturating_sub(above + page);
        (Fitted { scroll_limit: 0, page }, Unseen { above, below })
    }
}

/// What an empty list says, with the key that fills it when findings are only left out.
fn why_empty(screen: &Screen) -> &'static str {
    if screen.total() == 0 {
        "Nothing to act on."
    } else if screen.filter().is_empty() {
        "Every finding to act on is report-only, and those are hidden. o shows them."
    } else {
        "No finding listed has that in its title or path. esc clears the filter."
    }
}

/// Draws the text being typed, a filter or why a finding is rejected, or else the outcome of
/// the last change.
pub(crate) fn draw_status(frame: &mut Frame<'_>, screen: &Screen, area: Rect) {
    match screen.mode() {
        Mode::Reason { id, input } => {
            draw_typed(frame, &format!("Why reject #{id}? "), input, area);
        }
        Mode::Filter => draw_typed(frame, "Filter by title or path: ", screen.filter(), area),
        Mode::List | Mode::Detail { .. } => {
            frame.render_widget(outcome(screen), area);
        }
    }
}

/// How many rows [`draw_status`] needs in `width` columns to cut no outcome off.
pub(crate) fn status_rows(screen: &Screen, width: u16) -> u16 {
    if screen.is_typing() {
        return 1;
    }
    u16::try_from(outcome(screen).line_count(width)).unwrap_or(u16::MAX).max(1)
}

/// What came of the last change, wrapped.
fn outcome(screen: &Screen) -> Paragraph<'static> {
    Paragraph::new(screen.status().unwrap_or_default()).wrap(Wrap { trim: true })
}

/// Draws `lines`, a finding in full, from row `scroll`, and says what fits and what does not.
fn draw_detail(
    frame: &mut Frame<'_>,
    lines: Vec<Shown>,
    scroll: u16,
    palette: Palette,
    area: Rect,
) -> (Fitted, Unseen) {
    let (paragraph, rows) = in_full(lines, area.width, palette);
    let limit = u16::try_from(rows.saturating_sub(usize::from(area.height))).unwrap_or(u16::MAX);
    let scroll = scroll.min(limit);
    frame.render_widget(paragraph.scroll((scroll, 0)), area);
    let unseen = Unseen { above: usize::from(scroll), below: usize::from(limit - scroll) };
    (Fitted { scroll_limit: limit, page: usize::from(area.height) }, unseen)
}

/// Draws as many of `lines`, a finding in full, as fit in `area`, and says how to read the
/// rest when they do not all fit.
fn draw_start(frame: &mut Frame<'_>, lines: Vec<Shown>, palette: Palette, area: Rect) {
    let (paragraph, rows) = in_full(lines, area.width, palette);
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
fn in_full(lines: Vec<Shown>, width: u16, palette: Palette) -> (Paragraph<'static>, usize) {
    let mut drawn = Vec::new();
    for line in lines {
        match line {
            Shown::Title { severity, rest } => {
                let severity = Span::styled(severity.as_str(), palette.severity(severity));
                drawn.push(Line::from(vec![severity, Span::raw(rest)]).style(bold()));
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

fn bold() -> Style {
    Style::new().add_modifier(Modifier::BOLD)
}

/// Draws `question` with the `input` typed so far and the cursor after it.
fn draw_typed(frame: &mut Frame<'_>, question: &str, input: &str, area: Rect) {
    let line = Line::from(format!("{question}{}", escape::for_display(input)));
    let end = u16::try_from(line.width()).unwrap_or(u16::MAX);
    frame.render_widget(line, area);
    let x = area.x.saturating_add(end).min(area.right().saturating_sub(1));
    frame.set_cursor_position(Position { x, y: area.y });
}

#[cfg(test)]
mod tests {
    use archer_core::finding::{Gate, Severity};
    use archer_core::time::Timestamp;
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use ratatui::buffer::{Buffer, Cell};
    use ratatui::style::Color;

    use super::*;
    use crate::command::snippet::CodeLine;
    use crate::command::ui::fixture::{Fixture, WORKTREE};
    use crate::command::ui::screen::Key;

    const WIDTH: u16 = 80;

    fn press(screen: Screen, keys: &[Key]) -> Screen {
        keys.iter().fold(screen, |screen, &key| screen.on_key(key).0)
    }

    /// The text of each row of `screen` drawn at `WIDTH` by `height`, without trailing
    /// spaces, and what the drawing said fits.
    fn drawn(screen: &Screen, height: u16) -> (Vec<String>, Fitted) {
        let (buffer, fitted) = draw(screen, height);
        (text(&buffer), fitted)
    }

    fn draw(screen: &Screen, height: u16) -> (Buffer, Fitted) {
        let mut terminal = Terminal::new(TestBackend::new(WIDTH, height)).unwrap();
        let mut view = View::new(WORKTREE.to_owned(), Palette::Colored);
        let mut fitted = Fitted::default();
        terminal.draw(|frame| fitted = view.draw(frame, screen, None)).unwrap();
        (terminal.backend().buffer().clone(), fitted)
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
    fn the_outcome_of_a_change_wraps_above_the_keys_instead_of_being_cut_off() {
        let fixture = shop();
        let outcome = "Accepted #1 as a real bug. It stays under \"accepted\" until it is fixed.";
        let screen = Screen::new(fixture.findings(), Timestamp::from_millis(0));
        let screen = screen.changed(outcome.to_owned());
        let mut terminal = Terminal::new(TestBackend::new(50, 12)).unwrap();
        let mut view = View::new(WORKTREE.to_owned(), Palette::Colored);

        terminal.draw(|frame| _ = view.draw(frame, &screen, None)).unwrap();

        assert_eq!(
            text(terminal.backend().buffer())[8..],
            [
                "",
                "Accepted #1 as a real bug. It stays under",
                "\"accepted\" until it is fixed.",
                "a accept  f fixed  r reject  ? help  q quit",
            ]
        );
    }

    #[test]
    fn the_list_shows_a_row_a_finding_with_the_selection_marked() {
        let fixture = shop();
        let screen = press(Screen::new(fixture.findings(), Timestamp::now()), &[Key::Down]);

        let (buffer, fitted) = draw(&screen, 6);

        assert_eq!(
            text(&buffer),
            [
                "2 findings to act on · 1 high · 1 low · /src/shop                            2/2",
                "  high  #1  Refund can exceed the captured amount  payments/refund.py:88",
                "> low   #2  Install step names the wrong binary    README.md:88",
                "",
                "",
                "a accept  f fixed  r reject  enter show  s snooze  / filter  ? help  q quit",
            ]
        );
        assert_eq!(fitted, Fitted { scroll_limit: 0, page: 3 });
        let selected = buffer.cell((4, 2)).unwrap().modifier;
        let other = buffer.cell((4, 1)).unwrap().modifier;
        assert!(selected.contains(Modifier::REVERSED) && !other.contains(Modifier::REVERSED));
    }

    #[test]
    fn only_the_severity_is_colored_and_without_color_the_text_is_the_same() {
        let fixture = shop();
        let list = Screen::new(fixture.findings(), Timestamp::now());
        let draw = |screen: &Screen, palette| {
            let mut terminal = Terminal::new(TestBackend::new(120, 10)).unwrap();
            let mut view = View::new(WORKTREE.to_owned(), palette);
            terminal.draw(|frame| _ = view.draw(frame, screen, Some(&code()))).unwrap();
            terminal.backend().buffer().clone()
        };
        let colored_text = |buffer: &Buffer, color| -> String {
            let cells = buffer.content.iter().filter(|cell| cell.fg == color);
            cells.map(Cell::symbol).collect()
        };

        for screen in [list.clone(), press(list, &[Key::Enter])] {
            let colored = draw(&screen, Palette::Colored);
            let plain = draw(&screen, Palette::Plain);

            assert_eq!(colored_text(&colored, Color::Red), "highhighhigh", "count, row and title");
            assert_eq!(colored_text(&colored, Color::Cyan), "lowlow", "count and row");
            assert_eq!(text(&colored), text(&plain));
            assert!(plain.content.iter().all(|cell| cell.fg == Color::Reset));
        }
    }

    #[test]
    fn an_empty_list_says_there_is_nothing_to_act_on() {
        let screen = Screen::new(Vec::new(), Timestamp::now());

        let (rows, _) = drawn(&screen, 4);

        assert_eq!(rows[..2], ["0 findings to act on · /src/shop", "Nothing to act on."]);
    }

    #[test]
    fn a_list_that_gets_shorter_scrolls_back_to_fill_the_screen() {
        let titles = ["One", "Two", "Three", "Four", "Five"];
        let fixture = Fixture::with(&titles.map(|title| (Severity::Low, "a.rs", title)));
        let mut findings = fixture.findings();
        findings[4].gate = Gate::Report;
        let mut terminal = Terminal::new(TestBackend::new(WIDTH, 6)).unwrap();
        let mut view = View::new(WORKTREE.to_owned(), Palette::Colored);
        let screen = press(Screen::new(findings, Timestamp::now()), &[Key::End]);
        terminal.draw(|frame| _ = view.draw(frame, &screen, None)).unwrap();
        assert!(text(terminal.backend().buffer())[0].ends_with("↑2  5/5"));

        let shorter = press(screen, &[Key::Char('o')]);
        terminal.draw(|frame| _ = view.draw(frame, &shorter, None)).unwrap();

        let rows = text(terminal.backend().buffer());
        assert!(rows[0].ends_with("↑1  4/4"), "{rows:?}");
        assert!(rows[1].contains("Two") && rows[3].contains("Four"), "{rows:?}");
    }

    #[test]
    fn a_list_that_leaves_findings_out_says_how_to_see_them() {
        let mut findings = shop().findings();
        for finding in &mut findings {
            finding.gate = Gate::Report;
        }
        let screen = Screen::new(findings, Timestamp::now());

        let (hidden, _) = drawn(&press(screen.clone(), &[Key::Char('o')]), 5);
        assert_eq!(
            hidden[..2],
            [
                "0 of 2 findings · 2 report-only hidden · /src/shop",
                "Every finding to act on is report-only, and those are hidden. o shows them.",
            ]
        );

        let typing = press(screen, &[Key::Char('/'), Key::Char('x'), Key::Char('\u{202e}')]);
        let (typing, _) = drawn(&typing, 5);
        assert_eq!(
            typing,
            [
                "0 of 2 findings · matching x\\u{202E} · /src/shop",
                "No finding listed has that in its title or path. esc clears the filter.",
                "",
                "Filter by title or path: x\\u{202E}",
                "enter keep  esc clear",
            ]
        );
    }

    #[test]
    fn a_finding_is_shown_in_full_with_its_evidence_when_there_is_no_code_and_scrolls() {
        let fixture = shop();
        let screen = press(Screen::new(fixture.findings(), Timestamp::now()), &[Key::Enter]);

        let (rows, fitted) = drawn(&screen, 8);

        assert_eq!(
            rows,
            [
                "2 findings to act on · 1 high · 1 low · /src/shop                        ↓6  1/2",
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
        assert_eq!(fitted, Fitted { scroll_limit: 6, page: 5 });

        let scrolled = press(screen.with_fitted(fitted), &[Key::Down; 9]);
        let (rows, _) = drawn(&scrolled, 8);
        assert!(rows[0].ends_with("↑6  1/2"), "{rows:?}");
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
        let mut view = View::new(WORKTREE.to_owned(), Palette::Colored);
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
        let mut view = View::new(WORKTREE.to_owned(), Palette::Colored);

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

        assert_eq!(rows[1], "↑↓ j k     move, or scroll the finding shown");
        assert_eq!(rows[12], "q          quit; on the list, esc does too");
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
