//! What the live screen shows and how a key or the engine's activity changes it. Nothing
//! here reads the database, git, the clock or the terminal: the caller passes in what they
//! said, so that every key and every activity can be tested without them. The list of
//! findings and the finding shown in full are `archer ui`'s [`Screen`], whose keys work
//! here as they do there.

use std::collections::VecDeque;
use std::fmt::Write as _;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use archer_core::engine::{Activity, Outcome, ReviewStage};
use archer_core::escape;
use archer_core::finding::{AgentAction, AgentActionKind, Finding, Verdict};
use archer_core::model::ModelError;
use archer_core::queue::{JobId, NextTry, Problem, Target};
use archer_core::time::Timestamp;

use crate::command::ui::screen::{self, Change, Fitted, Key, Mode, Screen};

/// How many of the engine's lines the screen keeps; older ones are dropped.
pub(super) const MAX_ENGINE_LINES: usize = 500;

/// A verdict's reason is shown in at most this many characters.
const MAX_REASON_CHARS: usize = 200;

/// Why reviews are paused is shown in at most this many lines, each at most so long: a TOML
/// error points at the mistake over several.
const MAX_CAUSE_LINES: usize = 8;
const MAX_CAUSE_LINE_CHARS: usize = 300;

/// How many characters of a session's id name it.
const SHORT_SESSION_CHARS: usize = 8;

/// Which part of the screen the keys move in.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) enum Focus {
    Findings,
    Activity,
}

/// A request a key makes of the caller.
#[derive(Debug, PartialEq)]
pub(super) enum Effect {
    /// Record a verdict or snooze, as `archer ui` does.
    Change(Change),
    /// Stop the engine, and leave once it has stopped.
    Stop,
    /// Leave at once, as Ctrl-C did before the screen.
    StopNow,
}

/// Whether the model server answers, as the engine last said.
#[derive(Debug, Clone, PartialEq)]
pub(super) enum ModelState {
    /// The engine has not said yet.
    Connecting,
    Ready,
    Unavailable(ModelError),
}

/// Why no review runs, and what ends that, escaped.
#[derive(Debug, PartialEq)]
pub(super) struct Paused {
    /// The lines of the cause, the last ending with how many reviews wait.
    pub(super) why: Vec<String>,
    pub(super) remedy: Remedy,
}

/// What makes reviews go on.
#[derive(Debug, PartialEq)]
pub(super) enum Remedy {
    /// A shell command you run.
    Command(String),
    /// Anything else, in a whole sentence.
    Advice(&'static str),
}

/// What the engine is doing, as the header says it.
#[derive(Debug, PartialEq)]
pub(super) enum EngineState {
    Watching,
    Reviewing,
    /// Reviews wait until the model server answers.
    ModelUnavailable,
    /// Reviews wait until the global config is fixed.
    ConfigInvalid,
    /// Asked to stop; it stops once the review running has finished.
    Stopping,
}

/// The review in progress.
#[derive(Debug, Clone, PartialEq)]
pub(super) struct Running {
    pub(super) job: JobId,
    pub(super) target: Target,
    pub(super) worktree: PathBuf,
    /// The subject line of the commit reviewed, or of a range's last, when it could be read.
    pub(super) subject: Option<String>,
    pub(super) started: Instant,
    /// The stage it reached, once it said.
    pub(super) stage: Option<StageNow>,
}

/// The stage a review reached, as the engine said it.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) struct StageNow {
    pub(super) stage: ReviewStage,
    pub(super) model_calls: u32,
    /// What was left of the job's time budget when the engine said so, and when that was.
    pub(super) time_left: Option<(Duration, Instant)>,
}

/// One line of the activity log, as plain mode prints it, without its time.
#[derive(Debug, Clone)]
pub(super) struct LogLine {
    pub(super) at: Timestamp,
    pub(super) text: String,
}

/// What reading the database gave.
pub(super) struct Read {
    /// The findings to act on in every repository.
    pub(super) findings: Vec<Finding>,
    /// Jobs waiting to run.
    pub(super) queued: u32,
    /// The latest failure of a job not reviewed since.
    pub(super) problem: Option<Problem>,
    /// What agents did with findings since the screen started, oldest first.
    pub(super) agent_actions: Vec<AgentAction>,
}

/// How far the parts of the screen that scroll can scroll at the terminal's current size.
#[derive(Clone, Copy, Default)]
pub(super) struct ScrollLimits {
    pub(super) findings: Fitted,
    /// The activity log, in rows up from its newest line.
    pub(super) activity: usize,
}

/// Everything the live screen shows.
#[derive(Clone)]
pub(super) struct Live {
    findings: Screen,
    focus: Focus,
    /// Whether the status line asks to stop Archer, until the next key answers.
    asks_to_stop: bool,
    stopping: bool,
    model: ModelState,
    /// Why the global config cannot be used, while the engine says so.
    config_problem: Option<String>,
    queued: u32,
    problem: Option<Problem>,
    started: Timestamp,
    review: Option<Running>,
    last_finished: Option<Timestamp>,
    engine_lines: VecDeque<LogLine>,
    agent_lines: Vec<LogLine>,
    /// Rows the activity log is scrolled up from its newest line.
    activity_scroll: usize,
    activity_limit: usize,
}

impl Live {
    /// The screen of what was first read at `read_at`, before the engine has said anything.
    pub(super) fn new(read: Read, read_at: Timestamp) -> Live {
        Live {
            findings: Screen::new(Vec::new(), read_at),
            focus: Focus::Findings,
            asks_to_stop: false,
            stopping: false,
            model: ModelState::Connecting,
            config_problem: None,
            queued: 0,
            problem: None,
            started: read_at,
            review: None,
            last_finished: None,
            engine_lines: VecDeque::new(),
            agent_lines: Vec::new(),
            activity_scroll: 0,
            activity_limit: 0,
        }
        .reread(read, read_at)
    }

    pub(super) fn findings(&self) -> &Screen {
        &self.findings
    }

    pub(super) fn focus(&self) -> Focus {
        self.focus
    }

    pub(super) fn asks_to_stop(&self) -> bool {
        self.asks_to_stop
    }

    pub(super) fn model(&self) -> &ModelState {
        &self.model
    }

    pub(super) fn queued(&self) -> u32 {
        self.queued
    }

    pub(super) fn review(&self) -> Option<&Running> {
        self.review.as_ref()
    }

    /// When the last review that succeeded finished.
    pub(super) fn last_finished(&self) -> Option<Timestamp> {
        self.last_finished
    }

    /// The failed review to tell about while none runs: one that is tried again, or one that
    /// failed for good since the screen started and no review finished after it.
    pub(super) fn problem(&self) -> Option<&Problem> {
        self.problem.as_ref().filter(|problem| match problem.next {
            NextTry::At(_) | NextTry::Now => true,
            NextTry::Never => problem.at >= self.last_finished.unwrap_or(self.started),
        })
    }

    pub(super) fn activity_scroll(&self) -> usize {
        self.activity_scroll
    }

    pub(super) fn engine_state(&self) -> EngineState {
        if self.stopping {
            EngineState::Stopping
        } else if matches!(self.model, ModelState::Unavailable(_)) {
            EngineState::ModelUnavailable
        } else if self.config_problem.is_some() {
            EngineState::ConfigInvalid
        } else if self.review.is_some() {
            EngineState::Reviewing
        } else {
            EngineState::Watching
        }
    }

    /// Why no review runs, while the model or the global config stops them all.
    pub(super) fn paused(&self) -> Option<Paused> {
        let (cause, remedy) = match (&self.model, &self.config_problem) {
            (ModelState::Unavailable(error), _) => {
                let remedy = match error.remedy() {
                    Some(command) => Remedy::Command(escape::for_display(&command).into_owned()),
                    None => Remedy::Advice("Archer tries again by itself, at least once a minute."),
                };
                (model_problem(error), remedy)
            }
            (_, Some(detail)) => (
                detail.clone(),
                Remedy::Advice(
                    "Fix the file; Archer reads it again by itself, at least once a minute.",
                ),
            ),
            _ => return None,
        };
        let waiting = match self.queued {
            0 => "No review waits yet.".to_owned(),
            1 => "1 review waits.".to_owned(),
            queued => format!("{queued} reviews wait."),
        };
        let mut why: Vec<String> = format!("Reviews are paused: {}", cause.trim_end())
            .lines()
            .take(MAX_CAUSE_LINES)
            .map(|line| escape::for_display_truncated(line, MAX_CAUSE_LINE_CHARS).into_owned())
            .collect();
        if let Some(last) = why.last_mut() {
            let _ = write!(last, ". {waiting}");
        }
        Some(Paused { why, remedy })
    }

    /// The activity log, oldest first: the engine's lines and what agents did, by time, the
    /// engine's first when both happened in the same millisecond.
    pub(super) fn activity(&self) -> Vec<&LogLine> {
        let mut lines: Vec<&LogLine> = self.engine_lines.iter().chain(&self.agent_lines).collect();
        lines.sort_by_key(|line| line.at);
        lines
    }

    /// The screen after the engine reported `activity` at `at`, received at `now`.
    pub(super) fn on_activity(&mut self, activity: &Activity, at: Timestamp, now: Instant) {
        match activity {
            Activity::ModelReady { .. } => self.model = ModelState::Ready,
            Activity::ModelUnavailable { error } => {
                self.model = ModelState::Unavailable(error.clone());
            }
            Activity::ConfigInvalid { detail } => self.config_problem = Some(detail.clone()),
            Activity::JobStarted { job, target, worktree } => {
                self.config_problem = None;
                self.review = Some(Running {
                    job: *job,
                    target: target.clone(),
                    worktree: worktree.clone(),
                    subject: None,
                    started: now,
                    stage: None,
                });
            }
            Activity::StageStarted { job, stage, model_calls, time_left } => {
                if let Some(review) = self.review.as_mut().filter(|review| review.job == *job) {
                    review.stage = Some(StageNow {
                        stage: *stage,
                        model_calls: *model_calls,
                        time_left: time_left.map(|left| (left, now)),
                    });
                }
            }
            Activity::JobFinished { job, outcome, .. } => {
                if self.review.as_ref().is_some_and(|review| review.job == *job) {
                    self.review = None;
                    if *outcome == Outcome::Done {
                        self.last_finished = Some(at);
                    }
                }
            }
            _ => {}
        }
        if !activity.is_progress() {
            if self.engine_lines.len() == MAX_ENGINE_LINES {
                self.engine_lines.pop_front();
            }
            self.engine_lines.push_back(LogLine { at, text: activity.to_string() });
        }
    }

    /// The screen with the subject line of job `job`'s commit, if it is the one running.
    pub(super) fn with_subject(mut self, job: JobId, subject: String) -> Live {
        if let Some(review) = self.review.as_mut().filter(|review| review.job == job) {
            review.subject = Some(subject);
        }
        self
    }

    /// The screen after a key, and what the caller must do for it.
    pub(super) fn on_key(mut self, key: Key) -> (Live, Option<Effect>) {
        if key == Key::Interrupt {
            return (self, Some(Effect::StopNow));
        }
        if std::mem::take(&mut self.asks_to_stop) {
            if matches!(key, Key::Char('y' | 'Y')) {
                self.stopping = true;
                return (self, Some(Effect::Stop));
            }
            return (self, None);
        }
        let opens_or_closes_help = self.findings.shows_help() || key == Key::Char('?');
        if *self.findings.mode() == Mode::List && !opens_or_closes_help {
            if key == Key::Tab {
                self.focus = match self.focus {
                    Focus::Findings => Focus::Activity,
                    Focus::Activity => Focus::Findings,
                };
                return (self, None);
            }
            if self.focus == Focus::Activity {
                return self.on_activity_key(key);
            }
        }
        let (findings, effect) = self.findings.on_key(key);
        self.findings = findings;
        match effect {
            None => (self, None),
            Some(screen::Effect::Change(change)) => (self, Some(Effect::Change(change))),
            Some(screen::Effect::Quit) if key == Key::Esc => (self, None),
            Some(screen::Effect::Quit) => (self.ask_to_stop(), None),
        }
    }

    fn on_activity_key(mut self, key: Key) -> (Live, Option<Effect>) {
        match key {
            Key::Up | Key::Char('k') => {
                self.activity_scroll = (self.activity_scroll + 1).min(self.activity_limit);
            }
            Key::Down | Key::Char('j') => {
                self.activity_scroll = self.activity_scroll.saturating_sub(1);
            }
            Key::Char('q') => return (self.ask_to_stop(), None),
            _ => {}
        }
        (self, None)
    }

    fn ask_to_stop(mut self) -> Live {
        self.asks_to_stop = !self.stopping;
        self
    }

    /// The screen after a change was carried out, with `outcome` on the status line.
    pub(super) fn changed(mut self, outcome: String) -> Live {
        self.findings = self.findings.changed(outcome);
        self
    }

    /// The screen with what the database held at `read_at`.
    pub(super) fn reread(mut self, read: Read, read_at: Timestamp) -> Live {
        self.findings = self.findings.reread(read.findings, read_at);
        self.queued = read.queued;
        self.problem = read.problem;
        self.agent_lines = read.agent_actions.iter().map(agent_line).collect();
        self
    }

    /// The screen after the database could not be read: what was read last stays, and
    /// `failure` shows on the status line.
    pub(super) fn reread_failed(mut self, failure: String) -> Live {
        self.findings = self.findings.reread_failed(failure);
        self
    }

    /// The screen at a terminal size where its parts scroll at most `limits`.
    pub(super) fn with_scroll_limits(mut self, limits: ScrollLimits) -> Live {
        self.findings = self.findings.with_fitted(limits.findings);
        self.activity_limit = limits.activity;
        self.activity_scroll = self.activity_scroll.min(limits.activity);
        self
    }
}

/// What is wrong with the model, without what to do about it, which [`Remedy`] says.
fn model_problem(error: &ModelError) -> String {
    match error {
        ModelError::Unreachable { url } => format!("Ollama does not answer at {url}"),
        ModelError::ModelNotFound { model } => format!("{model} is not installed"),
        other => other.to_string(),
    }
}

/// What an agent did, as one line of the activity log.
fn agent_line(action: &AgentAction) -> LogLine {
    let AgentAction { finding, agent, at, kind, .. } = action;
    let text = match kind {
        AgentActionKind::Delivered { session: Some(session) } => {
            let short: String = session.chars().take(SHORT_SESSION_CHARS).collect();
            format!("sent     #{finding} to {agent}, session {}", escape::for_display(&short))
        }
        AgentActionKind::Delivered { session: None } => format!("sent     #{finding} to {agent}"),
        AgentActionKind::Judged { verdict, reason } => {
            let judged = match verdict {
                Verdict::Accepted => format!("accepted #{finding}"),
                Verdict::Rejected => format!("rejected #{finding}"),
                Verdict::Fixed => format!("marked #{finding} fixed"),
            };
            let reason = escape::for_display_truncated(reason, MAX_REASON_CHARS);
            format!("verdict  {agent} {judged}: {reason}")
        }
    };
    LogLine { at: *at, text }
}

#[cfg(test)]
mod tests {
    use archer_core::agent::Agent;
    use archer_core::finding::Severity;

    use super::*;
    use crate::command::snooze::SnoozeLength;
    use crate::command::ui::fixture::Fixture;

    const COMMIT: &str = "9fceb02d0ae598e95dc970b74767f19372d61af8";
    const T0: Timestamp = Timestamp::from_millis(1_765_532_405_000);

    fn read(findings: Vec<Finding>) -> Read {
        Read { findings, queued: 0, problem: None, agent_actions: Vec::new() }
    }

    fn two() -> Fixture {
        Fixture::with(&[
            (Severity::High, "payments/refund.py", "Refund can exceed"),
            (Severity::Low, "README.md", "Wrong binary"),
        ])
    }

    fn live(fixture: &Fixture) -> Live {
        Live::new(read(fixture.findings()), T0)
    }

    fn press(live: Live, keys: &[Key]) -> (Live, Option<Effect>) {
        keys.iter().fold((live, None), |(live, _), &key| live.on_key(key))
    }

    fn target() -> Target {
        Target::Commit(COMMIT.parse().unwrap())
    }

    const OTHER_COMMIT: &str = "1b2e1d63ff1b2e1d63ff1b2e1d63ff1b2e1d63ff";

    fn started(job: JobId) -> Activity {
        Activity::JobStarted { job, target: target(), worktree: "/src/shop".into() }
    }

    fn finished(job: JobId) -> Activity {
        ended(job, Outcome::Done)
    }

    fn ended(job: JobId, outcome: Outcome) -> Activity {
        Activity::JobFinished { job, target: target(), outcome, summary: None }
    }

    fn problem(at: Timestamp, next: NextTry) -> Problem {
        Problem {
            target: target(),
            worktree: "/src/shop".into(),
            at,
            error: Some("timeout".to_owned()),
            next,
        }
    }

    #[test]
    fn the_findings_keys_of_archer_ui_record_your_verdicts() {
        let fixture = two();
        let second = fixture.findings()[1].id;

        let (_, effect) = press(live(&fixture), &[Key::Down, Key::Char('S')]);
        assert_eq!(
            effect,
            Some(Effect::Change(Change::Snooze { id: second, length: SnoozeLength::WEEK }))
        );
        let typed: Vec<Key> = "ok".chars().map(Key::Char).collect();
        let (asking, _) = press(live(&fixture), &[Key::Char('r')]);
        let (_, effect) = press(asking, &[typed.as_slice(), &[Key::Enter]].concat());
        let first = fixture.findings()[0].id;
        assert_eq!(
            effect,
            Some(Effect::Change(Change::Verdict {
                id: first,
                verdict: Verdict::Rejected,
                reason: Some("ok".to_owned()),
            }))
        );
    }

    #[test]
    fn q_asks_before_stopping_and_only_y_stops() {
        let fixture = two();

        let (asking, effect) = press(live(&fixture), &[Key::Char('q')]);
        assert_eq!((asking.asks_to_stop(), effect), (true, None));
        let (kept, effect) = press(asking.clone(), &[Key::Char('n')]);
        assert_eq!(
            (kept.asks_to_stop(), kept.engine_state(), effect),
            (false, EngineState::Watching, None)
        );
        let (kept, effect) = press(asking.clone(), &[Key::Enter]);
        assert_eq!((kept.asks_to_stop(), effect), (false, None));

        let (stopping, effect) = press(asking, &[Key::Char('y')]);
        assert_eq!((stopping.engine_state(), effect), (EngineState::Stopping, Some(Effect::Stop)));
        let (stopping, effect) = press(stopping, &[Key::Char('q')]);
        assert_eq!((stopping.asks_to_stop(), effect), (false, None), "it is stopping already");
    }

    #[test]
    fn ctrl_c_stops_at_once_whatever_the_screen_shows() {
        let fixture = two();

        for keys in [
            vec![Key::Interrupt],
            vec![Key::Char('q'), Key::Interrupt],
            vec![Key::Char('?'), Key::Interrupt],
            vec![Key::Char('r'), Key::Interrupt],
            vec![Key::Tab, Key::Interrupt],
        ] {
            assert_eq!(press(live(&fixture), &keys).1, Some(Effect::StopNow), "{keys:?}");
        }
    }

    #[test]
    fn esc_on_the_list_does_not_ask_to_stop_and_goes_back_from_a_finding_in_full() {
        let fixture = two();

        let (list, effect) = press(live(&fixture), &[Key::Esc]);
        assert_eq!((list.asks_to_stop(), effect), (false, None));
        let (back, _) = press(live(&fixture), &[Key::Enter, Key::Esc]);
        assert_eq!(back.findings().mode(), &Mode::List);
        let (asking, _) = press(live(&fixture), &[Key::Enter, Key::Char('q')]);
        assert!(asking.asks_to_stop());
    }

    #[test]
    fn question_mark_shows_the_keys_from_the_activity_too_and_the_next_key_only_goes_back() {
        let fixture = two();

        for before in [&[][..], &[Key::Tab]] {
            let (live, _) = press(live(&fixture), before);
            let (help, _) = press(live.clone(), &[Key::Char('?')]);
            assert!(help.findings().shows_help());
            for key in [Key::Char('a'), Key::Char('q'), Key::Tab] {
                let (back, effect) = press(help.clone(), &[key]);
                assert_eq!(
                    (back.findings().shows_help(), back.asks_to_stop(), back.focus(), effect),
                    (false, false, live.focus(), None),
                    "{key:?}"
                );
            }
        }
    }

    #[test]
    fn tab_moves_the_keys_to_the_activity_which_scrolls_and_back() {
        let fixture = two();
        let (on_activity, _) = press(live(&fixture), &[Key::Tab]);
        assert_eq!(on_activity.focus(), Focus::Activity);
        let limits = ScrollLimits { findings: Fitted::default(), activity: 2 };
        let on_activity = on_activity.with_scroll_limits(limits);

        let (scrolled, effect) = press(on_activity, &[Key::Up, Key::Char('k'), Key::Up]);
        assert_eq!((scrolled.activity_scroll(), effect), (2, None));
        let (scrolled, _) = press(scrolled, &[Key::Char('j')]);
        assert_eq!(scrolled.activity_scroll(), 1);
        let (scrolled, effect) = press(scrolled, &[Key::Char('a'), Key::Enter]);
        assert_eq!((scrolled.findings().mode(), effect), (&Mode::List, None));
        assert_eq!(
            scrolled.clone().with_scroll_limits(ScrollLimits::default()).activity_scroll(),
            0
        );

        let (asking, _) = press(scrolled.clone(), &[Key::Char('q')]);
        assert!(asking.asks_to_stop());
        let (back, _) = press(scrolled, &[Key::Tab]);
        assert_eq!(back.focus(), Focus::Findings);
    }

    #[test]
    fn tab_is_ignored_on_a_finding_in_full_and_in_a_reason() {
        let fixture = two();

        let (detail, _) = press(live(&fixture), &[Key::Enter, Key::Tab]);
        assert_eq!(detail.focus(), Focus::Findings);
        let (typing, _) = press(live(&fixture), &[Key::Char('r'), Key::Tab]);
        assert_eq!(typing.focus(), Focus::Findings);
    }

    #[test]
    fn a_review_is_shown_from_its_start_through_its_stages_to_its_end() {
        let fixture = two();
        let (job, other) = (fixture.job(COMMIT), fixture.job(OTHER_COMMIT));
        let mut live = live(&fixture);
        let start = Instant::now();
        live.on_activity(&Activity::ModelReady { model: "m@sha256:1".to_owned() }, T0, start);
        live.on_activity(&started(job), T0, start);
        let live = live.with_subject(job, "Fix refund rounding".to_owned());
        let mut live = live.with_subject(other, "another job".to_owned());
        assert_eq!(live.engine_state(), EngineState::Reviewing);

        let left = Duration::from_secs(200);
        let later = start + Duration::from_secs(3);
        let stage = Activity::StageStarted {
            job,
            stage: ReviewStage::Investigation,
            model_calls: 2,
            time_left: Some(left),
        };
        live.on_activity(&stage, T0, later);
        let review = live.review().unwrap();
        assert_eq!(review.subject.as_deref(), Some("Fix refund rounding"));
        assert_eq!(review.started, start);
        assert_eq!(
            review.stage,
            Some(StageNow {
                stage: ReviewStage::Investigation,
                model_calls: 2,
                time_left: Some((left, later)),
            })
        );

        let done = Timestamp::from_millis(T0.as_millis() + 9000);
        live.on_activity(&finished(other), done, later);
        assert!(live.review().is_some(), "another job's end");
        live.on_activity(&finished(job), done, later);
        assert_eq!((live.review(), live.last_finished()), (None, Some(done)));
        assert_eq!(live.engine_state(), EngineState::Watching);
    }

    #[test]
    fn the_activity_log_holds_the_engine_s_lines_but_not_its_progress() {
        let fixture = two();
        let job = fixture.job(COMMIT);
        let mut live = live(&fixture);
        let now = Instant::now();
        live.on_activity(&started(job), T0, now);
        let stage = Activity::StageStarted {
            job,
            stage: ReviewStage::Triage,
            model_calls: 0,
            time_left: None,
        };
        live.on_activity(&stage, T0, now);

        let texts: Vec<&str> = live.activity().iter().map(|line| line.text.as_str()).collect();
        assert_eq!(texts, [started(job).to_string()]);
    }

    #[test]
    fn the_activity_log_keeps_only_the_latest_lines() {
        let fixture = two();
        let mut live = live(&fixture);
        for count in 0..=MAX_ENGINE_LINES {
            let reopened = Activity::SnoozesReopened { count };
            live.on_activity(&reopened, T0, Instant::now());
        }

        let activity = live.activity();
        assert_eq!(activity.len(), MAX_ENGINE_LINES);
        assert_eq!(activity[0].text, "snooze   1 snoozed finding reopened");
    }

    #[test]
    fn what_agents_did_joins_the_engine_s_lines_in_time_order() {
        let fixture = two();
        let id = fixture.findings()[0].id;
        let job = fixture.job(COMMIT);
        let mut live = live(&fixture);
        let at = |seconds: i64| Timestamp::from_millis(T0.as_millis() + seconds * 1000);
        live.on_activity(&started(job), at(0), Instant::now());
        live.on_activity(&finished(job), at(3), Instant::now());
        let action = |seconds, kind| AgentAction {
            finding: id,
            agent: Agent::Claude,
            at: at(seconds),
            kind,
        };
        let agent_actions = vec![
            action(1, AgentActionKind::Delivered { session: Some("4f2a9c1e-77ab".to_owned()) }),
            action(
                2,
                AgentActionKind::Judged {
                    verdict: Verdict::Rejected,
                    reason: "intentional,\u{1b}[2J the caller enforces limits".to_owned(),
                },
            ),
        ];
        let live = live.reread(Read { queued: 3, agent_actions, ..read(Vec::new()) }, T0);

        let texts: Vec<&str> = live.activity().iter().map(|line| line.text.as_str()).collect();
        assert_eq!(
            texts,
            [
                started(job).to_string().as_str(),
                &format!("sent     #{id} to claude, session 4f2a9c1e"),
                &format!(
                    "verdict  claude rejected #{id}: intentional,\\u{{001B}}[2J the caller enforces limits"
                ),
                &finished(job).to_string(),
            ]
        );
        assert_eq!(live.queued(), 3);
    }

    #[test]
    fn the_engine_state_follows_the_model_and_the_config() {
        let fixture = two();
        let mut live = live(&fixture);
        assert_eq!(
            (live.model(), live.engine_state()),
            (&ModelState::Connecting, EngineState::Watching)
        );

        let now = Instant::now();
        let down = ModelError::Unreachable { url: "http://127.0.0.1:11434".to_owned() };
        live.on_activity(&Activity::ModelUnavailable { error: down }, T0, now);
        assert_eq!(live.engine_state(), EngineState::ModelUnavailable);
        live.on_activity(&Activity::ModelReady { model: "m".to_owned() }, T0, now);
        live.on_activity(&Activity::ConfigInvalid { detail: "bad".to_owned() }, T0, now);
        assert_eq!(live.engine_state(), EngineState::ConfigInvalid);
        live.on_activity(&started(fixture.job(COMMIT)), T0, now);
        assert_eq!(live.engine_state(), EngineState::Reviewing);
    }

    #[test]
    fn a_failed_review_is_never_called_finished_and_is_told_of_until_it_is_reviewed() {
        let fixture = two();
        let job = fixture.job(COMMIT);
        let at = |seconds: i64| Timestamp::from_millis(T0.as_millis() + seconds * 1000);
        let now = Instant::now();
        let mut live = live(&fixture);
        live.on_activity(&started(job), at(1), now);
        let retry = Outcome::Retry { retry_at: at(7), error: "timeout".to_owned() };
        live.on_activity(&ended(job, retry), at(2), now);
        assert_eq!((live.review(), live.last_finished()), (None, None));

        let waiting = problem(at(2), NextTry::At(at(7)));
        let with = |live: Live, problem| {
            live.reread(Read { problem: Some(problem), ..read(Vec::new()) }, at(3))
        };
        let live = with(live, waiting.clone());
        assert_eq!(live.problem(), Some(&waiting));

        let gave_up = problem(at(9), NextTry::Never);
        let mut live = with(live, gave_up.clone());
        assert_eq!(live.problem(), Some(&gave_up));
        live.on_activity(&started(job), at(10), now);
        live.on_activity(&finished(job), at(11), now);
        assert_eq!((live.problem(), live.last_finished()), (None, Some(at(11))));
    }

    #[test]
    fn a_review_that_failed_for_good_before_the_screen_started_is_left_to_archer_status() {
        let before = Timestamp::from_millis(T0.as_millis() - 1);
        let shown = |next| {
            Live::new(Read { problem: Some(problem(before, next)), ..read(Vec::new()) }, T0)
                .problem()
                .is_some()
        };

        assert!(!shown(NextTry::Never));
        assert!(shown(NextTry::At(T0)), "it is still to be reviewed");
    }

    #[test]
    fn while_reviews_are_paused_it_says_why_how_many_wait_and_what_ends_it() {
        let paused = |queued, activity: Activity| {
            let mut live = Live::new(Read { queued, ..read(Vec::new()) }, T0);
            live.on_activity(&activity, T0, Instant::now());
            live.paused().unwrap()
        };
        let unavailable = |error| Activity::ModelUnavailable { error };

        assert_eq!(
            paused(2, unavailable(ModelError::ModelNotFound { model: "qwen2.5:14b".to_owned() })),
            Paused {
                why: vec![
                    "Reviews are paused: qwen2.5:14b is not installed. 2 reviews wait.".to_owned()
                ],
                remedy: Remedy::Command("ollama pull qwen2.5:14b".to_owned()),
            }
        );
        let url = "http://127.0.0.1:11434".to_owned();
        assert_eq!(
            paused(1, unavailable(ModelError::Unreachable { url })),
            Paused {
                why: vec![
                    "Reviews are paused: Ollama does not answer at http://127.0.0.1:11434. \
                     1 review waits."
                        .to_owned()
                ],
                remedy: Remedy::Command("ollama serve".to_owned()),
            }
        );
        assert_eq!(
            paused(0, unavailable(ModelError::Http { status: 500, body: "\u{1b}[2J".to_owned() })),
            Paused {
                why: vec![
                    "Reviews are paused: the model server answered with HTTP status 500: \
                     \\u{001B}[2J. No review waits yet."
                        .to_owned()
                ],
                remedy: Remedy::Advice("Archer tries again by itself, at least once a minute."),
            }
        );
        assert_eq!(
            paused(
                1,
                Activity::ConfigInvalid { detail: "/c/config.toml: bad\n  | key\n".to_owned() }
            ),
            Paused {
                why: vec![
                    "Reviews are paused: /c/config.toml: bad".to_owned(),
                    "  | key. 1 review waits.".to_owned(),
                ],
                remedy: Remedy::Advice(
                    "Fix the file; Archer reads it again by itself, at least once a minute."
                ),
            }
        );
    }

    #[test]
    fn reviews_are_no_longer_paused_once_the_model_answers_or_a_review_starts() {
        let fixture = two();
        let mut live = live(&fixture);
        assert_eq!(live.paused(), None);

        let now = Instant::now();
        let missing = ModelError::ModelNotFound { model: "m".to_owned() };
        live.on_activity(&Activity::ModelUnavailable { error: missing }, T0, now);
        live.on_activity(&Activity::ModelReady { model: "m@sha256:1".to_owned() }, T0, now);
        assert_eq!(live.paused(), None);

        live.on_activity(&Activity::ConfigInvalid { detail: "bad".to_owned() }, T0, now);
        assert!(live.paused().is_some());
        live.on_activity(&started(fixture.job(COMMIT)), T0, now);
        assert_eq!(live.paused(), None);
    }
}
