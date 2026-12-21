//! `archer ui`: a keyboard-driven screen of the findings to act on in this repository.
//!
//! The screen holds no logic of its own. It lists what `archer findings` lists, shows what
//! `archer show` prints, and records your verdicts and snoozes through the helpers of
//! `archer resolve` and `archer snooze`, so every rule and refusal is theirs.

pub(crate) mod fit;
pub(crate) mod keys;
pub(crate) mod rows;
pub(crate) mod screen;
pub(crate) mod terminal;
pub(crate) mod title;
pub(crate) mod view;

#[cfg(test)]
pub(crate) mod fixture;

use std::ffi::c_int;
use std::io;
use std::process::ExitCode;
use std::sync::mpsc;
use std::time::{Duration, Instant};

use archer_core::actionable::{self, Scope};
use archer_core::escape;
use archer_core::finding::{Actor, Finding};
use archer_core::queue;
use archer_core::store::{DataVersion, Store};
use archer_core::time::Timestamp;
use crossterm::event::Event;
use ratatui::Terminal;
use ratatui::backend::CrosstermBackend;

use self::screen::{Change, Effect, Fitted, Screen};
use self::terminal::Waited;
use self::view::View;
use super::resolve::{self, Refusal};
use super::snippet::{self, Snippet};
use super::{current_repo, display_worktree, findings, open_existing_store, snooze};
use crate::output::{Failure, Message, Output};

/// How often the findings are checked for a change made elsewhere, such as a review that
/// finished or an agent's verdict.
pub(crate) const REREAD_EVERY: Duration = Duration::from_secs(2);

/// How long the keys rest on a finding before its code is read.
const READ_CODE_AFTER: Duration = Duration::from_millis(40);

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
    if terminal::shown(&terminal::Attached::now(), out.is_json(), false) == terminal::Shown::Lines {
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
    let mut database = Database::new(store, Scope::Repository(repo_id));
    let now = Timestamp::now();
    let screen = Screen::new(database.read(now)?, now);
    let view = View::new(display_worktree(repo.worktree()));

    let signals = terminal::StopSignals::register()?;
    let guard = terminal::Guard::enter()?;
    let ending = interact(screen, view, &mut database, &signals)
        .or_else(|failure| signals.received_soon().map(Ending::Stopped).ok_or(failure));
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
pub(crate) fn exit_status_after(signal: c_int) -> u8 {
    u8::try_from(128 + signal).unwrap_or(u8::MAX)
}

/// Draws `screen` and answers keys until one quits or a signal stops it.
fn interact(
    mut screen: Screen,
    mut view: View,
    database: &mut Database,
    signals: &terminal::StopSignals,
) -> Result<Ending, Failure> {
    let mut terminal = terminal::never_dropped(Terminal::new(CrosstermBackend::new(io::stdout()))?);
    let (sender, inputs) = mpsc::channel();
    terminal::read_on_a_thread(sender, |read| read)?;
    let mut next_reread = Instant::now() + REREAD_EVERY;
    let mut snippets = Snippets::default();
    loop {
        let (code, code_due) = snippets.of(screen.in_full(true), Instant::now());
        let mut fitted = Fitted::default();
        terminal.draw(|frame| fitted = view.draw(frame, &screen, code))?;
        screen = screen.with_fitted(fitted);

        screen = match terminal::wait(
            &inputs,
            signals,
            code_due.unwrap_or(next_reread).min(next_reread),
        ) {
            Waited::Stopped(signal) => return Ok(Ending::Stopped(signal)),
            Waited::TimedOut if Instant::now() < next_reread => screen,
            Waited::TimedOut => {
                next_reread = Instant::now() + REREAD_EVERY;
                if database.changed(Timestamp::now()) { reread(screen, database) } else { screen }
            }
            Waited::Closed => return Err(io::Error::from(io::ErrorKind::UnexpectedEof).into()),
            Waited::Input(read) => match read? {
                Event::Key(pressed) => match terminal::key(pressed) {
                    None => screen,
                    Some(key) => match screen.on_key(key) {
                        (_, Some(Effect::Quit)) => return Ok(Ending::Quit),
                        (next, None) => next,
                        (next, Some(Effect::Change(change))) => {
                            let outcome = apply(&mut database.store, change, Timestamp::now());
                            reread(next.changed(outcome), database)
                        }
                    },
                },
                _ => screen,
            },
        };
    }
}

/// `screen` with the findings read again, or saying why they could not be.
fn reread(screen: Screen, database: &mut Database) -> Screen {
    let now = Timestamp::now();
    match database.read(now) {
        Ok(found) => screen.reread(found, now),
        Err(failure) => screen.reread_failed(escape::error_line(failure.as_ref())),
    }
}

/// Records `change` as your verdict or snooze, by the rules of `archer resolve` and
/// `archer snooze`, and says in their words what happened or why it was refused.
pub(crate) fn apply(store: &mut Store, change: Change, now: Timestamp) -> String {
    match change {
        Change::Verdict { id, verdict, reason } => {
            match resolve::record(store, id, verdict, reason.as_deref(), Actor::User) {
                Ok(resolution) => resolve::summary(id, verdict, resolution),
                Err(Refusal::NoReason) => resolve::reason_needed(id, HOW_TO_GIVE_A_REASON),
                Err(Refusal::Failed(failure)) => escape::error_line(failure.as_ref()),
            }
        }
        Change::Snooze { id, length } => match snooze::record(store, id, length, now) {
            Ok((resolution, _)) => snooze::summary(id, length, resolution),
            Err(failure) => escape::error_line(failure.as_ref()),
        },
    }
}

/// The code of the finding the keys work on, read once they have rested on it, so that git,
/// which is slow on a busy machine, never holds up a key.
#[derive(Default)]
pub(crate) struct Snippets {
    /// The finding last read for, and its code when there was one to show.
    read: Option<(Finding, Option<Snippet>)>,
    /// The finding the keys rest on now, and since when.
    wanted: Option<(Finding, Instant)>,
}

impl Snippets {
    /// The code to draw of `finding` at `now`, and when to draw again because it is only read
    /// then.
    pub(crate) fn of(
        &mut self,
        finding: Option<&Finding>,
        now: Instant,
    ) -> (Option<&Snippet>, Option<Instant>) {
        let Some(finding) = finding else {
            return (None, None);
        };
        if !self.read.as_ref().is_some_and(|(last, _)| same_code(last, finding)) {
            let since = match &self.wanted {
                Some((wanted, since)) if same_code(wanted, finding) => *since,
                _ => now,
            };
            if now < since + READ_CODE_AFTER {
                self.wanted = Some((finding.clone(), since));
                return (None, Some(since + READ_CODE_AFTER));
            }
            self.wanted = None;
            self.read = Some((finding.clone(), snippet::read(finding)));
        }
        (self.read.as_ref().and_then(|(_, snippet)| snippet.as_ref()), None)
    }
}

/// Whether two readings of a finding name the same lines of the same commit, which a later
/// review may change.
fn same_code(a: &Finding, b: &Finding) -> bool {
    let place = |finding: &Finding| (finding.id, finding.line_start, finding.line_end);
    place(a) == place(b) && a.commit == b.commit
}

/// The connection a screen reads and writes the findings in its scope through, and what it
/// last saw, to notice a change made elsewhere without reading the findings again.
pub(crate) struct Database {
    pub(crate) store: Store,
    scope: Scope<'static>,
    seen: Option<DataVersion>,
    /// When the first snooze still running at the last read ends, which changes the findings
    /// to act on without a write.
    next_snooze_end: Option<Timestamp>,
}

impl Database {
    pub(crate) fn new(store: Store, scope: Scope<'static>) -> Database {
        Database { store, scope, seen: None, next_snooze_end: None }
    }

    /// The findings to act on at `now`, as `archer findings` lists them by default.
    pub(crate) fn read(&mut self, now: Timestamp) -> Result<Vec<Finding>, Failure> {
        let scope = self.scope;
        self.seen = Some(self.store.data_version()?);
        self.next_snooze_end = actionable::next_snooze_end(&self.store, scope, now)?;
        Ok(actionable::findings(&self.store, scope, now)?)
    }

    /// Whether the findings may have changed since they were last read: another connection
    /// wrote to the database, a snooze ended, or the database could not be checked, which
    /// reading again reports.
    pub(crate) fn changed(&self, now: Timestamp) -> bool {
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
    fn code_is_read_once_the_keys_rest_on_a_finding_and_not_again() {
        let fixture = Fixture::with(&[
            (Severity::High, "payments/refund.py", "Refund can exceed"),
            (Severity::Low, "README.md", "Wrong binary"),
        ]);
        let findings = fixture.findings();
        let mut snippets = Snippets::default();
        let start = Instant::now();
        let soon = start + READ_CODE_AFTER / 2;

        assert_eq!(snippets.of(Some(&findings[0]), start).1, Some(start + READ_CODE_AFTER));
        assert_eq!(snippets.of(Some(&findings[1]), soon).1, Some(soon + READ_CODE_AFTER));
        assert_eq!(snippets.of(Some(&findings[1]), soon + READ_CODE_AFTER).1, None);
        assert_eq!(snippets.of(Some(&findings[1]), soon).1, None);
        assert_eq!(snippets.of(None, soon), (None, None));
    }

    #[test]
    fn a_write_elsewhere_or_an_ended_snooze_is_noticed_and_reading_again_settles_it() {
        let fixture = one();
        let mut database = Database::new(fixture.store(), Scope::Repository(fixture.repo));
        let now = Timestamp::now();
        assert_eq!(database.read(now).unwrap().len(), 1);
        assert!(!database.changed(now));

        snooze::record(&mut fixture.store(), fixture.ids[0], SnoozeLength::DAY, now).unwrap();
        assert!(database.changed(now));
        assert!(database.read(now).unwrap().is_empty());
        assert!(!database.changed(now));

        let after_a_day = now.saturating_add(Duration::from_secs(24 * 60 * 60));
        assert!(database.changed(after_a_day));
        assert_eq!(database.read(after_a_day).unwrap().len(), 1);
    }
}
