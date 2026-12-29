//! The live screen of `archer` in a terminal: what the engine is reviewing, the findings to
//! act on in every repository, and what the engine and the agents did.
//!
//! The engine runs on a thread of its own and sends each activity over a channel that never
//! blocks it; the screen takes them all before each frame and keeps a bounded history, so a
//! slow terminal only draws less often. Like `archer ui`, the screen holds no logic: a key
//! or an activity turns its state into the next in a pure function (`state.rs`), drawing
//! (`view.rs`) decides nothing, and this module carries out what a key asks through the
//! helpers `archer ui` uses. The terminal is restored on every exit path by `archer ui`'s
//! guard, panic hook and signal handling.

mod state;
mod view;

use std::io;
use std::process::ExitCode;
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use archer_core::actionable::Scope;
use archer_core::engine::{self, Activity, Engine, EngineError, Stop};
use archer_core::escape;
use archer_core::finding;
use archer_core::paths::Paths;
use archer_core::queue::{self, JobId, Target};
use archer_core::store::Store;
use archer_core::time::Timestamp;
use crossterm::event::Event;
use ratatui::Terminal;
use ratatui::backend::CrosstermBackend;
use signal_hook::consts::SIGINT;

use self::state::{Effect, Live, Read};
use self::view::View;
use super::snippet;
use super::ui::palette::Palette;
use super::ui::screen::Key;
use super::ui::terminal::{self, Guard, StopSignals, Waited};
use super::ui::{self, Database, REREAD_EVERY, exit_status_after};
use crate::output::{Failure, Message};

/// How often the screen is drawn while nothing changes, so the time a review has run ticks.
const TICK: Duration = Duration::from_secs(1);

/// How many of the latest things agents did the activity log shows.
const MAX_AGENT_ACTIONS: u32 = 200;

/// What the screen waits for: the engine, on its thread, and the terminal, on another.
enum Input {
    /// The engine reported an activity at this time.
    Activity(Activity, Timestamp),
    /// The engine's thread is ending; joining it gives the engine's result.
    EngineEnded,
    /// The terminal sent a key, a resize or something else, or could not be read.
    Terminal(io::Result<Event>),
}

/// Shows the live screen while `engine` runs, until you stop it or a signal does, and says
/// what the process exits with. `model` is the model the config names, escaped.
pub(crate) fn run(engine: Engine, paths: &Paths, model: String) -> Result<ExitCode, Failure> {
    let since = Timestamp::now();
    let mut database = Database::new(Store::open(&paths.database())?, Scope::AllRepositories);
    let live = Live::new(read(&mut database, since, since)?, since);
    let snippets = snippet::Reader::start(Store::open(&paths.database())?)?;
    let signals = StopSignals::register()?;
    let stop = engine.stop_handle();

    let guard = Guard::enter()?;
    let (sender, inputs) = mpsc::channel();
    let engine = spawn_engine(move |report| engine.run(report), sender.clone())?;
    terminal::read_on_a_thread(sender, Input::Terminal)?;
    let session = Session { database, snippets, since, inputs, signals, stop };
    let ending = session.interact(live, View::new(model, Palette::from_env()));
    drop(guard);

    match ending? {
        Ending::EngineEnded => {
            joined(engine)?;
            Ok(ExitCode::SUCCESS)
        }
        Ending::Interrupted(status) => Ok(ExitCode::from(status)),
    }
}

/// Runs the engine on a thread of its own, sending what it does to `sender`, which never
/// blocks it, and then that it ended, also when it panicked.
fn spawn_engine(
    run: impl FnOnce(&mut dyn FnMut(&Activity)) -> Result<(), EngineError> + Send + 'static,
    sender: Sender<Input>,
) -> io::Result<JoinHandle<Result<(), EngineError>>> {
    thread::Builder::new().name("archer-engine".to_owned()).spawn(move || {
        let _ended = SaysEngineEnded(sender.clone());
        // The screen stops reading only once the engine has ended, or with the process.
        run(&mut |activity| {
            let _ = sender.send(Input::Activity(activity.clone(), Timestamp::now()));
        })
    })
}

/// Sends [`Input::EngineEnded`] when dropped, as the engine's thread ends or unwinds.
struct SaysEngineEnded(Sender<Input>);

impl Drop for SaysEngineEnded {
    fn drop(&mut self) {
        let _ = self.0.send(Input::EngineEnded);
    }
}

/// How the screen ended.
enum Ending {
    /// The engine stopped, as asked or after a failure, which its thread returns.
    EngineEnded,
    /// Ctrl-C or a signal ended it at once, and the process exits with this status without
    /// waiting for the engine, as it did when the signal killed it.
    Interrupted(u8),
}

/// The engine's result, once its thread has ended.
fn joined(engine: JoinHandle<Result<(), EngineError>>) -> Result<(), Failure> {
    match engine.join() {
        Ok(result) => Ok(result?),
        Err(panic) => {
            let why = panic
                .downcast_ref::<&str>()
                .copied()
                .or_else(|| panic.downcast_ref::<String>().map(String::as_str))
                .unwrap_or("no message");
            Err(Message(format!(
                "the engine crashed ({why}); restart Archer, and report this as a bug"
            ))
            .into())
        }
    }
}

/// What the screen reads from while it runs.
struct Session {
    database: Database,
    snippets: snippet::Reader,
    /// When the screen started; the activity log shows what agents did since.
    since: Timestamp,
    inputs: Receiver<Input>,
    signals: StopSignals,
    stop: Stop,
}

impl Session {
    /// Draws `live` and answers keys and activity until the engine ends or you stop at once.
    /// Every input that has come is taken before the next frame is drawn, and a stop signal
    /// is checked before each frame. When the terminal fails, a hangup that comes with the
    /// failure ends it as the signal does.
    fn interact(mut self, live: Live, view: View) -> Result<Ending, Failure> {
        self.answer(live, view).or_else(|failure| {
            let signal = self.signals.received_soon().ok_or(failure)?;
            Ok(Ending::Interrupted(exit_status_after(signal)))
        })
    }

    /// Draws and answers as [`Session::interact`] says, failing if the terminal does.
    fn answer(&mut self, mut live: Live, mut view: View) -> Result<Ending, Failure> {
        let mut terminal =
            terminal::never_dropped(Terminal::new(CrosstermBackend::new(io::stdout()))?);
        let mut next_reread = Instant::now() + REREAD_EVERY;
        let mut next_draw = Instant::now();
        loop {
            let mut engine_said = false;
            let mut next =
                match terminal::wait(&self.inputs, &self.signals, next_draw.min(next_reread)) {
                    Waited::Stopped(signal) => {
                        return Ok(Ending::Interrupted(exit_status_after(signal)));
                    }
                    Waited::Closed => return Ok(Ending::EngineEnded),
                    Waited::TimedOut => None,
                    Waited::Input(input) => Some(input),
                };
            while let Some(input) = next {
                next_draw = Instant::now();
                live = match input {
                    Input::EngineEnded => return Ok(Ending::EngineEnded),
                    Input::Activity(activity, at) => {
                        engine_said = true;
                        with_activity(&self.database.store, live, &activity, at)
                    }
                    Input::Terminal(read) => match read? {
                        Event::Key(pressed) => match terminal::key(pressed) {
                            Some(key) => match self.on_key(live, key) {
                                Ok(next) => next,
                                Err(ending) => return Ok(ending),
                            },
                            None => live,
                        },
                        _ => live,
                    },
                };
                next = self.inputs.try_recv().ok();
            }
            let now = Instant::now();
            if engine_said || now >= next_reread {
                next_reread = now + REREAD_EVERY;
                if self.database.changed(Timestamp::now()) {
                    live = self.reread(live);
                    next_draw = now;
                }
            }
            if now >= next_draw {
                let mut limits = state::ScrollLimits::default();
                let (code, code_due) = self.snippets.of(live.findings().in_full(true), now);
                terminal.draw(|frame| limits = view.draw(frame, &live, code, now))?;
                live = live.with_scroll_limits(limits);
                next_draw = code_due.unwrap_or(now + TICK);
            }
        }
    }

    /// `live` after `key`, having done what it asks, or how the screen ends.
    fn on_key(&mut self, live: Live, key: Key) -> Result<Live, Ending> {
        Ok(match live.on_key(key) {
            (next, None) => next,
            (next, Some(Effect::Change(change))) => {
                let outcome = ui::apply(&mut self.database.store, change, Timestamp::now());
                self.reread(next.changed(outcome))
            }
            (next, Some(Effect::Stop)) => {
                self.stop.stop();
                next
            }
            (_, Some(Effect::StopNow)) => {
                return Err(Ending::Interrupted(exit_status_after(SIGINT)));
            }
        })
    }

    /// `live` with what the database holds now, or saying why it could not be read.
    fn reread(&mut self, live: Live) -> Live {
        let now = Timestamp::now();
        match read(&mut self.database, self.since, now) {
            Ok(read) => live.reread(read, now),
            Err(failure) => live.reread_failed(escape::error_line(failure.as_ref())),
        }
    }
}

/// `live` after the engine reported `activity` at `at`, with the subject line of the commit a
/// review that starts reviews.
fn with_activity(store: &Store, mut live: Live, activity: &Activity, at: Timestamp) -> Live {
    live.on_activity(activity, at, Instant::now());
    match activity {
        Activity::JobStarted { job, target, .. } => match subject_of(store, *job, target) {
            Some(subject) => live.with_subject(*job, subject),
            None => live,
        },
        _ => live,
    }
}

/// What the screen shows from the database at `now`: the findings to act on in every
/// repository, the length of the queue, its latest failure, and what agents did since `since`.
fn read(database: &mut Database, since: Timestamp, now: Timestamp) -> Result<Read, Failure> {
    let findings = database.read(now)?;
    let queued = queue::counts(&database.store)?.queued;
    let problem = queue::last_problem(&database.store)?;
    let agent_actions = finding::agent_actions_since(&database.store, since, MAX_AGENT_ACTIONS)?;
    Ok(Read { findings, queued, problem, agent_actions })
}

/// The subject line of the commit that `job` reviews as its `target`, or of a range's last,
/// when it can be read.
fn subject_of(store: &Store, job: JobId, target: &Target) -> Option<String> {
    let commit = match target {
        Target::Commit(commit) | Target::Range { head: commit, .. } => commit,
        Target::Snapshot(_) => return None,
    };
    Some(engine::repository_of_job(store, job)?.commit_info(commit).ok()?.subject)
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::Path;
    use std::process::Command;
    use std::sync::mpsc;
    use std::time::Duration;

    use archer_core::git::Repo;
    use archer_core::queue::{self, Enqueued, NewJob, Priority, Request, Target};
    use archer_core::store::Store;
    use archer_core::time::Timestamp;

    use super::{Input, joined, spawn_engine, subject_of};

    #[test]
    fn an_engine_that_panics_ends_the_screen_and_its_panic_is_the_failure() {
        let (sender, inputs) = mpsc::channel();
        let _terminal_reader = sender.clone();

        let engine = spawn_engine(|_| panic!("a bug in the engine"), sender).unwrap();

        let ended = inputs.recv_timeout(Duration::from_secs(10)).unwrap();
        assert!(matches!(ended, Input::EngineEnded));
        let failure = joined(engine).unwrap_err().to_string();
        assert!(failure.contains("a bug in the engine"), "{failure}");
    }

    fn git(dir: &Path, args: &[&str]) -> String {
        let output = Command::new("git")
            .args(["-c", "user.name=Ana", "-c", "user.email=ana@example.com"])
            .args(args)
            .current_dir(dir)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .output()
            .unwrap();
        assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
        String::from_utf8(output.stdout).unwrap().trim_end().to_owned()
    }

    #[test]
    fn the_subject_of_a_commit_is_read_after_its_worktree_was_removed() {
        let dir = tempfile::tempdir().unwrap();
        let (main, linked) = (dir.path().join("shop"), dir.path().join("linked"));
        fs::create_dir(&main).unwrap();
        git(&main, &["init", "-q"]);
        git(&main, &["commit", "-q", "--allow-empty", "-m", "First"]);
        git(&main, &["worktree", "add", "-q", linked.to_str().unwrap()]);
        git(&linked, &["commit", "-q", "--allow-empty", "-m", "Fix refund rounding"]);
        let target = Target::Commit(git(&linked, &["rev-parse", "HEAD"]).parse().unwrap());
        let mut store = Store::open(&dir.path().join("archer.db")).unwrap();
        let now = Timestamp::now();
        let common_dir = Repo::discover(&main).unwrap().common_dir().to_owned();
        let new = NewJob {
            repo: queue::register_repo(&mut store, &common_dir, now).unwrap(),
            worktree: linked.clone(),
            target: target.clone(),
            priority: Priority::UserCommit,
            agent: None,
            session: None,
            transcript: None,
            requested: Request::Event,
        };
        let Enqueued::New(job) = queue::enqueue(&mut store, &new, now).unwrap() else {
            panic!("a new job");
        };
        git(&main, &["worktree", "remove", linked.to_str().unwrap()]);

        assert_eq!(subject_of(&store, job, &target).as_deref(), Some("Fix refund rounding"));
    }
}
