//! Drawing a [`Live`] screen. It decides nothing: the findings are drawn as `archer ui` draws
//! them, with each row's repository, the activity lines are those plain mode prints, and
//! text from outside Archer is escaped. Like `archer ui` it uses no color, only bold, dim
//! and reverse video, and it draws at any size, leaving out what does not fit.

use std::time::{Duration, Instant};

use archer_core::engine::ReviewStage;
use archer_core::escape;
use ratatui::Frame;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::Line;
use ratatui::widgets::Paragraph;

use super::state::{EngineState, Focus, Live, ModelState, Prompt, Running, ScrollLimits};
use crate::command::engine::clock;
use crate::command::ui::screen::Mode;
use crate::command::ui::view::{FindingsView, Listing, draw_status, repository_name};

const LIST_KEYS: &str =
    "↑↓ move  enter show  a accept  f fixed  r reject  s/S snooze  tab activity  ? help  q quit";
const DETAIL_KEYS: &str =
    "↑↓ scroll  enter back  a accept  f fixed  r reject  s/S snooze  ? help  q quit";
const REASON_KEYS: &str = "enter reject  esc cancel";
const ACTIVITY_KEYS: &str = "↑↓ scroll  tab findings  ? help  q quit";
const CONFIRM_KEYS: &str = "y stop  any other key keeps Archer running";
const HELP_KEYS: &str = "any key goes back";

const CONFIRM_STOP: &str = "Stop Archer? It stops reviewing until you run archer again. y/N";

const HELP: [&str; 12] = [
    "↑↓ j k   move, or scroll a finding shown in full or the activity",
    "enter    show the selected finding in full; enter or esc goes back",
    "a        accept the finding",
    "f        mark it fixed",
    "r        reject it, with a reason you type; esc cancels",
    "s S      snooze it for a day, or a week",
    "tab      move between the findings and the activity",
    "?        show these keys",
    "q        stop Archer, once you say y",
    "ctrl-c   stop Archer at once; a review cut off runs again next start",
    "",
    "Verdicts are yours, recorded as `archer resolve` and `archer snooze` record them.",
];

/// What stays the same from one frame to the next.
pub(super) struct View {
    /// The model that reviews, as the config names it, escaped.
    model: String,
    findings: FindingsView,
}

impl View {
    pub(super) fn new(model: String) -> View {
        View { model, findings: FindingsView::new(Listing::AllRepositories) }
    }

    /// Draws `live` as it is at `now`, and says how far its parts can scroll at this size.
    pub(super) fn draw(
        &mut self,
        frame: &mut Frame<'_>,
        live: &Live,
        now: Instant,
    ) -> ScrollLimits {
        let [header, now_title, now_body, body, status, keys] = Layout::vertical([
            Constraint::Length(1),
            Constraint::Length(1),
            Constraint::Length(2),
            Constraint::Min(0),
            Constraint::Length(1),
            Constraint::Length(1),
        ])
        .areas(frame.area());
        frame.render_widget(Line::styled(self.header(live), bold()), header);
        frame.render_widget(Line::styled("Now", bold()), now_title);
        frame.render_widget(Paragraph::new(now_lines(live, now)), now_body);

        let screen = live.findings();
        let mut limits = ScrollLimits::default();
        match (live.prompt(), screen.mode()) {
            (Some(Prompt::Help), _) => {
                frame.render_widget(Paragraph::new(HELP.map(Line::raw).to_vec()), body);
            }
            (None | Some(Prompt::ConfirmStop), Mode::Detail { .. }) => {
                limits.detail = self.findings.draw(frame, screen, body);
            }
            (None | Some(Prompt::ConfirmStop), Mode::List | Mode::Reason { .. }) => {
                let [findings_title, findings, activity_title, activity] = Layout::vertical([
                    Constraint::Length(1),
                    Constraint::Fill(1),
                    Constraint::Length(1),
                    Constraint::Fill(1),
                ])
                .areas(body);
                let count = screen.findings().len();
                let title = format!("Findings to act on ({count})");
                frame.render_widget(
                    section_title(title, live.focus() == Focus::Findings),
                    findings_title,
                );
                self.findings.draw(frame, screen, findings);
                let focused = live.focus() == Focus::Activity;
                frame.render_widget(section_title("Activity".to_owned(), focused), activity_title);
                limits.activity = draw_activity(frame, live, activity);
            }
        }

        match live.prompt() {
            Some(Prompt::ConfirmStop) => frame.render_widget(Line::raw(CONFIRM_STOP), status),
            Some(Prompt::Help) => {}
            None => match stopping_line(live) {
                Some(stopping) if !matches!(screen.mode(), Mode::Reason { .. }) => {
                    frame.render_widget(Line::raw(stopping), status);
                }
                _ => draw_status(frame, screen, status),
            },
        }
        let help = match (live.prompt(), screen.mode(), live.focus()) {
            (Some(Prompt::ConfirmStop), ..) => CONFIRM_KEYS,
            (Some(Prompt::Help), ..) => HELP_KEYS,
            (None, Mode::Reason { .. }, _) => REASON_KEYS,
            (None, Mode::Detail { .. }, _) => DETAIL_KEYS,
            (None, Mode::List, Focus::Findings) => LIST_KEYS,
            (None, Mode::List, Focus::Activity) => ACTIVITY_KEYS,
        };
        frame.render_widget(Line::styled(help, Style::new().add_modifier(Modifier::DIM)), keys);
        limits
    }

    fn header(&self, live: &Live) -> String {
        let model = match live.model() {
            ModelState::Connecting => "connecting",
            ModelState::Ready => "ready",
            ModelState::Unavailable => "unavailable",
        };
        let engine = match live.engine_state() {
            EngineState::Watching => "watching for commits",
            EngineState::Reviewing => "reviewing",
            EngineState::ModelUnavailable => "reviews wait for the model",
            EngineState::ConfigInvalid => "reviews wait for config.toml to be fixed",
            EngineState::Stopping => "stopping",
        };
        format!(
            "archer {} · model {} {model} · {} queued · {engine}",
            archer_core::VERSION,
            self.model,
            live.queued()
        )
    }
}

fn bold() -> Style {
    Style::new().add_modifier(Modifier::BOLD)
}

/// A section's title, in reverse video while the keys move in it.
fn section_title(title: String, focused: bool) -> Line<'static> {
    let style = if focused { bold().add_modifier(Modifier::REVERSED) } else { bold() };
    Line::styled(title, style)
}

/// What the review in progress is doing, or that none is.
fn now_lines(live: &Live, now: Instant) -> Vec<Line<'static>> {
    let Some(review) = live.review() else {
        let watching = match live.last_finished() {
            Some(at) => format!("Watching for commits. The last review finished at {}.", clock(at)),
            None => "Watching for commits.".to_owned(),
        };
        return vec![Line::raw(watching)];
    };
    let mut what = format!("{}  {}", repository_name(&review.worktree), review.target.short());
    if let Some(subject) = &review.subject {
        what.push_str("  ");
        what.push_str(&escape::for_display(subject));
    }
    vec![Line::raw(what), Line::raw(progress(review, now))]
}

/// The stage of `review`, how long it has run, its model calls and the time it has left.
fn progress(review: &Running, now: Instant) -> String {
    let mut parts =
        vec![review.stage.map_or("starting", |stage| stage_label(stage.stage)).to_owned()];
    parts.push(duration(now.saturating_duration_since(review.started)));
    if let Some(stage) = review.stage {
        match stage.model_calls {
            0 => {}
            1 => parts.push("1 model call".to_owned()),
            calls => parts.push(format!("{calls} model calls")),
        }
        if let Some((left, at)) = stage.time_left {
            let left = left.saturating_sub(now.saturating_duration_since(at));
            parts.push(format!("{} left", duration(left)));
        }
    }
    parts.join(" · ")
}

fn stage_label(stage: ReviewStage) -> &'static str {
    match stage {
        ReviewStage::Triage => "triage",
        ReviewStage::Context => "gathering context",
        ReviewStage::Correctness => "correctness pass",
        ReviewStage::Security => "security pass",
        ReviewStage::Intent => "intent pass",
        ReviewStage::WholeChangePlan => "whole-change pass, planning lookups",
        ReviewStage::WholeChange => "whole-change pass",
        ReviewStage::Refutation => "refuting findings",
    }
}

/// `duration` to the second, as `45s`, `3m 07s` or `1h 02m`.
fn duration(duration: Duration) -> String {
    let seconds = duration.as_secs();
    match (seconds / 3600, seconds / 60 % 60, seconds % 60) {
        (0, 0, seconds) => format!("{seconds}s"),
        (0, minutes, seconds) => format!("{minutes}m {seconds:02}s"),
        (hours, minutes, _) => format!("{hours}h {minutes:02}m"),
    }
}

/// What the status line says while Archer stops.
fn stopping_line(live: &Live) -> Option<String> {
    if live.engine_state() != EngineState::Stopping {
        return None;
    }
    Some(match live.review() {
        Some(review) => format!(
            "Stopping once the review of {} finishes. Ctrl-C stops at once; the review then runs again next start.",
            review.target.short()
        ),
        None => "Stopping.".to_owned(),
    })
}

/// Draws the newest activity lines that fit in `area`, scrolled up as `live` is, newest at
/// the bottom, and says how far it can scroll.
fn draw_activity(frame: &mut Frame<'_>, live: &Live, area: Rect) -> usize {
    let lines = live.activity();
    let rows = usize::from(area.height);
    let limit = lines.len().saturating_sub(rows);
    let end = lines.len() - live.activity_scroll().min(limit);
    let shown: Vec<Line<'_>> = lines[end.saturating_sub(rows)..end]
        .iter()
        .map(|line| Line::raw(format!("{} {}", clock(line.at), line.text)))
        .collect();
    frame.render_widget(Paragraph::new(shown), area);
    limit
}

#[cfg(test)]
mod tests {
    use archer_core::engine::Activity;
    use archer_core::finding::{AgentAction, AgentActionKind, Severity};
    use archer_core::queue::Target;
    use archer_core::time::Timestamp;
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use ratatui::buffer::{Buffer, Cell};

    use super::*;
    use crate::command::live::state::Read;
    use crate::command::ui::fixture::{Fixture, WORKTREE};
    use crate::command::ui::screen::Key;

    const COMMIT: &str = "9fceb02d0ae598e95dc970b74767f19372d61af8";
    /// 09:40:05Z.
    const T0: Timestamp = Timestamp::from_millis(1_765_532_405_000);

    fn at(seconds: i64) -> Timestamp {
        Timestamp::from_millis(T0.as_millis() + seconds * 1000)
    }

    fn shop() -> Fixture {
        Fixture::with(&[
            (Severity::High, "payments/refund.py", "Refund can exceed the captured amount"),
            (Severity::Low, "README.md", "Install step names the wrong binary"),
        ])
    }

    fn live(fixture: &Fixture) -> Live {
        let read = Read { findings: fixture.findings(), queued: 2, agent_actions: Vec::new() };
        Live::new(read, T0)
    }

    fn press(live: Live, keys: &[Key]) -> Live {
        keys.iter().fold(live, |live, &key| live.on_key(key).0)
    }

    fn draw(live: &Live, width: u16, height: u16, now: Instant) -> (Buffer, ScrollLimits) {
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        let mut view = View::new("qwen2.5-coder:14b".to_owned());
        let mut limits = ScrollLimits::default();
        terminal.draw(|frame| limits = view.draw(frame, live, now)).unwrap();
        (terminal.backend().buffer().clone(), limits)
    }

    fn text(buffer: &Buffer) -> Vec<String> {
        let width = usize::from(buffer.area.width);
        buffer
            .content
            .chunks(width)
            .map(|row| row.iter().map(Cell::symbol).collect::<String>().trim_end().to_owned())
            .collect()
    }

    fn drawn(live: &Live, width: u16, height: u16, now: Instant) -> Vec<String> {
        text(&draw(live, width, height, now).0)
    }

    fn reviewing(fixture: &Fixture, start: Instant) -> Live {
        let mut live = live(fixture);
        let job = fixture.job(COMMIT);
        live.on_activity(&Activity::ModelReady { model: "m@sha256:1".to_owned() }, at(0), start);
        let started = Activity::JobStarted {
            job,
            target: Target::Commit(COMMIT.parse().unwrap()),
            worktree: WORKTREE.into(),
        };
        live.on_activity(&started, at(1), start);
        let stage = Activity::StageStarted {
            job,
            stage: ReviewStage::Correctness,
            model_calls: 1,
            time_left: Some(Duration::from_secs(240)),
        };
        live.on_activity(&stage, at(2), start);
        live.with_subject(job, "Fix refund \u{1b}[2Jrounding".to_owned())
    }

    #[test]
    fn a_review_in_progress_shows_its_commit_stage_time_and_calls_with_the_findings_and_activity() {
        let fixture = shop();
        let start = Instant::now();
        let live = reviewing(&fixture, start);

        let rows = drawn(&live, 100, 14, start + Duration::from_secs(72));

        assert_eq!(
            rows,
            [
                format!(
                    "archer {} · model qwen2.5-coder:14b ready · 2 queued · reviewing",
                    archer_core::VERSION
                ),
                "Now".to_owned(),
                "shop  9fceb02  Fix refund \\u{001B}[2Jrounding".to_owned(),
                "correctness pass · 1m 12s · 1 model call · 2m 48s left".to_owned(),
                "Findings to act on (2)".to_owned(),
                "> shop  #1  high  payments/refund.py:88  Refund can exceed the captured amount"
                    .to_owned(),
                "  shop  #2  low   README.md:88           Install step names the wrong binary"
                    .to_owned(),
                String::new(),
                "Activity".to_owned(),
                "09:40:05Z model    m@sha256:1 is ready".to_owned(),
                "09:40:06Z review   9fceb02  shop".to_owned(),
                String::new(),
                String::new(),
                LIST_KEYS.to_owned(),
            ]
        );
    }

    #[test]
    fn the_focused_section_s_title_is_in_reverse_video() {
        let fixture = shop();
        let live = live(&fixture);
        let reversed = |buffer: &Buffer, row| {
            buffer.cell((0, row)).unwrap().modifier.contains(Modifier::REVERSED)
        };

        let (buffer, _) = draw(&live, 80, 12, Instant::now());
        assert!(reversed(&buffer, 4) && !reversed(&buffer, 7), "{:?}", text(&buffer));
        let (buffer, _) = draw(&press(live, &[Key::Tab]), 80, 12, Instant::now());
        assert!(!reversed(&buffer, 4) && reversed(&buffer, 7), "{:?}", text(&buffer));
        assert_eq!(text(&buffer)[11], ACTIVITY_KEYS);
    }

    #[test]
    fn idle_it_says_it_watches_and_when_the_last_review_finished() {
        let fixture = shop();
        let start = Instant::now();
        let mut live = reviewing(&fixture, start);
        assert_eq!(
            drawn(&live, 80, 12, start)[2..4],
            [
                "shop  9fceb02  Fix refund \\u{001B}[2Jrounding",
                "correctness pass · 0s · 1 model call · 4m 00s left"
            ]
        );
        let job = fixture.job(COMMIT);
        let finished = Activity::JobFinished {
            job,
            target: Target::Commit(COMMIT.parse().unwrap()),
            outcome: archer_core::engine::Outcome::Failed,
            summary: None,
        };
        live.on_activity(&finished, at(3), start);

        let rows = drawn(&live, 80, 12, start);
        assert_eq!(
            rows[0],
            format!(
                "archer {} · model qwen2.5-coder:14b ready · 2 queued · watching for commits",
                archer_core::VERSION
            )
        );
        assert_eq!(
            rows[2..4],
            ["Watching for commits. The last review finished at 09:40:08Z.", ""]
        );
        assert_eq!(
            drawn(
                &Live::new(Read { findings: Vec::new(), queued: 0, agent_actions: Vec::new() }, T0),
                80,
                12,
                start
            )[2],
            "Watching for commits."
        );
    }

    #[test]
    fn the_activity_shows_the_newest_lines_and_scrolls_back() {
        let fixture = shop();
        let mut live = live(&fixture);
        for count in 1..=6 {
            live.on_activity(
                &Activity::SnoozesReopened { count },
                at(count.try_into().unwrap()),
                Instant::now(),
            );
        }
        let id = fixture.findings()[0].id;
        let delivered = AgentAction {
            finding: id,
            agent: archer_core::agent::Agent::Claude,
            at: at(7),
            kind: AgentActionKind::Delivered { session: None },
        };
        let live = live.reread(
            Read { findings: fixture.findings(), queued: 0, agent_actions: vec![delivered] },
            T0,
        );

        let (buffer, limits) = draw(&live, 80, 12, Instant::now());
        let rows = text(&buffer);
        assert_eq!(
            rows[8..10],
            [
                "09:40:11Z snooze   6 snoozed findings reopened".to_owned(),
                format!("09:40:12Z sent     #{id} to claude")
            ]
        );
        assert_eq!(limits.activity, 5);

        let scrolled = press(live.with_scroll_limits(limits), &[Key::Tab, Key::Up, Key::Up]);
        let rows = drawn(&scrolled, 80, 12, Instant::now());
        assert_eq!(
            rows[8..10],
            [
                "09:40:09Z snooze   4 snoozed findings reopened",
                "09:40:10Z snooze   5 snoozed findings reopened"
            ]
        );
    }

    #[test]
    fn a_finding_in_full_takes_the_body_and_scrolls() {
        let fixture = shop();
        let live = press(live(&fixture), &[Key::Enter]);

        let (buffer, limits) = draw(&live, 80, 12, Instant::now());

        let rows = text(&buffer);
        assert_eq!(
            rows[4..7],
            [
                "#1 Refund can exceed the captured amount",
                "payments/refund.py:88",
                "Repository /src/shop"
            ]
        );
        assert_eq!(rows[11], DETAIL_KEYS);
        assert_eq!(limits.detail, 4, "`show` prints 10 lines, and 6 rows show them");
    }

    #[test]
    fn q_asks_on_the_status_line_and_stopping_says_what_it_waits_for() {
        let fixture = shop();
        let start = Instant::now();
        let asking = press(reviewing(&fixture, start), &[Key::Char('q')]);

        let rows = drawn(&asking, 120, 12, start);
        assert_eq!(rows[10..], [CONFIRM_STOP, CONFIRM_KEYS]);

        let stopping = press(asking, &[Key::Char('y')]);
        let rows = drawn(&stopping, 120, 12, start);
        assert!(rows[0].ends_with("· stopping"), "{}", rows[0]);
        assert_eq!(
            rows[10],
            "Stopping once the review of 9fceb02 finishes. Ctrl-C stops at once; the review then runs again next start."
        );
    }

    #[test]
    fn question_mark_shows_the_keys() {
        let fixture = shop();
        let live = press(live(&fixture), &[Key::Char('?')]);

        let rows = drawn(&live, 80, 18, Instant::now());

        assert_eq!(rows[4], HELP[0]);
        assert_eq!(rows[17], HELP_KEYS);
    }

    #[test]
    fn it_draws_at_any_size_without_failing() {
        let fixture = shop();
        let start = Instant::now();
        let screens = [
            reviewing(&fixture, start),
            press(reviewing(&fixture, start), &[Key::Enter]),
            press(reviewing(&fixture, start), &[Key::Char('r'), Key::Char('x')]),
            press(reviewing(&fixture, start), &[Key::Char('?')]),
            press(reviewing(&fixture, start), &[Key::Char('q')]),
        ];
        for live in &screens {
            for (width, height) in [(0, 0), (1, 1), (5, 2), (20, 4), (40, 8), (200, 60)] {
                draw(live, width, height, start);
            }
        }
        let rows = drawn(&screens[0], 20, 3, start);
        assert_eq!(
            rows[0],
            format!("archer {} · model qwen2.5-coder:14b", archer_core::VERSION)
                .chars()
                .take(20)
                .collect::<String>()
        );
    }
}
