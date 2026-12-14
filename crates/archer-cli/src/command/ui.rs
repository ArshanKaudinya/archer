//! `archer ui`: a keyboard-driven screen of the findings to act on in this repository.
//!
//! The screen holds no logic of its own. It lists what `archer findings` lists, shows what
//! `archer show` prints, and records your verdicts and snoozes through the helpers of
//! `archer resolve` and `archer snooze`, so every rule and refusal is theirs.

mod screen;
mod terminal;
mod view;

#[cfg(test)]
mod fixture;

use std::ffi::c_int;
use std::io::{self, IsTerminal};
use std::process::ExitCode;
use std::time::{Duration, Instant};

use archer_core::actionable::{self, Scope};
use archer_core::finding::{Actor, Finding};
use archer_core::queue::{self, RepoId};
use archer_core::store::{DataVersion, Store};
use archer_core::time::Timestamp;
use crossterm::event::{self, Event};
use ratatui::Terminal;
use ratatui::backend::CrosstermBackend;

use self::screen::{Change, Effect, Key, Screen};
use self::view::View;
use super::resolve::{self, Refusal};
use super::{current_repo, display_worktree, findings, open_existing_store, snooze};
use crate::output::{self, Failure, Message, Output};

/// How often the findings are checked for a change made elsewhere, such as a review that
/// finished or an agent's verdict.
const REREAD_EVERY: Duration = Duration::from_secs(2);

/// How long a stop signal may wait to be noticed.
const SIGNAL_CHECK_EVERY: Duration = Duration::from_millis(100);

/// How a rejection without a reason is told to give one.
const HOW_TO_GIVE_A_REASON: &str = "press r and type one";

/// Runs the screen, or prints what `archer findings` prints where there is no terminal, and
/// says what the process exits with: success when it quits, or as a shell reports a process
/// that a signal killed when one stopped it.
pub(crate) fn run(out: &mut Output) -> Result<ExitCode, Failure> {
    let repo = current_repo()?.ok_or_else(|| {
        Message(
            "this directory is not in a git repository; cd into one to see its findings".to_owned(),
        )
    })?;
    if out.is_json() || !io::stdin().is_terminal() || !io::stdout().is_terminal() {
        findings::run(findings::Args::actionable_here(), out)?;
        return Ok(ExitCode::SUCCESS);
    }
    let Some(store) = open_existing_store()? else {
        out.line("No reviews yet.")?;
        return Ok(ExitCode::SUCCESS);
    };
    let Some(repo_id) = queue::find_repo(&store, repo.common_dir())? else {
        out.line("No reviews yet.")?;
        return Ok(ExitCode::SUCCESS);
    };
    let mut live = Live::new(store, repo_id);
    let now = Timestamp::now();
    let screen = Screen::new(live.read(now)?, now);
    let view = View::new(display_worktree(repo.worktree()));

    let signals = terminal::StopSignals::register()?;
    let guard = terminal::Guard::enter()?;
    let ending = interact(screen, view, &mut live, &signals);
    drop(guard);
    Ok(match ending? {
        Ending::Quit => ExitCode::SUCCESS,
        Ending::Stopped(signal) => ExitCode::from(exit_status_after(signal)),
    })
}

/// How the screen ended.
enum Ending {
    /// A key quit it.
    Quit,
    /// This signal stopped it.
    Stopped(c_int),
}

/// What a shell reports for a process that `signal` killed: 128 plus its number.
fn exit_status_after(signal: c_int) -> u8 {
    u8::try_from(128 + signal).unwrap_or(u8::MAX)
}

/// What woke the screen.
enum Wake {
    Key(Key),
    /// The terminal was resized, or sent something that is not a key the screen answers.
    Redraw,
    /// It is time to check whether the findings changed.
    Reread,
    Stop(c_int),
}

/// Draws `screen` and answers keys until one quits or a signal stops it.
fn interact(
    mut screen: Screen,
    mut view: View,
    live: &mut Live,
    signals: &terminal::StopSignals,
) -> Result<Ending, Failure> {
    let mut terminal = Terminal::new(CrosstermBackend::new(io::stdout()))?;
    let mut next_reread = Instant::now() + REREAD_EVERY;
    loop {
        let mut scroll_limit = 0;
        terminal.draw(|frame| scroll_limit = view.draw(frame, &screen))?;
        screen = screen.with_scroll_limit(scroll_limit);

        screen = match wait(signals, next_reread)? {
            Wake::Stop(signal) => return Ok(Ending::Stopped(signal)),
            Wake::Redraw => screen,
            Wake::Reread => {
                next_reread = Instant::now() + REREAD_EVERY;
                if live.changed(Timestamp::now()) { reread(screen, live) } else { screen }
            }
            Wake::Key(key) => match screen.on_key(key) {
                (_, Some(Effect::Quit)) => return Ok(Ending::Quit),
                (next, None) => next,
                (next, Some(Effect::Change(change))) => {
                    let outcome = apply(&mut live.store, change, Timestamp::now());
                    reread(next.changed(outcome), live)
                }
            },
        };
    }
}

/// Waits for a key or a resize until `deadline`, checking for a stop signal at least every
/// [`SIGNAL_CHECK_EVERY`], since a signal does not end crossterm's wait.
fn wait(signals: &terminal::StopSignals, deadline: Instant) -> io::Result<Wake> {
    loop {
        if let Some(signal) = signals.received() {
            return Ok(Wake::Stop(signal));
        }
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Ok(Wake::Reread);
        }
        if event::poll(left.min(SIGNAL_CHECK_EVERY))? {
            return Ok(match event::read()? {
                Event::Key(pressed) => terminal::key(pressed).map_or(Wake::Redraw, Wake::Key),
                _ => Wake::Redraw,
            });
        }
    }
}

/// `screen` with the findings read again, or saying why they could not be.
fn reread(screen: Screen, live: &mut Live) -> Screen {
    let now = Timestamp::now();
    match live.read(now) {
        Ok(found) => screen.reread(found, now),
        Err(failure) => screen.reread_failed(output::one_line(failure.as_ref())),
    }
}

/// Records `change` as your verdict or snooze, by the rules of `archer resolve` and
/// `archer snooze`, and says in their words what happened or why it was refused.
fn apply(store: &mut Store, change: Change, now: Timestamp) -> String {
    match change {
        Change::Verdict { id, verdict, reason } => {
            match resolve::record(store, id, verdict, reason.as_deref(), Actor::User) {
                Ok(resolution) => resolve::summary(id, verdict, resolution),
                Err(Refusal::NoReason) => resolve::reason_needed(id, HOW_TO_GIVE_A_REASON),
                Err(Refusal::Failed(failure)) => output::one_line(failure.as_ref()),
            }
        }
        Change::Snooze { id, length } => match snooze::record(store, id, length, now) {
            Ok((resolution, _)) => snooze::summary(id, length, resolution),
            Err(failure) => output::one_line(failure.as_ref()),
        },
    }
}

/// The connection the screen reads and writes the repository's findings through, and what
/// it last saw, to notice a change made elsewhere without reading the findings again.
struct Live {
    store: Store,
    repo: RepoId,
    seen: Option<DataVersion>,
    /// When the first snooze still running at the last read ends, which changes the findings
    /// to act on without a write.
    next_snooze_end: Option<Timestamp>,
}

impl Live {
    fn new(store: Store, repo: RepoId) -> Live {
        Live { store, repo, seen: None, next_snooze_end: None }
    }

    /// The findings to act on at `now`, as `archer findings` lists them by default.
    fn read(&mut self, now: Timestamp) -> Result<Vec<Finding>, Failure> {
        let scope = Scope::Repository(self.repo);
        self.seen = Some(self.store.data_version()?);
        self.next_snooze_end = actionable::next_snooze_end(&self.store, scope, now)?;
        Ok(actionable::findings(&self.store, scope, now)?)
    }

    /// Whether the findings may have changed since they were last read: another connection
    /// wrote to the database, a snooze ended, or the database could not be checked, which
    /// reading again reports.
    fn changed(&self, now: Timestamp) -> bool {
        self.next_snooze_end.is_some_and(|end| end <= now)
            || self.store.data_version().ok() != self.seen
    }
}

#[cfg(test)]
mod tests {
    use archer_core::finding::{self, Severity, State, Verdict};

    use super::*;
    use crate::command::snooze::SnoozeLength;
    use fixture::Fixture;

    fn one() -> Fixture {
        Fixture::with(&[(Severity::High, "payments/refund.py", "Refund can exceed")])
    }

    fn state_of(fixture: &Fixture) -> State {
        finding::get(&fixture.store(), fixture.ids[0]).unwrap().unwrap().state
    }

    #[test]
    fn a_stop_signal_exits_as_a_shell_reports_a_process_it_killed() {
        assert_eq!(exit_status_after(signal_hook::consts::SIGHUP), 129);
        assert_eq!(exit_status_after(signal_hook::consts::SIGINT), 130);
        assert_eq!(exit_status_after(signal_hook::consts::SIGQUIT), 131);
        assert_eq!(exit_status_after(signal_hook::consts::SIGTERM), 143);
    }

    #[test]
    fn a_verdict_is_recorded_as_yours_and_reported_in_archer_resolve_s_words() {
        let fixture = one();
        let id = fixture.ids[0];
        let reason = Some("Handled by the caller".to_owned());

        let outcome = apply(
            &mut fixture.store(),
            Change::Verdict { id, verdict: Verdict::Rejected, reason },
            Timestamp::now(),
        );

        assert_eq!(outcome, format!("Rejected #{id}."));
        assert_eq!(state_of(&fixture), State::Rejected);
    }

    #[test]
    fn a_rejection_with_a_blank_reason_is_refused_and_records_nothing() {
        let fixture = one();
        let id = fixture.ids[0];

        let outcome = apply(
            &mut fixture.store(),
            Change::Verdict { id, verdict: Verdict::Rejected, reason: Some("  ".to_owned()) },
            Timestamp::now(),
        );

        assert_eq!(outcome, resolve::reason_needed(id, HOW_TO_GIVE_A_REASON));
        assert_eq!(state_of(&fixture), State::Open);
    }

    #[test]
    fn a_change_the_lifecycle_forbids_is_refused_in_its_words() {
        let fixture = one();
        let id = fixture.ids[0];
        let mut store = fixture.store();
        let fixed = Change::Verdict { id, verdict: Verdict::Fixed, reason: None };
        assert_eq!(apply(&mut store, fixed, Timestamp::now()), format!("Marked #{id} as fixed."));

        let outcome =
            apply(&mut store, Change::Snooze { id, length: SnoozeLength::DAY }, Timestamp::now());

        assert_eq!(outcome, format!("#{id} is fixed, which is final."));
    }

    #[test]
    fn a_snooze_is_recorded_and_reported_in_archer_snooze_s_words() {
        let fixture = one();
        let id = fixture.ids[0];

        let outcome = apply(
            &mut fixture.store(),
            Change::Snooze { id, length: SnoozeLength::WEEK },
            Timestamp::now(),
        );

        assert_eq!(outcome, format!("Snoozed #{id} for 1 week."));
        assert_eq!(state_of(&fixture), State::Snoozed);
    }

    #[test]
    fn a_write_elsewhere_or_an_ended_snooze_is_noticed_and_reading_again_settles_it() {
        let fixture = one();
        let mut live = Live::new(fixture.store(), fixture.repo);
        let now = Timestamp::now();
        assert_eq!(live.read(now).unwrap().len(), 1);
        assert!(!live.changed(now));

        snooze::record(&mut fixture.store(), fixture.ids[0], SnoozeLength::DAY, now).unwrap();
        assert!(live.changed(now));
        assert!(live.read(now).unwrap().is_empty());
        assert!(!live.changed(now));

        let after_a_day = now.saturating_add(Duration::from_secs(24 * 60 * 60));
        assert!(live.changed(after_a_day));
        assert_eq!(live.read(after_a_day).unwrap().len(), 1);
    }
}
