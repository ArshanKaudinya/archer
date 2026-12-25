//! Drawing a [`Live`] screen. It decides nothing: the findings are drawn as `archer ui` draws
//! them, with each row's repository, the activity lines are those plain mode prints, and
//! text from outside Archer is escaped. Like `archer ui` it colors only the severity of
//! a finding, and it draws at any size, leaving out what does not fit.

use std::time::{Duration, Instant};

use archer_core::engine::ReviewStage;
use archer_core::escape;
use archer_core::queue::{NextTry, Problem};
use ratatui::Frame;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Paragraph, Wrap};

use super::state::{EngineState, Focus, Live, ModelState, Paused, Remedy, Running, ScrollLimits};
use crate::command::snippet::Snippet;
use crate::command::ui::fit;
use crate::command::ui::keys::{self, Hint};
use crate::command::ui::palette::Palette;
use crate::command::ui::rows::repository_name;
use crate::command::ui::screen::Mode;
use crate::command::ui::title;
use crate::command::ui::view::{FindingsView, draw_status, status_rows};

const LIST_KEYS: &[Hint] = &[
    keys::ACCEPT,
    keys::FIXED,
    keys::REJECT,
    keys::SHOW,
    keys::SNOOZE,
    Hint("tab", "activity"),
    keys::FILTER,
    keys::MOVE,
];
const ACTIVITY_KEYS: &[Hint] = &[keys::SCROLL, Hint("tab", "findings")];
const CONFIRM_KEYS: &[Hint] = &[Hint("y", "stop"), Hint("any other key", "keeps it running")];

const CONFIRM_STOP: &str = "Stop Archer and its reviews? y/N";

/// What the help page says of the keys that are the live screen's own.
const OWN_HELP: &[Hint] = &[
    Hint("tab", "move between findings and activity"),
    Hint("?", "show these keys"),
    Hint("q", "stop Archer, once you say y"),
    Hint("ctrl-c", "stop at once, even during a review"),
];

const RUN_ELSEWHERE: &str = "Run in another terminal:";

/// The rows of "Now", which only grow while reviews are paused or one failed.
const NOW_ROWS: u16 = 2;

/// Why a review failed is cut to this many characters, so that a server's answer cannot push
/// the findings off the screen.
const MAX_REASON_CHARS: usize = 200;

/// What stays the same from one frame to the next.
pub(super) struct View {
    /// The model that reviews, as the config names it, escaped.
    model: String,
    palette: Palette,
    findings: FindingsView,
}

impl View {
    pub(super) fn new(model: String, palette: Palette) -> View {
        View { model, palette, findings: FindingsView::new(palette) }
    }

    /// Draws `live` as it is at `now`, with the code `snippet` of the finding in full, and says
    /// how far its parts can scroll at this size.
    pub(super) fn draw(
        &mut self,
        frame: &mut Frame<'_>,
        live: &Live,
        snippet: Option<&Snippet>,
        now: Instant,
    ) -> ScrollLimits {
        let screen = live.findings();
        let (now_panel, now_rows) = now_panel(live, now, frame.area().width);
        let [header, now_title, now_body, body, status, keys_area] = Layout::vertical([
            Constraint::Length(1),
            Constraint::Length(1),
            Constraint::Length(now_rows),
            Constraint::Min(0),
            Constraint::Length(status_rows(screen, frame.area().width)),
            Constraint::Length(1),
        ])
        .areas(frame.area());
        frame.render_widget(self.header(live, header.width), header);
        if screen.shows_help() {
            let page = now_title.union(body);
            keys::draw_help(frame, &[keys::FINDINGS_HELP, OWN_HELP, keys::MARKS_HELP], page);
            frame.render_widget(keys::of(keys::HELP), keys_area);
            return ScrollLimits::default();
        }
        frame.render_widget(Line::styled("Now", bold()), now_title);
        frame.render_widget(now_panel, now_body);

        let (title_rows, activity_rows) = match screen.mode() {
            Mode::Detail { .. } => (Constraint::Length(0), Constraint::Length(0)),
            Mode::List | Mode::Filter | Mode::Reason { .. } => {
                (Constraint::Length(1), Constraint::Fill(1))
            }
        };
        let [findings_title, findings, activity_title, activity] = Layout::vertical([
            Constraint::Length(1),
            Constraint::Fill(1),
            title_rows,
            activity_rows,
        ])
        .areas(body);
        let mut limits = ScrollLimits::default();
        let (fitted, unseen) = self.findings.draw(frame, screen, snippet, findings);
        limits.findings = fitted;
        let style = section_style(live.focus() == Focus::Findings);
        title::draw(frame, screen, unseen, style, None, self.palette, findings_title);
        let style = section_style(live.focus() == Focus::Activity);
        frame.render_widget(Span::styled("Activity", style), activity_title);
        limits.activity = draw_activity(frame, live, activity);

        if live.asks_to_stop() {
            frame.render_widget(Line::raw(CONFIRM_STOP), status);
            frame.render_widget(keys::of(CONFIRM_KEYS), keys_area);
            return limits;
        }
        match stopping_line(live) {
            Some(stopping) if !screen.is_typing() => {
                frame.render_widget(Line::raw(stopping), status);
            }
            _ => draw_status(frame, screen, status),
        }
        let hints = match (screen.mode(), live.focus()) {
            (Mode::Reason { .. }, _) => keys::of(keys::REASON),
            (Mode::Filter, _) => keys::of(keys::TYPING_FILTER),
            (Mode::Detail { .. }, _) => keys::line(keys::DETAIL, keys_area.width),
            (Mode::List, Focus::Findings) => keys::line(LIST_KEYS, keys_area.width),
            (Mode::List, Focus::Activity) => keys::line(ACTIVITY_KEYS, keys_area.width),
        };
        frame.render_widget(hints, keys_area);
        limits
    }

    /// What the engine does, and then as much else as fits in `width` columns.
    fn header(&self, live: &Live, width: u16) -> Line<'static> {
        let model = match live.model() {
            ModelState::Connecting => "connecting",
            ModelState::Ready => "ready",
            ModelState::Unavailable(_) => "unavailable",
        };
        let engine = match live.engine_state() {
            EngineState::Watching => "Watching for commits",
            EngineState::Reviewing => "Reviewing",
            EngineState::ModelUnavailable => "Reviews wait for the model",
            EngineState::ConfigInvalid => "Reviews wait for config.toml to be fixed",
            EngineState::Stopping => "Stopping",
        };
        let rest = vec![
            Line::raw(format!("{} queued", live.queued())),
            Line::raw(format!("model {} {model}", self.model)),
            Line::raw(format!("archer {}", archer_core::VERSION)),
        ];
        fit::joined(Span::styled(engine, bold()), rest, usize::from(width))
    }
}

fn bold() -> Style {
    Style::new().add_modifier(Modifier::BOLD)
}

/// How a section's title is drawn: in reverse video while the keys move in it.
fn section_style(focused: bool) -> Style {
    if focused { bold().add_modifier(Modifier::REVERSED) } else { bold() }
}

/// What "Now" shows in `width` columns, and in how many rows: the review in progress, or
/// else why reviews are paused or the last one failed, wrapped so that none of it is cut off,
/// or that none is running.
fn now_panel(live: &Live, now: Instant, width: u16) -> (Paragraph<'static>, u16) {
    let trouble = if live.review().is_some() {
        None
    } else if let Some(paused) = live.paused() {
        Some(paused_lines(paused, width))
    } else {
        live.problem().map(problem_lines)
    };
    let Some(lines) = trouble else {
        return (Paragraph::new(now_lines(live, now)), NOW_ROWS);
    };
    let panel = Paragraph::new(lines).wrap(Wrap { trim: false });
    let rows = u16::try_from(panel.line_count(width)).unwrap_or(u16::MAX);
    (panel, rows.max(NOW_ROWS))
}

/// Why reviews are paused, then what ends it. A command that does not fit in `width` columns
/// beside its label goes on a row of its own, to be copied whole.
fn paused_lines(paused: Paused, width: u16) -> Vec<Line<'static>> {
    let mut lines: Vec<Line<'static>> = paused.why.into_iter().map(Line::raw).collect();
    match paused.remedy {
        Remedy::Advice(advice) => lines.push(Line::raw(advice)),
        Remedy::Command(command) => {
            let beside = Line::raw(format!("{RUN_ELSEWHERE}  {command}"));
            if beside.width() <= usize::from(width) {
                lines.push(beside);
            } else {
                lines.extend([Line::raw(RUN_ELSEWHERE), Line::raw(command)]);
            }
        }
    }
    lines
}

/// What the review in progress is doing, or that none is.
fn now_lines(live: &Live, now: Instant) -> Vec<Line<'static>> {
    let Some(review) = live.review() else {
        let watching = match live.last_finished() {
            Some(at) => {
                format!("Watching for commits. The last review finished at {}.", at.utc_clock())
            }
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

/// Which review failed and whether it is tried again, then why it failed.
fn problem_lines(problem: &Problem) -> Vec<Line<'static>> {
    let next = match problem.next {
        NextTry::Never => "failed and will not be retried".to_owned(),
        NextTry::Now => "failed, trying again now".to_owned(),
        NextTry::At(at) => format!("failed, next try at {}", at.utc_clock()),
    };
    let what =
        format!("{}  {}  {next}", repository_name(&problem.worktree), problem.target.short());
    let why = problem.error.as_deref().unwrap_or_default();
    let why = escape::for_display_truncated(why, MAX_REASON_CHARS).into_owned();
    vec![Line::raw(what), Line::raw(why)]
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
        ReviewStage::Screening => "screening for kinds of defect",
        ReviewStage::Investigation => "investigating a suspicion",
        ReviewStage::Verification => "verifying a finding",
        ReviewStage::WholeChangePlan => "whole-change pass, planning lookups",
        ReviewStage::WholeChange => "whole-change pass",
        ReviewStage::Hosted => "asking the hosted model",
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
        .map(|line| Line::raw(format!("{} {}", line.at.utc_clock(), line.text)))
        .collect();
    frame.render_widget(Paragraph::new(shown), area);
    limit
}

#[cfg(test)]
mod tests {
    use archer_core::engine::Activity;
    use archer_core::finding::{AgentAction, AgentActionKind, Severity};
    use archer_core::model::ModelError;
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
        Live::new(Read { queued: 2, ..read(fixture) }, T0)
    }

    fn read(fixture: &Fixture) -> Read {
        let findings = fixture.findings();
        Read { findings, queued: 0, problem: None, agent_actions: Vec::new() }
    }

    fn press(live: Live, keys: &[Key]) -> Live {
        keys.iter().fold(live, |live, &key| live.on_key(key).0)
    }

    fn draw(live: &Live, width: u16, height: u16, now: Instant) -> (Buffer, ScrollLimits) {
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        let mut view = View::new("qwen2.5-coder:14b".to_owned(), Palette::Colored);
        let mut limits = ScrollLimits::default();
        terminal.draw(|frame| limits = view.draw(frame, live, None, now)).unwrap();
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
            stage: ReviewStage::Screening,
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
                    "Reviewing · 2 queued · model qwen2.5-coder:14b ready · archer {}",
                    archer_core::VERSION
                ),
                "Now".to_owned(),
                "shop  9fceb02  Fix refund \\u{001B}[2Jrounding".to_owned(),
                "screening for kinds of defect · 1m 12s · 1 model call · 2m 48s left".to_owned(),
                format!("2 findings to act on · 1 high · 1 low{}1/2", " ".repeat(60)),
                "> high  #1  Refund can exceed the captured amount  payments/refund.py:88"
                    .to_owned(),
                "  low   #2  Install step names the wrong binary    README.md:88".to_owned(),
                String::new(),
                "Activity".to_owned(),
                "09:40:05Z model    m@sha256:1 is ready".to_owned(),
                "09:40:06Z review   9fceb02  shop".to_owned(),
                String::new(),
                String::new(),
                "a accept  f fixed  r reject  enter show  s snooze  tab activity  / filter  \
                 ↑↓ move  ? help  q quit"
                    .to_owned(),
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
        assert_eq!(text(&buffer)[11], "↑↓ scroll  tab findings  ? help  q quit");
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
                "screening for kinds of defect · 0s · 1 model call · 4m 00s left"
            ]
        );
        let job = fixture.job(COMMIT);
        let finished = Activity::JobFinished {
            job,
            target: Target::Commit(COMMIT.parse().unwrap()),
            outcome: archer_core::engine::Outcome::Done,
            summary: None,
        };
        live.on_activity(&finished, at(3), start);

        let rows = drawn(&live, 80, 12, start);
        assert_eq!(
            rows[0],
            format!(
                "Watching for commits · 2 queued · model qwen2.5-coder:14b ready · archer {}",
                archer_core::VERSION
            )
        );
        assert_eq!(
            rows[2..4],
            ["Watching for commits. The last review finished at 09:40:08Z.", ""]
        );
        assert_eq!(
            drawn(&Live::new(read(&fixture), T0), 80, 12, start)[2],
            "Watching for commits."
        );
    }

    #[test]
    fn while_the_model_is_missing_now_says_why_and_the_command_whole_at_any_width() {
        let fixture = shop();
        let mut live = live(&fixture);
        let error = ModelError::ModelNotFound { model: "qwen2.5-coder:14b".to_owned() };
        live.on_activity(&Activity::ModelUnavailable { error }, at(0), Instant::now());

        assert_eq!(
            drawn(&live, 80, 12, Instant::now())[1..5],
            [
                "Now",
                "Reviews are paused: qwen2.5-coder:14b is not installed. 2 reviews wait.",
                "Run in another terminal:  ollama pull qwen2.5-coder:14b",
                "2 findings to act on · 1 high · 1 low                                        1/2",
            ]
        );
        assert_eq!(
            drawn(&live, 50, 20, Instant::now())[2..7],
            [
                "Reviews are paused: qwen2.5-coder:14b is not",
                "installed. 2 reviews wait.",
                "Run in another terminal:",
                "ollama pull qwen2.5-coder:14b",
                "2 findings to act on · 1 high · 1 low          1/2",
            ]
        );
    }

    #[test]
    fn a_review_to_be_tried_again_says_when_and_why_it_failed_whole_at_any_width() {
        let fixture = shop();
        let problem = Problem {
            target: Target::Commit(COMMIT.parse().unwrap()),
            worktree: WORKTREE.into(),
            at: at(0),
            error: Some("the model server answered with HTTP status 500: \u{1b}[2J".to_owned()),
            next: NextTry::At(at(5)),
        };
        let live = Live::new(Read { problem: Some(problem), ..read(&fixture) }, T0);

        assert_eq!(
            drawn(&live, 80, 12, Instant::now())[1..5],
            [
                "Now",
                "shop  9fceb02  failed, next try at 09:40:10Z",
                "the model server answered with HTTP status 500: \\u{001B}[2J",
                "2 findings to act on · 1 high · 1 low                                        1/2",
            ]
        );
        assert_eq!(
            drawn(&live, 50, 20, Instant::now())[2..6],
            [
                "shop  9fceb02  failed, next try at 09:40:10Z",
                "the model server answered with HTTP status 500:",
                "\\u{001B}[2J",
                "2 findings to act on · 1 high · 1 low          1/2",
            ]
        );
    }

    #[test]
    fn an_invalid_config_is_explained_whole_in_now() {
        let fixture = shop();
        let mut live = live(&fixture);
        let detail = "/c/archer/config.toml is not a valid Archer config file:\n1 | modle = 3\n  \
                      | ^^^^^\nunknown field `modle`, expected one of `model`, `review`, `delivery`"
            .to_owned();
        live.on_activity(&Activity::ConfigInvalid { detail }, at(0), Instant::now());

        assert_eq!(
            drawn(&live, 80, 16, Instant::now())[2..9],
            [
                "Reviews are paused: /c/archer/config.toml is not a valid Archer config file:",
                "1 | modle = 3",
                "  | ^^^^^",
                "unknown field `modle`, expected one of `model`, `review`, `delivery`. 2 reviews",
                "wait.",
                "Fix the file; Archer reads it again by itself, at least once a minute.",
                "2 findings to act on · 1 high · 1 low                                        1/2",
            ]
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
        let live = live.reread(Read { agent_actions: vec![delivered], ..read(&fixture) }, T0);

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
                "2 findings to act on · 1 high · 1 low                                    ↓6  1/2",
                "high  #1  Refund can exceed the captured amount",
                "payments/refund.py:88"
            ]
        );
        assert_eq!(
            rows[11],
            "a accept  f fixed  r reject  n/p next  esc back  s snooze  ? help  q quit"
        );
        assert_eq!(limits.findings.scroll_limit, 6, "`show` prints 11 lines, and 5 rows show them");
    }

    #[test]
    fn q_asks_on_the_status_line_and_stopping_says_what_it_waits_for() {
        let fixture = shop();
        let start = Instant::now();
        let asking = press(reviewing(&fixture, start), &[Key::Char('q')]);

        let rows = drawn(&asking, 40, 12, start);
        assert_eq!(
            rows[10..],
            ["Stop Archer and its reviews? y/N", "y stop  any other key keeps it running"]
        );

        let stopping = press(asking, &[Key::Char('y')]);
        let rows = drawn(&stopping, 120, 12, start);
        assert!(rows[0].starts_with("Stopping · "), "{}", rows[0]);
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

        assert_eq!(rows[1], "↑↓ j k     move, or scroll the finding shown");
        assert_eq!(rows[14], "ctrl-c     stop at once, even during a review");
        assert_eq!(rows[17], "any key goes back");
    }

    #[test]
    fn a_narrow_screen_keeps_the_engine_s_state_and_the_keys_to_help_and_quit() {
        let fixture = shop();

        let rows = drawn(&live(&fixture), 50, 12, Instant::now());

        assert_eq!(
            rows[0],
            format!("Watching for commits · 2 queued · archer {}", archer_core::VERSION)
        );
        assert_eq!(rows[11], "a accept  f fixed  r reject  ? help  q quit");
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
        assert_eq!(rows[0], "Reviewing · 2 queued");
    }
}
