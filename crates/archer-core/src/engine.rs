//! The engine: takes events, runs jobs and stores what the reviews find.
//!
//! One engine runs per user. The caller's thread drains events from the spool, whenever
//! the socket wakes it and every 5 seconds, and turns them into jobs; one worker thread runs
//! the jobs, and another makes the request checks. Everything any of them does is reported to the caller's thread as
//! [`Activity`].

mod accept;
mod activity;
mod closing;
mod git_note;
mod job;
mod join;
mod notification;
mod repository;
mod request_checks;
mod worker;

use std::collections::HashSet;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, SyncSender, TryRecvError};
use std::thread;
use std::time::{Duration, Instant};

use self::accept::{AcceptError, Accepted, Uncommitted, accept, queue_request_check};
pub use self::activity::{Activity, ReviewStage};
pub(crate) use self::job::{
    DECIDING_WHAT_IS_LEFT_OUT, ExclusionRules, decides_what_is_left_out, skip_reason,
};
pub use self::job::{JobError, Outcome, ReviewSummary};
pub(crate) use self::notification::Notifier;
pub use self::notification::{DesktopNotification, NotifyError, desktop_notifier};
pub use self::repository::repository_of_job;
use self::request_checks::RequestChecks;
use self::worker::{Backoff, RECONNECT, Worker};
use crate::config::{Config, ModelConfig};
use crate::event::{Event, EventKind, EventType};
use crate::finding::{self, FindingError};
use crate::ipc::{DrainError, Drained, EngineLock, IpcError, Listener, spool_drain};
use crate::model::{Backend, ModelError};
use crate::paths::{Paths, PathsError};
use crate::queue::{self, Enqueued, QueueError};
use crate::store::{Store, StoreError};
use crate::time::Timestamp;

/// A just-exited engine's lock can outlive it while one of its git children is still
/// starting, because the child holds a copy of the lock's descriptor until it execs.
const LOCK_RETRY_DELAY: Duration = Duration::from_millis(20);

/// How often the spool is drained and due snoozes are reopened, even with no wake-up.
const TICK: Duration = Duration::from_secs(5);

/// How soon a drain that found a writer holding the spool's lock tries again. A writer holds
/// it for one write.
const SPOOL_LOCKED_RETRY: Duration = Duration::from_millis(50);

/// The longest the loop thread waits before it looks at the worker's activity and at
/// [`Stop`] again.
const POLL: Duration = Duration::from_millis(50);

/// Connects to the model a configuration names, with the folders of the repository to review,
/// where no program may come from, once there is one. Called on the worker thread whenever it
/// has no backend, and before each job, which reviews with the model it then finds.
pub type Connect =
    Box<dyn Fn(&ModelConfig, &[&Path]) -> Result<Box<dyn Backend>, ModelError> + Send>;

/// What the engine reviews with, besides each job's repository and Archer's own files. Each
/// job reads the configuration of its own worktree, as `archer context` does.
pub struct Setup {
    /// Connects to the model that reviews.
    pub connect: Connect,
    /// Where to look for analyzers and `gh`, in the form of `PATH`.
    pub search_path: OsString,
    /// The user's own `~/.claude/CLAUDE.md`, which may not exist.
    pub home_instructions: Option<PathBuf>,
    /// Shows the desktop notification of a review that stored new critical findings.
    pub notifier: Notifier,
}

/// What [`start`] found.
#[expect(clippy::large_enum_variant, reason = "made once per process and unpacked at once")]
pub enum Start {
    /// This process now runs the engine.
    Started(Engine),
    /// Another process runs the engine.
    AlreadyRunning,
}

/// A started engine: it holds the engine lock and its socket takes wake-ups. Events wait in
/// the spool until [`Engine::run`] drains it.
pub struct Engine {
    lock: EngineLock,
    paths: Paths,
    store: Store,
    worker_store: Store,
    checks_store: Store,
    wakeups: Receiver<()>,
    setup: Setup,
    reconnect: Backoff,
    stop: Stop,
}

/// Asks a running engine to stop. It can be cloned and used from any thread.
#[derive(Debug, Clone, Default)]
pub struct Stop {
    requested: Arc<AtomicBool>,
}

impl Stop {
    /// Makes [`Engine::run`] return within about 100 ms, or once the job running then has
    /// finished.
    pub fn stop(&self) {
        self.requested.store(true, Ordering::SeqCst);
    }

    fn is_requested(&self) -> bool {
        self.requested.load(Ordering::SeqCst)
    }
}

/// Why the engine could not start, or stopped without being asked.
#[derive(Debug, thiserror::Error)]
pub enum EngineError {
    /// The data directory could not be created.
    #[error(transparent)]
    DataDir(#[from] PathsError),
    /// The engine lock, the socket or the spool could not be used.
    #[error(transparent)]
    Ipc(#[from] IpcError),
    /// The database could not be opened, or failed in a way that waiting does not fix.
    #[error(transparent)]
    Store(#[from] StoreError),
    /// The job queue failed in a way that waiting does not fix.
    #[error(transparent)]
    Queue(#[from] QueueError),
    /// Reopening snoozed findings failed in a way that waiting does not fix.
    #[error(transparent)]
    Finding(#[from] FindingError),
    /// A job's outcome could not be recorded.
    #[error(transparent)]
    Job(#[from] JobError),
    /// The worker thread could not be started.
    #[error(
        "could not start the engine's worker thread; the system may be out of threads or memory"
    )]
    SpawnWorker(#[source] std::io::Error),
    /// The worker thread panicked.
    #[error("the engine's worker thread crashed; restart Archer, and report this as a bug")]
    WorkerPanicked,
    /// The database can no longer be used, and only the user can fix it.
    #[error("{detail}")]
    DatabaseUnusable {
        /// What failed, on one line.
        detail: String,
    },
    /// The thread that accepts connections on the socket ended.
    #[error("the engine stopped accepting connections on its socket; restart Archer")]
    ListenerStopped,
}

/// Takes the engine lock, opens the database, requeues jobs a crash left running and binds
/// the socket. Binding comes before [`Engine::run`]'s first drain, so an event spooled in
/// between also wakes the engine. It does not connect to the model, so the engine takes
/// events even while the model server is down.
///
/// # Errors
///
/// [`EngineError`] when a directory, the lock, the database or the socket cannot be used.
pub fn start(paths: &Paths, setup: Setup) -> Result<Start, EngineError> {
    let Some(lock) = acquire_lock(paths)? else {
        return Ok(Start::AlreadyRunning);
    };
    paths.create_data_dir()?;
    let mut store = Store::open(&paths.database())?;
    let worker_store = Store::open(&paths.database())?;
    let checks_store = Store::open(&paths.database())?;
    queue::upgrade_old_jobs(&mut store, Timestamp::now())?;
    queue::requeue_interrupted(&mut store, Timestamp::now())?;
    let wakeups = Listener::bind(&lock, paths)?.spawn()?;
    Ok(Start::Started(Engine {
        lock,
        paths: paths.clone(),
        store,
        worker_store,
        checks_store,
        wakeups,
        setup,
        reconnect: RECONNECT,
        stop: Stop::default(),
    }))
}

fn acquire_lock(paths: &Paths) -> Result<Option<EngineLock>, IpcError> {
    if let Some(lock) = EngineLock::try_acquire(paths)? {
        return Ok(Some(lock));
    }
    thread::sleep(LOCK_RETRY_DELAY);
    EngineLock::try_acquire(paths)
}

impl Engine {
    /// A handle that stops [`Engine::run`] from another thread.
    #[must_use]
    pub fn stop_handle(&self) -> Stop {
        self.stop.clone()
    }

    /// Runs until `Stop::stop` is called or a fatal error occurs. Activity is reported on the
    /// calling thread.
    ///
    /// # Errors
    ///
    /// [`EngineError`] when the database fails in a way that waiting does not fix, the state
    /// directory was deleted, the spool cannot be read, or the worker thread or the socket's
    /// thread ends.
    pub fn run(self, mut report: impl FnMut(&Activity)) -> Result<(), EngineError> {
        let Engine {
            mut lock,
            paths,
            mut store,
            worker_store,
            checks_store,
            wakeups,
            setup,
            reconnect,
            stop,
        } = self;
        report(&Activity::Listening { socket: paths.socket() });
        let (wake, woken) = mpsc::sync_channel(1);
        let (sender, activities) = mpsc::channel();
        let (wake_checks, checks_woken) = mpsc::sync_channel(1);
        // A channel of its own, because the end of the worker's is how its end is noticed.
        let (checks_sender, checks_activities) = mpsc::channel();
        let checks = RequestChecks {
            store: checks_store,
            paths: paths.clone(),
            search_path: setup.search_path.clone(),
            stop: stop.clone(),
            wake: checks_woken,
            activity: checks_sender,
        };
        let worker = Worker {
            store: worker_store,
            paths: paths.clone(),
            setup,
            reconnect,
            stop: stop.clone(),
            wake: woken,
            activity: sender,
            warned: HashSet::new(),
            notifications_unavailable_reported: false,
        };
        let handle = thread::Builder::new()
            .name("archer-worker".to_owned())
            .spawn(move || worker.run())
            .map_err(EngineError::SpawnWorker)?;
        let checks_handle = thread::Builder::new()
            .name("archer-request-checks".to_owned())
            .spawn(move || checks.run())
            .map_err(EngineError::SpawnWorker)?;

        let mut ingest = Ingest {
            lock: &mut lock,
            paths: &paths,
            store: &mut store,
            wake: &wake,
            wake_checks: &wake_checks,
            waiting: false,
        };
        let served =
            serve(&mut ingest, &wakeups, &activities, &checks_activities, &stop, &mut report);

        stop.stop();
        drop((wake, wake_checks));
        for activity in activities.iter().chain(&checks_activities) {
            report(&activity);
        }
        let worker_result = handle.join().unwrap_or(Err(EngineError::WorkerPanicked));
        let checks_result = checks_handle.join().map_err(|_| EngineError::WorkerPanicked);
        served.and(worker_result).and(checks_result)
    }
}

/// The loop thread's share of the engine: turning events into jobs.
struct Ingest<'a> {
    lock: &'a mut EngineLock,
    paths: &'a Paths,
    store: &'a mut Store,
    wake: &'a SyncSender<()>,
    /// Wakes the thread that makes the request checks.
    wake_checks: &'a SyncSender<()>,
    /// Whether events are failing for a reason that may pass, already reported.
    waiting: bool,
}

/// Returns when stopped, when the worker thread ends, or at the first fatal error.
fn serve(
    ingest: &mut Ingest<'_>,
    wakeups: &Receiver<()>,
    activities: &Receiver<Activity>,
    checks_activities: &Receiver<Activity>,
    stop: &Stop,
    report: &mut impl FnMut(&Activity),
) -> Result<(), EngineError> {
    let mut next_tick = Instant::now();
    let mut next_drain = Instant::now();
    loop {
        let now = Instant::now();
        if now >= next_tick {
            ingest.reopen_due_snoozes(report)?;
            next_tick = now + TICK;
            next_drain = now;
        }
        if now >= next_drain {
            next_drain = match ingest.drain(report)? {
                NextDrain::AtTick => next_tick,
                NextDrain::Soon => Instant::now() + SPOOL_LOCKED_RETRY,
            };
        }
        match wakeups.recv_timeout(next_drain.saturating_duration_since(Instant::now()).min(POLL)) {
            Ok(()) => next_drain = Instant::now(),
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => return Err(EngineError::ListenerStopped),
        }
        loop {
            match activities.try_recv() {
                Ok(activity) => report(&activity),
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => return Ok(()),
            }
        }
        for activity in checks_activities.try_iter() {
            report(&activity);
        }
        if stop.is_requested() {
            return Ok(());
        }
    }
}

/// When the spool is drained again, unless a wake-up comes first.
enum NextDrain {
    AtTick,
    Soon,
}

impl Ingest<'_> {
    /// Accepts every spooled event and reports what became of each. Fails once the state
    /// directory is no longer the one this engine locked, leaving a new one to the next engine.
    fn drain(&mut self, report: &mut impl FnMut(&Activity)) -> Result<NextDrain, EngineError> {
        let Ingest { lock, paths, store, wake, wake_checks, waiting } = self;
        lock.check_in_place(paths)?;
        let drained = spool_drain(lock, paths, |line| {
            let event = match line {
                Ok(event) => event,
                Err(error) => {
                    report(&Activity::EventRejected { detail: error.to_string() });
                    return Ok(());
                }
            };
            let ends_a_turn = matches!(event.kind(), EventKind::TurnEnd);
            let uncommitted = if ends_a_turn && has_hosted_reviewer(paths) {
                Uncommitted::LeftToTheirCommit
            } else {
                Uncommitted::Reviewed
            };
            let accepted = accept_and_wake(store, wake, &event, uncommitted).and_then(|accepted| {
                if ends_a_turn
                    && request_checks::chosen_provider(paths).is_some()
                    && queue_request_check(store, accepted.repo, &event)?
                {
                    // As with the worker's wake-up.
                    let _ = wake_checks.try_send(());
                }
                Ok(accepted)
            });
            match accepted {
                Ok(accepted) => {
                    *waiting = false;
                    report(&accepted_activity(&event, &accepted));
                    Ok(())
                }
                Err(AcceptError::Rejected { detail }) => {
                    report(&Activity::EventRejected { detail });
                    Ok(())
                }
                Err(AcceptError::Transient { detail }) => Err(DrainStop::Waiting(detail)),
                Err(AcceptError::Fatal { detail }) => Err(DrainStop::Fatal(detail)),
            }
        });
        match drained {
            Ok(Drained::All) => Ok(NextDrain::AtTick),
            Ok(Drained::SpoolLocked) => Ok(NextDrain::Soon),
            // The draining file is kept, and the next drain takes all of its events again.
            Err(DrainError::Handle { source: DrainStop::Waiting(detail), .. }) => {
                self.wait_for(detail, report);
                Ok(NextDrain::AtTick)
            }
            Err(DrainError::Handle { source: DrainStop::Fatal(detail), .. }) => {
                Err(EngineError::DatabaseUnusable { detail })
            }
            Err(DrainError::Spool(error)) => Err(error.into()),
        }
    }

    fn reopen_due_snoozes(
        &mut self,
        report: &mut impl FnMut(&Activity),
    ) -> Result<(), EngineError> {
        match finding::reopen_due_snoozes(self.store, Timestamp::now()) {
            Ok(0) => {}
            Ok(count) => report(&Activity::SnoozesReopened { count }),
            Err(FindingError::Store(error)) if is_busy(&error) => {}
            Err(error) => return Err(error.into()),
        }
        Ok(())
    }

    /// Reports the first of a run of events that could not be accepted for now.
    fn wait_for(&mut self, detail: String, report: &mut impl FnMut(&Activity)) {
        if !self.waiting {
            self.waiting = true;
            report(&Activity::EventsWaiting { detail });
        }
    }
}

/// Why a drain stopped part way, keeping its events for the next one.
#[derive(Debug)]
enum DrainStop {
    Waiting(String),
    Fatal(String),
}

fn accepted_activity(event: &Event, accepted: &Accepted) -> Activity {
    let count = |wanted: fn(&Enqueued) -> bool| {
        accepted.queued.iter().filter(|(_, enqueued)| wanted(enqueued)).count()
    };
    Activity::EventAccepted {
        event: EventType::from(event.kind()),
        worktree: event.worktree().to_owned(),
        queued: count(|enqueued| matches!(enqueued, Enqueued::New(_))),
        requeued: count(|enqueued| matches!(enqueued, Enqueued::Requeued(_))),
        merged: count(|enqueued| matches!(enqueued, Enqueued::Merged(_))),
        already_reviewed: count(|enqueued| matches!(enqueued, Enqueued::AlreadyDone(_))),
        cancelled: accepted.cancelled.len(),
    }
}

fn accept_and_wake(
    store: &mut Store,
    wake: &SyncSender<()>,
    event: &Event,
    uncommitted: Uncommitted,
) -> Result<Accepted, AcceptError> {
    let accepted = accept(store, event, uncommitted, Timestamp::now())?;
    let may_be_due = |enqueued: &Enqueued| {
        matches!(enqueued, Enqueued::New(_) | Enqueued::Requeued(_) | Enqueued::Merged(_))
    };
    if accepted.queued.iter().any(|(_, enqueued)| may_be_due(enqueued)) {
        // A full channel already holds a wake-up, and a gone worker is noticed by the loop.
        let _ = wake.try_send(());
    }
    Ok(accepted)
}

/// Whether each review uses up your plan with a provider. Work in progress would then be paid for
/// at the end of every turn, and again when it is committed.
fn has_hosted_reviewer(paths: &Paths) -> bool {
    Config::load(paths, None).is_ok_and(|loaded| loaded.config.model.provider.is_some())
}

/// Busy means another process held the database for the whole busy timeout, which passes.
fn is_busy(error: &StoreError) -> bool {
    matches!(error, StoreError::Busy { .. })
}

#[cfg(test)]
mod tests {
    use std::ffi::OsString;
    use std::fs;
    use std::os::unix::fs::PermissionsExt;
    use std::path::{Path, PathBuf};
    use std::process::Command;
    use std::sync::Mutex;
    use std::sync::atomic::AtomicUsize;
    use std::sync::mpsc::Receiver;
    use std::thread::JoinHandle;

    use tempfile::TempDir;

    use super::*;
    use crate::VERSION;
    use crate::context::item::Source;
    use crate::event::EventKind;
    use crate::finding::{Filter, State};
    use crate::git::{CommitId, Repo};
    use crate::index;
    use crate::ipc::{self, SEND_DEADLINE, send, spool_append};
    use crate::queue::{JobId, Target};
    use crate::review::Kind;
    use crate::review::fake::{Defect, FakeReviewer, Wants};

    const MODEL: &str = "qwen2.5-coder:14b@sha256:test";
    const MESSAGE: &str = "Leave out the last item\n\nThe last item is a header.";
    const EVIDENCE: &str = "return sum(items) - 1";
    /// Long enough for git and SQLite on a loaded machine; a passing test never waits it.
    const PATIENCE: Duration = Duration::from_secs(30);

    /// Sends `event` with a wake-up deadline that a loaded machine cannot miss, unlike a
    /// hook's few milliseconds.
    fn send_patiently(paths: &Paths, event: Event) -> ipc::Wake {
        ipc::send_all_within(paths, &[event], 2 * PATIENCE, PATIENCE).unwrap()
    }

    fn run_git(dir: &Path, args: &[&str]) -> String {
        let output = Command::new("git")
            .args(args)
            .current_dir(dir)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_AUTHOR_NAME", "Ada Author")
            .env("GIT_AUTHOR_EMAIL", "ada@example.com")
            .env("GIT_COMMITTER_NAME", "Ada Author")
            .env("GIT_COMMITTER_EMAIL", "ada@example.com")
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout).unwrap().trim_end().to_owned()
    }

    /// A repository whose last commit makes `calc.py` off by one, and that commit.
    fn repo_with_bug() -> (TempDir, PathBuf, CommitId) {
        let dir = TempDir::new().unwrap();
        run_git(dir.path(), &["init", "-q", "-b", "main"]);
        fs::write(dir.path().join("calc.py"), "def total(items):\n    return sum(items)\n")
            .unwrap();
        run_git(dir.path(), &["add", "-A"]);
        run_git(dir.path(), &["commit", "-q", "-m", "Add total"]);
        fs::write(dir.path().join("calc.py"), format!("def total(items):\n    {EVIDENCE}\n"))
            .unwrap();
        run_git(dir.path(), &["commit", "-q", "-am", MESSAGE]);
        let head = run_git(dir.path(), &["rev-parse", "HEAD"]).parse().unwrap();
        let worktree = fs::canonicalize(dir.path()).unwrap();
        (dir, worktree, head)
    }

    /// Like [`repo_with_bug`], after a first commit of `config` as the repository's
    /// `.archer/config.toml`, which a review reads as the commit before its change records it.
    fn repo_with_bug_configured(config: &str) -> (TempDir, PathBuf, CommitId) {
        let dir = TempDir::new().unwrap();
        run_git(dir.path(), &["init", "-q", "-b", "main"]);
        fs::create_dir_all(dir.path().join(".archer")).unwrap();
        fs::write(dir.path().join(".archer/config.toml"), config).unwrap();
        run_git(dir.path(), &["add", "-A"]);
        run_git(dir.path(), &["commit", "-q", "-m", "Configure Archer"]);
        fs::write(dir.path().join("calc.py"), "def total(items):\n    return sum(items)\n")
            .unwrap();
        run_git(dir.path(), &["add", "-A"]);
        run_git(dir.path(), &["commit", "-q", "-m", "Add total"]);
        fs::write(dir.path().join("calc.py"), format!("def total(items):\n    {EVIDENCE}\n"))
            .unwrap();
        run_git(dir.path(), &["commit", "-q", "-am", MESSAGE]);
        let head = run_git(dir.path(), &["rev-parse", "HEAD"]).parse().unwrap();
        let worktree = fs::canonicalize(dir.path()).unwrap();
        (dir, worktree, head)
    }

    /// A model as a test's engine connects to it: a new one at each connection.
    type Model = fn() -> FakeReviewer<'static>;

    fn finds(defects: Vec<Defect>) -> FakeReviewer<'static> {
        FakeReviewer::finding(defects).named(MODEL)
    }

    /// The bug in [`repo_with_bug`]'s last commit.
    fn the_bug() -> Defect {
        Defect {
            kind: Kind::Condition,
            path: "calc.py".to_owned(),
            lines: (2, 2),
            evidence: EVIDENCE.to_owned(),
            title: "The total leaves out the last item".to_owned(),
            body: "Subtracting one changes the sum, not the number of items.".to_owned(),
            severity: finding::Severity::High,
            confidence: 0.9,
        }
    }

    fn finds_the_bug() -> FakeReviewer<'static> {
        finds(vec![the_bug()])
    }

    fn finds_a_critical_bug() -> FakeReviewer<'static> {
        finds(vec![Defect { severity: finding::Severity::Critical, ..the_bug() }])
    }

    fn finds_nothing() -> FakeReviewer<'static> {
        finds(Vec::new())
    }

    type Shown = Arc<Mutex<Vec<DesktopNotification>>>;

    /// A notifier that keeps what it is asked to show, and shows nothing.
    fn recording() -> (Notifier, Shown) {
        let shown = Shown::default();
        let kept = Arc::clone(&shown);
        let notifier: Notifier = Box::new(move |notification| {
            kept.lock().unwrap().push(notification.clone());
            Ok(())
        });
        (notifier, shown)
    }

    /// An engine in `paths` that reviews `commit` in `dir`, found by `model`, with `notifier`.
    fn reviewing(
        paths: &Paths,
        dir: &Path,
        commit: &CommitId,
        model: Model,
        notifier: Notifier,
    ) -> Running {
        paths.create_state_dir().unwrap();
        spool_append(&paths.spool(), &commit_event(dir, commit), PATIENCE).unwrap();
        Running::new(started_notifying(paths, connect_to(model), notifier))
    }

    fn unreachable() -> ModelError {
        ModelError::Unreachable { url: "http://127.0.0.1:11434".to_owned() }
    }

    fn attempts_of(paths: &Paths, job: JobId) -> u32 {
        let store = Store::open(&paths.database()).unwrap();
        queue::get(&store, job).unwrap().unwrap().attempts
    }

    fn connect_to(model: Model) -> Connect {
        Box::new(move |_, _| Ok(Box::new(model()) as Box<dyn Backend>))
    }

    /// Archer's files in `home`, with notes never searched by meaning, so that no test
    /// reaches a model server, and findings not refuted, which the fake model does not answer.
    fn paths_in(home: &Path) -> Paths {
        let home = OsString::from(home);
        let paths = Paths::from_vars(move |name| (name == "HOME").then(|| home.clone())).unwrap();
        fs::create_dir_all(paths.config_file().parent().unwrap()).unwrap();
        let config = "[notes]\nembed_model = \"\"\n[review]\nrefute = false\n";
        fs::write(paths.config_file(), config).unwrap();
        paths
    }

    fn commit_event(dir: &Path, commit: &CommitId) -> Event {
        Event::new(dir.to_owned(), EventKind::Commit(commit.clone()), Timestamp::now()).unwrap()
    }

    /// Runs no analyzer, reads no instruction file of the user's own and shows no desktop
    /// notification.
    fn setup(connect: Connect) -> Setup {
        setup_notifying(connect, Box::new(|_| Ok(())))
    }

    fn setup_notifying(connect: Connect, notifier: Notifier) -> Setup {
        Setup { connect, search_path: OsString::new(), home_instructions: None, notifier }
    }

    fn started(paths: &Paths, connect: Connect) -> Engine {
        started_notifying(paths, connect, Box::new(|_| Ok(())))
    }

    fn started_notifying(paths: &Paths, connect: Connect, notifier: Notifier) -> Engine {
        match start(paths, setup_notifying(connect, notifier)).unwrap() {
            Start::Started(engine) => engine,
            Start::AlreadyRunning => panic!("another engine holds the lock"),
        }
    }

    struct Running {
        stop: Stop,
        activities: Receiver<Activity>,
        seen: Vec<Activity>,
        handle: JoinHandle<Result<(), EngineError>>,
    }

    impl Running {
        fn new(engine: Engine) -> Self {
            let stop = engine.stop_handle();
            let (sender, activities) = mpsc::channel();
            let handle = thread::spawn(move || {
                engine.run(|activity| sender.send(activity.clone()).unwrap())
            });
            Running { stop, activities, seen: Vec::new(), handle }
        }

        /// Every activity up to and including the first that matches.
        fn until(&mut self, wanted: impl Fn(&Activity) -> bool) -> Vec<Activity> {
            let deadline = Instant::now() + PATIENCE;
            let mut got = Vec::new();
            loop {
                let left = deadline.saturating_duration_since(Instant::now());
                let activity = self
                    .activities
                    .recv_timeout(left)
                    .unwrap_or_else(|error| panic!("{error:?} waiting; saw {:?}", self.seen));
                self.seen.push(activity.clone());
                got.push(activity.clone());
                if wanted(&activity) {
                    return got;
                }
            }
        }

        fn stop(self) -> Duration {
            let asked = Instant::now();
            self.stop.stop();
            let deadline = asked + PATIENCE;
            while !self.handle.is_finished() {
                assert!(Instant::now() < deadline, "the engine did not stop");
                thread::sleep(Duration::from_millis(5));
            }
            let took = asked.elapsed();
            self.handle.join().unwrap().unwrap();
            took
        }

        /// Stops the engine, and returns every activity it reported, those it reported
        /// while stopping last.
        fn stop_and_drain(self) -> Vec<Activity> {
            let Running { stop, activities, mut seen, handle } = self;
            stop.stop();
            let deadline = Instant::now() + PATIENCE;
            while !handle.is_finished() {
                assert!(Instant::now() < deadline, "the engine did not stop");
                thread::sleep(Duration::from_millis(5));
            }
            handle.join().unwrap().unwrap();
            seen.extend(activities.try_iter());
            seen
        }
    }

    fn is_job_finished(activity: &Activity) -> bool {
        matches!(activity, Activity::JobFinished { .. })
    }

    /// Whether `activity` is the end of job `job`, which found the bug in `commit`.
    fn found_the_bug(activity: &Activity, job: JobId, commit: &CommitId) -> bool {
        let Activity::JobFinished { job: finished, target, outcome, summary: Some(summary) } =
            activity
        else {
            return false;
        };
        (*finished, target, outcome) == (job, &Target::Commit(commit.clone()), &Outcome::Done)
            // 13 screenings, 3 investigations and the verification of the bug.
            && (summary.files, summary.calls, summary.inserted) == (1, 17, 1)
            && summary.context.items > 1
    }

    fn job_of(activity: &Activity) -> JobId {
        match activity {
            Activity::JobStarted { job, .. } | Activity::JobFinished { job, .. } => *job,
            other => panic!("not a job: {other:?}"),
        }
    }

    fn open_findings(paths: &Paths) -> Vec<finding::Finding> {
        let store = Store::open(&paths.database()).unwrap();
        finding::list(&store, &Filter { states: vec![State::Open], ..Filter::default() }).unwrap()
    }

    /// A finished turn of Claude's in `dir`, long enough ago to be checked at once, whose
    /// transcript is written to `home`.
    fn turn_end_event(home: &Path, dir: &Path) -> Event {
        let transcript = home.join("session.jsonl");
        let line = r#"{"type":"user","timestamp":"2026-01-01T00:00:00Z","message":{"role":"user","content":"Add a total"}}"#;
        fs::write(&transcript, line).unwrap();
        let ended_at = Timestamp::from_millis(Timestamp::now().as_millis() - 60_000);
        Event::new(dir.to_owned(), EventKind::TurnEnd, ended_at)
            .unwrap()
            .with_agent(crate::agent::Agent::Claude)
            .with_session("s1".to_owned())
            .unwrap()
            .with_transcript(transcript)
            .unwrap()
    }

    /// A repository whose last commit was made during [`turn_end_event`]'s turn, and its first
    /// before it.
    fn repo_with_a_commit_of_the_turn() -> TempDir {
        let dir = TempDir::new().unwrap();
        run_git(dir.path(), &["init", "-q", "-b", "main"]);
        let two_minutes_ago = Timestamp::now().as_millis() / 1000 - 120;
        for (code, second) in [("x = 1\n", 1_000_000_000), ("x = 2\n", two_minutes_ago)] {
            fs::write(dir.path().join("calc.py"), code).unwrap();
            run_git(dir.path(), &["add", "-A"]);
            let committed = Command::new("git")
                .args(["-c", "user.name=Ada", "-c", "user.email=ada@example.com"])
                .args(["commit", "-q", "-m", "Set x"])
                .current_dir(dir.path())
                .env("GIT_COMMITTER_DATE", format!("@{second} +0000"))
                .status()
                .unwrap();
            assert!(committed.success());
        }
        dir
    }

    #[test]
    fn a_finished_turn_is_checked_against_the_request_only_once_you_turn_it_on() {
        let home = TempDir::new().unwrap();
        let paths = paths_in(home.path());
        let dir = repo_with_a_commit_of_the_turn();
        let event = turn_end_event(home.path(), dir.path());
        let mut engine = Running::new(started(&paths, connect_to(finds_nothing)));
        let accepted = |activity: &Activity| matches!(activity, Activity::EventAccepted { .. });
        send_patiently(&paths, event.clone());
        engine.until(accepted);
        let store = Store::open(&paths.database()).unwrap();
        assert_eq!(crate::request_check::next_queued(&store).unwrap(), None);

        let config = fs::read_to_string(paths.config_file()).unwrap();
        let on = format!("{config}[request_check]\nenabled = true\n");
        fs::write(paths.config_file(), on).unwrap();
        send_patiently(&paths, event);
        let seen = engine.until(|activity| matches!(activity, Activity::RequestNotChecked { .. }));
        engine.stop();

        // The engine's search path is empty, so it has no `claude` to ask.
        let Some(Activity::RequestNotChecked { worktree: checked, detail }) = seen.last() else {
            panic!("{seen:?}");
        };
        assert_eq!(checked, dir.path());
        assert!(detail.starts_with("`claude` was not found"), "{detail}");
    }

    #[test]
    fn a_turns_uncommitted_changes_are_left_to_their_commit_once_a_hosted_model_reviews() {
        let home = TempDir::new().unwrap();
        let paths = paths_in(home.path());
        let dir = repo_with_a_commit_of_the_turn();
        fs::write(dir.path().join("calc.py"), "x = 3\n").unwrap();
        let config = fs::read_to_string(paths.config_file()).unwrap();
        fs::write(paths.config_file(), format!("{config}[model]\nprovider = \"codex\"\n")).unwrap();
        let mut engine = Running::new(started(&paths, connect_to(finds_nothing)));

        send_patiently(&paths, turn_end_event(home.path(), dir.path()));
        engine.until(|activity| matches!(activity, Activity::EventAccepted { .. }));
        engine.stop();

        let store = Store::open(&paths.database()).unwrap();
        let jobs = |conn: &rusqlite::Connection| {
            Ok(conn.query_row("SELECT count(*) FROM jobs", [], |row| row.get::<_, i64>(0))?)
        };
        assert_eq!(store.read(jobs).unwrap(), 0);
    }

    #[test]
    fn an_event_sent_to_a_running_engine_is_accepted_and_its_review_is_stored() {
        let home = TempDir::new().unwrap();
        let paths = paths_in(home.path());
        let (dir, worktree, commit) = repo_with_bug();
        let mut engine = Running::new(started(&paths, connect_to(finds_the_bug)));
        let ready = engine.until(|activity| matches!(activity, Activity::ModelReady { .. }));

        let sent = send_patiently(&paths, commit_event(dir.path(), &commit));

        let (progress, reviewed): (Vec<Activity>, Vec<Activity>) =
            engine.until(is_job_finished).into_iter().partition(Activity::is_progress);
        let job = job_of(&reviewed[1]);
        assert_eq!(sent, ipc::Wake::Woken);
        assert_eq!(reviewed.len(), 3, "{reviewed:?}");
        let mut stages: Vec<(JobId, ReviewStage, u32)> = progress
            .iter()
            .map(|activity| match activity {
                Activity::StageStarted { job, stage, model_calls, time_left } => {
                    assert!(time_left.is_some(), "{activity:?}");
                    (*job, *stage, *model_calls)
                }
                other => panic!("{other:?}"),
            })
            .collect();
        stages.retain(|&(_, stage, calls)| stage != ReviewStage::Screening || calls == 1);
        assert_eq!(
            stages,
            [
                (job, ReviewStage::Triage, 0),
                (job, ReviewStage::Context, 0),
                (job, ReviewStage::Screening, 1),
                (job, ReviewStage::Investigation, 14),
                (job, ReviewStage::Verification, 15),
                (job, ReviewStage::Investigation, 16),
                (job, ReviewStage::Investigation, 17),
            ]
        );
        assert_eq!(
            ready,
            [
                Activity::Listening { socket: paths.socket() },
                Activity::ModelReady { model: MODEL.to_owned() },
            ]
        );
        assert_eq!(
            reviewed[..2],
            [
                Activity::EventAccepted {
                    event: EventType::Commit,
                    worktree: dir.path().to_owned(),
                    queued: 1,
                    requeued: 0,
                    merged: 0,
                    already_reviewed: 0,
                    cancelled: 0,
                },
                Activity::JobStarted { job, target: Target::Commit(commit.clone()), worktree },
            ]
        );
        assert!(found_the_bug(&reviewed[2], job, &commit), "{reviewed:?}");
        engine.stop();
        let [stored] = open_findings(&paths).try_into().unwrap();
        assert_eq!((stored.job, stored.commit), (job, Some(commit)));
    }

    fn accepted_commit(dir: &Path, queued: usize, merged: usize, already: usize) -> Activity {
        Activity::EventAccepted {
            event: EventType::Commit,
            worktree: dir.to_owned(),
            queued,
            requeued: 0,
            merged,
            already_reviewed: already,
            cancelled: 0,
        }
    }

    fn is_event_accepted(activity: &Activity) -> bool {
        matches!(activity, Activity::EventAccepted { .. })
    }

    #[test]
    fn a_commit_reported_twice_before_its_review_is_queued_once_and_then_joined() {
        let home = TempDir::new().unwrap();
        let paths = paths_in(home.path());
        let (dir, _, commit) = repo_with_bug();
        let mut engine = Running::new(started(&paths, Box::new(|_, _| Err(unreachable()))));
        engine.until(|activity| matches!(activity, Activity::ModelUnavailable { .. }));
        let event = commit_event(dir.path(), &commit);

        send(&paths, &event, PATIENCE).unwrap();
        let first = engine.until(is_event_accepted);
        send(&paths, &event, PATIENCE).unwrap();
        let second = engine.until(is_event_accepted);

        assert_eq!(first, [accepted_commit(dir.path(), 1, 0, 0)]);
        assert_eq!(second, [accepted_commit(dir.path(), 0, 1, 0)]);
        engine.stop();
    }

    #[test]
    fn a_commit_reported_again_after_its_review_is_already_reviewed() {
        let home = TempDir::new().unwrap();
        let paths = paths_in(home.path());
        let (dir, _, commit) = repo_with_bug();
        let mut engine = Running::new(started(&paths, connect_to(finds_the_bug)));
        let event = commit_event(dir.path(), &commit);
        send(&paths, &event, PATIENCE).unwrap();
        engine.until(is_job_finished);

        send(&paths, &event, PATIENCE).unwrap();

        assert_eq!(engine.until(is_event_accepted), [accepted_commit(dir.path(), 0, 0, 1)]);
        engine.stop();
    }

    #[test]
    fn an_event_sent_with_no_engine_running_is_accepted_once_at_the_start_and_reviewed() {
        let home = TempDir::new().unwrap();
        let paths = paths_in(home.path());
        let (dir, _, commit) = repo_with_bug();

        let sent = send(&paths, &commit_event(dir.path(), &commit), SEND_DEADLINE).unwrap();
        let mut engine = Running::new(started(&paths, connect_to(finds_the_bug)));

        let seen = engine.until(is_job_finished);
        assert_eq!(sent, ipc::Wake::NoAnswer);
        let accepted: Vec<&Activity> = seen.iter().filter(|a| is_event_accepted(a)).collect();
        assert_eq!(accepted, [&accepted_commit(dir.path(), 1, 0, 0)]);
        let last = seen.last().unwrap();
        assert!(found_the_bug(last, job_of(last), &commit), "{seen:?}");
        let after = marked(&mut engine, &paths, dir.path());
        assert!(!after.iter().any(is_event_accepted), "accepted again: {after:?}");
        engine.stop();
    }

    /// Sends a turn end from `dir` and returns every activity before its acceptance. Events
    /// are accepted in the order they were spooled, so anything an earlier drain left behind
    /// shows up here.
    fn marked(engine: &mut Running, paths: &Paths, dir: &Path) -> Vec<Activity> {
        let marker = Event::new(dir.to_owned(), EventKind::TurnEnd, Timestamp::now()).unwrap();
        send(paths, &marker, PATIENCE).unwrap();
        let mut seen = engine.until(|activity| {
            matches!(activity, Activity::EventAccepted { event: EventType::TurnEnd, .. })
        });
        seen.pop();
        seen
    }

    /// Waits until the drain at the start has accepted an event spooled before it, so that
    /// the next drain without a wake-up is a whole tick away.
    fn past_the_first_drain(paths: &Paths, dir: &Path, commit: &CommitId) -> Running {
        paths.create_state_dir().unwrap();
        spool_append(&paths.spool(), &commit_event(dir, commit), PATIENCE).unwrap();
        let mut engine = Running::new(started(paths, Box::new(|_, _| Err(unreachable()))));
        engine.until(is_event_accepted);
        engine
    }

    #[test]
    fn a_running_engine_accepts_a_sent_event_long_before_its_next_tick() {
        let home = TempDir::new().unwrap();
        let paths = paths_in(home.path());
        let (dir, _, commit) = repo_with_bug();
        let mut engine = past_the_first_drain(&paths, dir.path(), &commit);

        let sent_at = Instant::now();
        let sent = send_patiently(&paths, commit_event(dir.path(), &commit));
        let seen = engine.until(is_event_accepted);
        let took = sent_at.elapsed();

        assert_eq!(sent, ipc::Wake::Woken);
        assert_eq!(seen.last(), Some(&accepted_commit(dir.path(), 0, 1, 0)));
        assert!(took < TICK / 2, "accepted {took:?} after it was sent");
        engine.stop();
    }

    #[test]
    fn a_burst_of_senders_has_each_event_accepted_exactly_once() {
        const SENDERS: usize = 50;
        let home = TempDir::new().unwrap();
        let paths = paths_in(home.path());
        let (dir, _, commit) = repo_with_bug();
        let mut engine = Running::new(started(&paths, Box::new(|_, _| Err(unreachable()))));
        engine.until(|activity| matches!(activity, Activity::Listening { .. }));

        thread::scope(|scope| {
            for _ in 0..SENDERS {
                scope.spawn(|| send(&paths, &commit_event(dir.path(), &commit), PATIENCE).unwrap());
            }
        });
        let mut seen = Vec::new();
        while seen.iter().filter(|a| is_event_accepted(a)).count() < SENDERS {
            seen.extend(engine.until(is_event_accepted));
        }
        seen.extend(marked(&mut engine, &paths, dir.path()));

        let accepted: Vec<&Activity> = seen.iter().filter(|a| is_event_accepted(a)).collect();
        assert_eq!(accepted.len(), SENDERS, "{seen:?}");
        assert_eq!(accepted[0], &accepted_commit(dir.path(), 1, 0, 0));
        assert!(accepted[1..].iter().all(|a| **a == accepted_commit(dir.path(), 0, 1, 0)));
        engine.stop();
    }

    #[test]
    fn the_socket_is_bound_before_the_first_drain() {
        let home = TempDir::new().unwrap();
        let paths = paths_in(home.path());
        let (dir, _, commit) = repo_with_bug();
        paths.create_state_dir().unwrap();
        spool_append(&paths.spool(), &commit_event(dir.path(), &commit), PATIENCE).unwrap();

        let engine = started(&paths, Box::new(|_, _| Err(unreachable())));

        assert!(std::os::unix::net::UnixStream::connect(paths.socket()).is_ok());
        assert!(!fs::read(paths.spool()).unwrap().is_empty(), "drained before run");
        let mut engine = Running::new(engine);
        assert_eq!(
            engine.until(is_event_accepted).last(),
            Some(&accepted_commit(dir.path(), 1, 0, 0))
        );
        engine.stop();
    }

    #[test]
    fn a_drain_that_finds_a_writer_holding_the_spool_tries_again_soon() {
        let home = TempDir::new().unwrap();
        let paths = paths_in(home.path());
        let (dir, _, commit) = repo_with_bug();
        let mut engine = past_the_first_drain(&paths, dir.path(), &commit);
        let writer = fs::File::open(paths.spool()).unwrap();
        writer.lock_shared().unwrap();

        send(&paths, &commit_event(dir.path(), &commit), SEND_DEADLINE).unwrap();
        thread::sleep(Duration::from_millis(200));
        let released = Instant::now();
        writer.unlock().unwrap();
        let seen = engine.until(is_event_accepted);
        let took = released.elapsed();

        assert_eq!(seen.last(), Some(&accepted_commit(dir.path(), 0, 1, 0)));
        assert!(took < TICK / 2, "accepted {took:?} after the writer let go");
        engine.stop();
    }

    /// Why `engine` ended by itself.
    fn ended_by_itself(engine: Running) -> EngineError {
        let deadline = Instant::now() + PATIENCE;
        while !engine.handle.is_finished() {
            if Instant::now() > deadline {
                engine.stop.stop();
                panic!("the engine still runs");
            }
            thread::sleep(Duration::from_millis(5));
        }
        engine.handle.join().unwrap().unwrap_err()
    }

    #[test]
    fn an_engine_whose_state_folder_was_deleted_ends_saying_so_and_does_not_recreate_it() {
        let home = TempDir::new().unwrap();
        let paths = paths_in(home.path());
        let mut engine = Running::new(started(&paths, connect_to(finds_nothing)));
        engine.until(|activity| matches!(activity, Activity::ModelReady { .. }));
        let folder = paths.engine_lock().parent().unwrap().to_owned();

        fs::remove_dir_all(&folder).unwrap();

        let error = ended_by_itself(engine).to_string();
        assert!(error.contains(folder.to_str().unwrap()), "{error}");
        assert!(error.contains("was deleted or replaced"), "{error}");
        assert!(!folder.exists());
    }

    #[test]
    fn an_engine_whose_state_folder_was_replaced_leaves_the_new_one_to_the_next_engine() {
        let home = TempDir::new().unwrap();
        let paths = paths_in(home.path());
        let (dir, _, commit) = repo_with_bug();
        let mut engine = Running::new(started(&paths, connect_to(finds_nothing)));
        engine.until(|activity| matches!(activity, Activity::ModelReady { .. }));

        fs::remove_dir_all(paths.engine_lock().parent().unwrap()).unwrap();
        send(&paths, &commit_event(dir.path(), &commit), PATIENCE).unwrap();
        let _next = EngineLock::try_acquire(&paths).unwrap().unwrap();

        ended_by_itself(engine);
        assert_eq!(ipc::events_waiting(&paths).unwrap(), 1);
        assert!(paths.engine_lock().exists());
    }

    #[test]
    fn a_second_engine_starts_only_after_the_first_stops() {
        let home = TempDir::new().unwrap();
        let paths = paths_in(home.path());
        let connect = || connect_to(finds_nothing);
        let mut first = Running::new(started(&paths, connect()));
        first.until(|activity| matches!(activity, Activity::Listening { .. }));

        let while_running = start(&paths, setup(connect())).unwrap();
        assert!(matches!(while_running, Start::AlreadyRunning));
        first.stop();

        let after = start(&paths, setup(connect())).unwrap();
        assert!(matches!(after, Start::Started(_)));
    }

    #[test]
    fn a_model_outage_is_reported_once_and_spends_no_attempt() {
        let home = TempDir::new().unwrap();
        let paths = paths_in(home.path());
        let (dir, _, commit) = repo_with_bug();
        paths.create_state_dir().unwrap();
        spool_append(&paths.spool(), &commit_event(dir.path(), &commit), PATIENCE).unwrap();
        let attempts = Arc::new(AtomicUsize::new(0));
        let counted = Arc::clone(&attempts);
        let connect: Connect = Box::new(move |_, _| {
            if counted.fetch_add(1, Ordering::SeqCst) < 2 {
                Err(unreachable())
            } else {
                Ok(Box::new(finds_the_bug()))
            }
        });
        let mut engine = started(&paths, connect);
        engine.reconnect =
            Backoff { first: Duration::from_millis(100), max: Duration::from_millis(150) };
        let mut engine = Running::new(engine);

        let seen = engine.until(is_job_finished);

        let model_lines: Vec<&Activity> = seen
            .iter()
            .filter(|activity| {
                matches!(activity, Activity::ModelReady { .. } | Activity::ModelUnavailable { .. })
            })
            .collect();
        let [Activity::ModelUnavailable { error }, Activity::ModelReady { .. }] = &model_lines[..]
        else {
            panic!("{seen:?}");
        };
        assert_eq!(error, &unreachable());
        assert_eq!(attempts.load(Ordering::SeqCst), 4, "two failed, then one before the job");
        let job = job_of(seen.last().unwrap());
        assert!(found_the_bug(seen.last().unwrap(), job, &commit), "{seen:?}");
        engine.stop();
        assert_eq!(attempts_of(&paths, job), 1);
    }

    /// Indexes the head of `dir` as a review 31 days ago would have.
    fn index_long_ago(paths: &Paths, dir: &Path, commit: &CommitId) {
        const DAY_MS: i64 = 24 * 60 * 60 * 1000;
        paths.create_data_dir().unwrap();
        let mut store = Store::open(&paths.database()).unwrap();
        let repo = Repo::discover(dir).unwrap();
        let long_ago = Timestamp::from_millis(Timestamp::now().as_millis() - 31 * DAY_MS);
        index::update(&mut store, &repo, commit.as_str(), long_ago).unwrap();
    }

    fn indexed_blobs(paths: &Paths) -> i64 {
        let store = Store::open(&paths.database()).unwrap();
        store
            .read(|conn| {
                Ok(conn.query_row("SELECT count(*) FROM indexed_blobs", [], |row| row.get(0))?)
            })
            .unwrap()
    }

    #[test]
    fn the_code_index_is_pruned_at_the_start_and_not_again_on_the_next_idle_tick() {
        let home = TempDir::new().unwrap();
        let paths = paths_in(home.path());
        let (dir, _, commit) = repo_with_bug();
        index_long_ago(&paths, dir.path(), &commit);
        let connects = Arc::new(AtomicUsize::new(0));
        let counted = Arc::clone(&connects);
        let connect: Connect = Box::new(move |_, _| {
            counted.fetch_add(1, Ordering::SeqCst);
            Err(unreachable())
        });
        let mut engine = started(&paths, connect);
        engine.reconnect =
            Backoff { first: Duration::from_millis(1), max: Duration::from_millis(1) };
        let mut engine = Running::new(engine);

        let pruned = engine.until(|activity| matches!(activity, Activity::IndexPruned { .. }));
        let pruned_at_the_start = indexed_blobs(&paths);
        index_long_ago(&paths, dir.path(), &commit);
        let ticks_before = connects.load(Ordering::SeqCst);
        let deadline = Instant::now() + PATIENCE;
        while connects.load(Ordering::SeqCst) < ticks_before + 2 {
            assert!(Instant::now() < deadline, "the worker stopped ticking");
            thread::sleep(Duration::from_millis(5));
        }
        engine.stop();

        assert_eq!(
            pruned,
            [Activity::Listening { socket: paths.socket() }, Activity::IndexPruned { files: 1 }]
        );
        assert_eq!(pruned_at_the_start, 0);
        assert_eq!(indexed_blobs(&paths), 1);
    }

    #[test]
    fn a_model_pulled_again_while_the_engine_runs_reviews_the_next_job_under_its_new_digest() {
        const PULLED: &str = "qwen2.5-coder:14b@sha256:pulled";
        let home = TempDir::new().unwrap();
        let paths = paths_in(home.path());
        let (dir, _, commit) = repo_with_bug();
        let connects = Arc::new(AtomicUsize::new(0));
        let counted = Arc::clone(&connects);
        let connect: Connect = Box::new(move |_, _| {
            let model_id = if counted.fetch_add(1, Ordering::SeqCst) == 0 { MODEL } else { PULLED };
            Ok(Box::new(finds_the_bug().named(model_id)) as Box<dyn Backend>)
        });
        let mut engine = Running::new(started(&paths, connect));
        engine.until(|activity| matches!(activity, Activity::ModelReady { .. }));

        send_patiently(&paths, commit_event(dir.path(), &commit));
        let reviewed = engine.until(is_job_finished);
        engine.stop();

        let ready: Vec<&Activity> = reviewed
            .iter()
            .filter(|activity| matches!(activity, Activity::ModelReady { .. }))
            .collect();
        assert_eq!(ready, [&Activity::ModelReady { model: PULLED.to_owned() }]);
        let [finding] = open_findings(&paths).try_into().unwrap();
        assert_eq!(finding.model, PULLED);
    }

    #[test]
    fn a_model_lost_during_a_job_is_reconnected_and_the_job_runs_again() {
        let home = TempDir::new().unwrap();
        let paths = paths_in(home.path());
        let (dir, _, commit) = repo_with_bug();
        paths.create_state_dir().unwrap();
        spool_append(&paths.spool(), &commit_event(dir.path(), &commit), PATIENCE).unwrap();
        let connects = Arc::new(AtomicUsize::new(0));
        let counted = Arc::clone(&connects);
        let connect: Connect = Box::new(move |_, _| match counted.fetch_add(1, Ordering::SeqCst) {
            // The server stops after the backend connected.
            1 => Ok(Box::new(finds_nothing().failing(|_| Some(unreachable())))),
            2 => Err(unreachable()),
            _ => Ok(Box::new(finds_the_bug())),
        });
        let mut engine = started(&paths, connect);
        engine.reconnect =
            Backoff { first: Duration::from_millis(100), max: Duration::from_millis(150) };
        let mut engine = Running::new(engine);

        let seen = engine.until(|activity| {
            matches!(activity, Activity::JobFinished { outcome: Outcome::Done, .. })
        });

        let steps: Vec<&str> = seen
            .iter()
            .filter_map(|activity| match activity {
                Activity::ModelReady { .. } => Some("ready"),
                Activity::ModelUnavailable { .. } => Some("unavailable"),
                Activity::JobStarted { .. } => Some("started"),
                Activity::JobFinished { outcome: Outcome::Retry { .. }, .. } => Some("retry"),
                Activity::JobFinished { outcome: Outcome::Done, .. } => Some("done"),
                _ => None,
            })
            .collect();
        assert_eq!(
            steps,
            ["ready", "started", "retry", "unavailable", "ready", "started", "done"],
            "{seen:?}"
        );
        assert_eq!(connects.load(Ordering::SeqCst), 5, "once at each start, and before each job");
        let job = job_of(seen.last().unwrap());
        engine.stop();
        assert_eq!(attempts_of(&paths, job), 2);
    }

    #[test]
    fn an_outcome_is_recorded_once_a_busy_database_is_released() {
        let home = TempDir::new().unwrap();
        let paths = paths_in(home.path());
        let (dir, _, commit) = repo_with_bug();
        let held: Arc<Mutex<Option<rusqlite::Connection>>> = Arc::default();
        let (database, holder) = (paths.database(), Arc::clone(&held));
        let connect: Connect = Box::new(move |_, _| {
            // The last kind to be investigated, when no kind is suspicious, is the units.
            let (database, holder) = (database.clone(), Arc::clone(&holder));
            Ok(Box::new(finds_nothing().failing(move |asked| {
                if asked.wants == Wants::Investigation(Kind::Units) {
                    let connection = rusqlite::Connection::open(&database).unwrap();
                    connection.execute_batch("BEGIN IMMEDIATE").unwrap();
                    *holder.lock().unwrap() = Some(connection);
                }
                None
            })))
        });
        let mut engine = Running::new(started(&paths, connect));
        assert_eq!(send_patiently(&paths, commit_event(dir.path(), &commit)), ipc::Wake::Woken);
        let locked = Instant::now();
        while held.lock().unwrap().is_none() {
            assert!(locked.elapsed() < PATIENCE, "the model was never asked");
            thread::sleep(Duration::from_millis(10));
        }

        // Past the database's 5 s busy timeout, so the first attempt to record fails.
        thread::sleep(Duration::from_secs(6));
        held.lock().unwrap().take();

        let seen = engine.until(is_job_finished);
        let job = job_of(seen.last().unwrap());
        let Some(Activity::JobFinished { outcome, summary: Some(summary), .. }) = seen.last()
        else {
            panic!("{seen:?}");
        };
        assert_eq!((outcome, summary.files, summary.calls), (&Outcome::Done, 1, 16));
        engine.stop();
        assert_eq!(attempts_of(&paths, job), 1);
    }

    #[test]
    fn a_rejected_event_is_reported_and_the_engine_goes_on() {
        let home = TempDir::new().unwrap();
        let paths = paths_in(home.path());
        let not_a_repo = TempDir::new().unwrap();
        let (dir, _, commit) = repo_with_bug();
        let mut engine = Running::new(started(&paths, connect_to(finds_nothing)));
        let turn_end =
            Event::new(not_a_repo.path().to_owned(), EventKind::TurnEnd, Timestamp::now()).unwrap();

        let sent = send_patiently(&paths, turn_end);

        assert_eq!(sent, ipc::Wake::Woken);
        let seen = engine.until(|activity| matches!(activity, Activity::EventRejected { .. }));
        let Some(Activity::EventRejected { detail }) = seen.last() else {
            panic!("the last activity is not a rejection: {seen:?}")
        };
        assert!(detail.contains("not a directory inside a git worktree"), "{detail}");
        assert_eq!(send_patiently(&paths, commit_event(dir.path(), &commit)), ipc::Wake::Woken);
        engine.until(|activity| matches!(activity, Activity::EventAccepted { .. }));
        engine.stop();
    }

    /// A linked worktree of the repository in `dir`, as an agent makes for its own work, with
    /// a commit there that makes `calc.py` off by one again.
    fn linked_worktree_with_bug(dir: &Path) -> (TempDir, PathBuf, CommitId) {
        let parent = TempDir::new().unwrap();
        let linked = parent.path().join("linked");
        run_git(dir, &["worktree", "add", "-q", linked.to_str().unwrap()]);
        fs::write(linked.join("calc.py"), format!("def total(all):\n    {EVIDENCE}\n")).unwrap();
        run_git(&linked, &["commit", "-q", "-am", MESSAGE]);
        let commit = run_git(&linked, &["rev-parse", "HEAD"]).parse().unwrap();
        (parent, linked, commit)
    }

    fn remove_worktree(dir: &Path, linked: &Path) {
        run_git(dir, &["worktree", "remove", "--force", linked.to_str().unwrap()]);
        assert!(!linked.exists());
    }

    /// Queues what `event` calls for with an engine that has no model, and stops that engine.
    fn queue_unreviewed(paths: &Paths, event: &Event) {
        let mut engine = Running::new(started(paths, Box::new(|_, _| Err(unreachable()))));
        send(paths, event, PATIENCE).unwrap();
        engine.until(is_event_accepted);
        engine.stop();
    }

    #[test]
    fn a_queued_commit_is_reviewed_after_its_linked_worktree_was_removed() {
        let home = TempDir::new().unwrap();
        let paths = paths_in(home.path());
        let (dir, _, _) = repo_with_bug();
        let (_parent, linked, commit) = linked_worktree_with_bug(dir.path());
        queue_unreviewed(&paths, &commit_event(&linked, &commit));
        remove_worktree(dir.path(), &linked);

        let mut engine = Running::new(started(&paths, connect_to(finds_the_bug)));

        let seen = engine.until(is_job_finished);
        let last = seen.last().unwrap();
        assert!(found_the_bug(last, job_of(last), &commit), "{seen:?}");
        engine.stop();
    }

    #[test]
    fn a_queued_review_of_uncommitted_changes_is_cancelled_once_their_worktree_was_removed() {
        let home = TempDir::new().unwrap();
        let paths = paths_in(home.path());
        let (dir, _, _) = repo_with_bug();
        let (_parent, linked, _) = linked_worktree_with_bug(dir.path());
        fs::write(linked.join("calc.py"), "def total(items):\n    return 0\n").unwrap();
        let turn_end = Event::new(linked.clone(), EventKind::TurnEnd, Timestamp::now()).unwrap();
        queue_unreviewed(&paths, &turn_end);
        remove_worktree(dir.path(), &linked);

        let mut engine = Running::new(started(&paths, connect_to(finds_nothing)));

        let seen = engine.until(is_job_finished);
        let Some(Activity::JobFinished { job, outcome, .. }) = seen.last() else {
            panic!("{seen:?}")
        };
        let reason = "the worktree that held these uncommitted changes is gone".to_owned();
        assert_eq!(*outcome, Outcome::Cancelled { error: reason.clone() });
        engine.stop();
        let row = queue::get(&Store::open(&paths.database()).unwrap(), *job).unwrap().unwrap();
        assert_eq!((row.state, row.error), (queue::JobState::Cancelled, Some(reason)));
    }

    #[test]
    fn a_commit_reported_from_a_worktree_removed_since_is_reviewed_in_its_repository() {
        let home = TempDir::new().unwrap();
        let paths = paths_in(home.path());
        let (dir, _, first) = repo_with_bug();
        queue_unreviewed(&paths, &commit_event(dir.path(), &first));
        let (_parent, linked, commit) = linked_worktree_with_bug(dir.path());
        remove_worktree(dir.path(), &linked);
        let mut engine = Running::new(started(&paths, Box::new(|_, _| Err(unreachable()))));

        send(&paths, &commit_event(&linked, &commit), PATIENCE).unwrap();

        let seen = engine.until(|activity| {
            matches!(activity, Activity::EventAccepted { .. } | Activity::EventRejected { .. })
        });
        assert_eq!(seen.last(), Some(&accepted_commit(&linked, 1, 0, 0)));
        engine.stop();
    }

    /// Makes a folder read-only until dropped, so a failing test still leaves a folder its
    /// temporary directory can remove.
    struct ReadOnly(PathBuf);

    impl ReadOnly {
        fn new(folder: PathBuf) -> ReadOnly {
            fs::set_permissions(&folder, fs::Permissions::from_mode(0o555)).unwrap();
            ReadOnly(folder)
        }
    }

    impl Drop for ReadOnly {
        fn drop(&mut self) {
            let _ = fs::set_permissions(&self.0, fs::Permissions::from_mode(0o755));
        }
    }

    #[test]
    fn an_event_git_fails_on_in_one_repository_holds_up_no_later_event() {
        let home = TempDir::new().unwrap();
        let paths = paths_in(home.path());
        let (unwritable, _, _) = repo_with_bug();
        fs::write(unwritable.path().join("calc.py"), "def total(items):\n    return 0\n").unwrap();
        let read_only = ReadOnly::new(unwritable.path().join(".git"));
        let (healthy, _, commit) = repo_with_bug();
        paths.create_state_dir().unwrap();
        let turn_end =
            Event::new(unwritable.path().to_owned(), EventKind::TurnEnd, Timestamp::now()).unwrap();
        spool_append(&paths.spool(), &turn_end, PATIENCE).unwrap();
        spool_append(&paths.spool(), &commit_event(healthy.path(), &commit), PATIENCE).unwrap();

        let mut engine = Running::new(started(&paths, Box::new(|_, _| Err(unreachable()))));
        let seen = engine.until(is_event_accepted);
        drop(read_only);

        assert_eq!(seen.last(), Some(&accepted_commit(healthy.path(), 1, 0, 0)), "{seen:?}");
        let rejected: Vec<&String> = seen
            .iter()
            .filter_map(|activity| match activity {
                Activity::EventRejected { detail } => Some(detail),
                _ => None,
            })
            .collect();
        let [detail] = rejected[..] else { panic!("expected one rejection: {seen:?}") };
        assert!(detail.contains("temporary index"), "{detail}");
        assert!(!seen.iter().any(|a| matches!(a, Activity::EventsWaiting { .. })), "{seen:?}");
        engine.stop();
    }

    #[test]
    fn a_spooled_line_that_is_not_an_event_is_reported_as_rejected() {
        let home = TempDir::new().unwrap();
        let paths = paths_in(home.path());
        paths.create_state_dir().unwrap();
        fs::write(paths.spool(), "not an event\n").unwrap();

        let mut engine = Running::new(started(&paths, Box::new(|_, _| Err(unreachable()))));

        let seen = engine.until(|activity| matches!(activity, Activity::EventRejected { .. }));
        let Some(Activity::EventRejected { detail }) = seen.last() else {
            panic!("the last activity is not a rejection: {seen:?}")
        };
        assert!(detail.contains("not a valid event"), "{detail}");
        engine.stop();
    }

    #[test]
    fn an_older_hooks_version_1_event_is_accepted_and_a_newer_hooks_version_is_rejected() {
        let home = TempDir::new().unwrap();
        let paths = paths_in(home.path());
        let (dir, _, commit) = repo_with_bug();
        paths.create_state_dir().unwrap();
        let older = serde_json::json!({
            "v": 1, "kind": "commit", "repo": dir.path(), "target": {"commit": commit.as_str()},
            "at": 0,
        });
        let newer = serde_json::json!({"v": 3, "kind": "commit", "place": dir.path(), "at": 0});
        fs::write(paths.spool(), format!("{older}\n{newer}\n")).unwrap();

        let mut engine = Running::new(started(&paths, Box::new(|_, _| Err(unreachable()))));

        let seen = engine.until(|activity| matches!(activity, Activity::EventRejected { .. }));
        assert!(seen.contains(&accepted_commit(dir.path(), 1, 0, 0)), "{seen:?}");
        let Some(Activity::EventRejected { detail }) = seen.last() else {
            panic!("the last activity is not a rejection: {seen:?}")
        };
        assert_eq!(
            detail,
            "event protocol version 3 is not supported; this Archer reads versions 1 and 2, so \
             upgrade whichever of Archer and the sender is older"
        );
        engine.stop();
    }

    #[test]
    fn a_job_left_running_by_a_crash_is_requeued_at_the_start_and_runs() {
        let home = TempDir::new().unwrap();
        let paths = paths_in(home.path());
        let (dir, _, commit) = repo_with_bug();
        paths.create_data_dir().unwrap();
        let crashed = {
            let mut store = Store::open(&paths.database()).unwrap();
            accept(
                &mut store,
                &commit_event(dir.path(), &commit),
                Uncommitted::Reviewed,
                Timestamp::now(),
            )
            .unwrap();
            queue::claim_next(&mut store, Timestamp::now()).unwrap().unwrap().id
        };

        let mut engine = Running::new(started(&paths, connect_to(finds_the_bug)));

        let seen = engine.until(is_job_finished);
        assert!(found_the_bug(seen.last().unwrap(), crashed, &commit), "{seen:?}");
        engine.stop();
    }

    #[test]
    fn a_job_queued_under_an_older_pipeline_is_upgraded_and_reviewed() {
        let home = TempDir::new().unwrap();
        let paths = paths_in(home.path());
        let (dir, _, commit) = repo_with_bug();
        paths.create_data_dir().unwrap();
        let old = {
            let mut store = Store::open(&paths.database()).unwrap();
            accept(
                &mut store,
                &commit_event(dir.path(), &commit),
                Uncommitted::Reviewed,
                Timestamp::now(),
            )
            .unwrap();
            store
                .write(|tx| {
                    Ok(tx.query_row(
                        "UPDATE jobs SET pipeline_version = ?1 RETURNING id",
                        [queue::PIPELINE_VERSION - 1],
                        |row| row.get(0).map(JobId),
                    )?)
                })
                .unwrap()
        };

        let mut engine = Running::new(started(&paths, connect_to(finds_the_bug)));

        let seen = engine.until(is_job_finished);
        assert!(found_the_bug(seen.last().unwrap(), old, &commit), "{seen:?}");
        engine.stop();
    }

    #[test]
    fn an_invalid_config_holds_jobs_without_failing_them_until_it_is_fixed() {
        let home = TempDir::new().unwrap();
        let paths = paths_in(home.path());
        let (dir, _, commit) = repo_with_bug();
        let valid = fs::read_to_string(paths.config_file()).unwrap();
        fs::write(paths.config_file(), "[notes\n").unwrap();
        paths.create_state_dir().unwrap();
        spool_append(&paths.spool(), &commit_event(dir.path(), &commit), PATIENCE).unwrap();
        let mut engine = started(&paths, connect_to(finds_the_bug));
        engine.reconnect =
            Backoff { first: Duration::from_millis(50), max: Duration::from_millis(100) };
        let mut engine = Running::new(engine);

        engine.until(|activity| matches!(activity, Activity::ConfigInvalid { .. }));
        thread::sleep(Duration::from_millis(500));
        fs::write(paths.config_file(), valid).unwrap();
        let seen = engine.until(is_job_finished);

        let job = job_of(seen.last().unwrap());
        assert!(found_the_bug(seen.last().unwrap(), job, &commit), "{seen:?}");
        let invalid: Vec<String> = engine
            .seen
            .iter()
            .filter(|activity| matches!(activity, Activity::ConfigInvalid { .. }))
            .map(ToString::to_string)
            .collect();
        let [line] = &invalid[..] else { panic!("{invalid:?}") };
        assert!(line.starts_with("config   config.toml is invalid: "), "{line}");
        assert!(line.ends_with("; reviews wait until it is fixed"), "{line}");
        assert_eq!(engine.seen.iter().filter(|activity| is_job_finished(activity)).count(), 1);
        engine.stop();
        assert_eq!(attempts_of(&paths, job), 1);
    }

    #[test]
    fn a_broken_repository_config_is_ignored_and_holds_no_review() {
        let home = TempDir::new().unwrap();
        let paths = paths_in(home.path());
        let (broken, broken_worktree, broken_commit) = repo_with_bug_configured("[notes\n");
        let (other, _, other_commit) = repo_with_bug();
        paths.create_state_dir().unwrap();
        for (dir, commit) in [(&broken, &broken_commit), (&other, &other_commit)] {
            spool_append(&paths.spool(), &commit_event(dir.path(), commit), PATIENCE).unwrap();
        }
        let mut engine = Running::new(started(&paths, connect_to(finds_the_bug)));

        let first = engine.until(is_job_finished);
        let second = engine.until(is_job_finished);

        for finished in [first.last().unwrap(), second.last().unwrap()] {
            let Activity::JobFinished { target: Target::Commit(commit), .. } = finished else {
                panic!("{finished:?}");
            };
            assert!(found_the_bug(finished, job_of(finished), commit), "{:?}", engine.seen);
        }
        let warnings: Vec<&Activity> = engine
            .seen
            .iter()
            .filter(|activity| matches!(activity, Activity::ConfigWarning { .. }))
            .collect();
        let [Activity::ConfigWarning { detail }] = &warnings[..] else { panic!("{warnings:?}") };
        let expected = format!(
            "`.archer/config.toml` in {} is invalid and is ignored: ",
            broken_worktree.display()
        );
        assert!(detail.starts_with(&expected), "{detail}");
        assert!(
            !engine.seen.iter().any(|activity| matches!(activity, Activity::ConfigInvalid { .. }))
        );
        let broken_summary = engine
            .seen
            .iter()
            .find_map(|activity| match activity {
                Activity::JobFinished {
                    target: Target::Commit(commit),
                    summary: Some(summary),
                    ..
                } if *commit == broken_commit => Some(summary),
                _ => None,
            })
            .unwrap();
        assert!(
            broken_summary
                .context
                .unavailable
                .iter()
                .any(|missing| missing.source == Source::Rules
                    && missing.detail.starts_with(&expected)),
            "{broken_summary:?}"
        );
        engine.stop();
    }

    #[test]
    fn a_review_never_reads_an_uncommitted_repository_config() {
        let home = TempDir::new().unwrap();
        let paths = paths_in(home.path());
        let (dir, _, commit) = repo_with_bug();
        let model = finds_the_bug;
        fs::create_dir_all(dir.path().join(".archer")).unwrap();
        fs::write(dir.path().join(".archer/config.toml"), "[notes\n").unwrap();

        let seen = review_until_finished(&paths, dir.path(), &commit, model);

        let finished = seen.iter().rfind(|activity| is_job_finished(activity)).unwrap();
        assert!(found_the_bug(finished, job_of(finished), &commit), "{seen:?}");
        assert!(!seen.iter().any(|activity| matches!(activity, Activity::ConfigWarning { .. })));
    }

    #[test]
    fn a_config_warning_is_reported_once_per_run() {
        let home = TempDir::new().unwrap();
        let paths = paths_in(home.path());
        let (dir, _, commit) = repo_with_bug_configured("[model]\nname = \"other\"\n");
        let first: CommitId = run_git(dir.path(), &["rev-parse", "HEAD~1"]).parse().unwrap();
        paths.create_state_dir().unwrap();
        for reviewed in [&first, &commit] {
            spool_append(&paths.spool(), &commit_event(dir.path(), reviewed), PATIENCE).unwrap();
        }
        let mut engine = Running::new(started(&paths, connect_to(finds_nothing)));

        engine.until(is_job_finished);
        engine.until(is_job_finished);

        let warnings: Vec<&Activity> = engine
            .seen
            .iter()
            .filter(|activity| matches!(activity, Activity::ConfigWarning { .. }))
            .collect();
        let [Activity::ConfigWarning { detail }] = &warnings[..] else { panic!("{warnings:?}") };
        assert!(detail.contains("model.name"), "{detail}");
        engine.stop();
    }

    fn is_done(activity: &Activity) -> bool {
        matches!(activity, Activity::JobFinished { outcome: Outcome::Done, .. })
    }

    /// Archer's files in `home`, as [`paths_in`] makes them, with desktop notifications on.
    fn paths_notifying(home: &Path) -> Paths {
        let paths = paths_in(home);
        let config = "[notes]\nembed_model = \"\"\n[review]\nrefute = false\n\
                      [delivery]\ndesktop_notifications = true\n";
        fs::write(paths.config_file(), config).unwrap();
        paths
    }

    /// Reviews a commit with a critical bug in `dir` until its job finishes, and returns
    /// every activity and every notification asked for.
    fn review_critical_bug(
        paths: &Paths,
        dir: &Path,
        commit: &CommitId,
    ) -> (Vec<Activity>, Vec<DesktopNotification>) {
        let (notifier, shown) = recording();
        let model = finds_a_critical_bug;
        let mut engine = reviewing(paths, dir, commit, model, notifier);
        engine.until(is_job_finished);
        let seen = engine.stop_and_drain();
        let shown = shown.lock().unwrap().clone();
        (seen, shown)
    }

    #[test]
    fn desktop_notifications_are_off_by_default() {
        let home = TempDir::new().unwrap();
        let paths = paths_in(home.path());
        let (dir, _, commit) = repo_with_bug();

        let (seen, shown) = review_critical_bug(&paths, dir.path(), &commit);

        assert!(seen.iter().any(is_done), "{seen:?}");
        assert_eq!(open_findings(&paths)[0].severity, finding::Severity::Critical);
        assert!(!seen.iter().any(|activity| matches!(activity, Activity::Notified { .. })));
        assert_eq!(shown, []);
    }

    #[test]
    fn a_repository_cannot_turn_desktop_notifications_on() {
        let home = TempDir::new().unwrap();
        let paths = paths_in(home.path());
        let on = "[delivery]\ndesktop_notifications = true\n";
        let (dir, _, commit) = repo_with_bug_configured(on);

        let (seen, shown) = review_critical_bug(&paths, dir.path(), &commit);

        assert!(seen.iter().any(is_done), "{seen:?}");
        assert!(!seen.iter().any(|activity| matches!(activity, Activity::Notified { .. })));
        assert_eq!(shown, []);
    }

    #[test]
    fn a_new_critical_finding_shows_one_desktop_notification_once_its_review_is_stored() {
        let home = TempDir::new().unwrap();
        let paths = paths_notifying(home.path());
        let (dir, worktree, commit) = repo_with_bug();
        let (notifier, shown) = recording();
        let model = finds_a_critical_bug;
        let mut engine = reviewing(&paths, dir.path(), &commit, model, notifier);

        let seen = engine.until(|activity| matches!(activity, Activity::Notified { .. }));

        let [stored] = open_findings(&paths).try_into().unwrap();
        let [.., finished, last] = seen.as_slice() else { panic!("{seen:?}") };
        assert!(is_done(finished), "{seen:?}");
        let job = job_of(finished);
        assert_eq!(
            *last,
            Activity::Notified { job, finding: stored.id, more: 0, worktree: worktree.clone() }
        );
        let name = worktree.file_name().unwrap().to_string_lossy();
        assert_eq!(
            *shown.lock().unwrap(),
            [DesktopNotification {
                title: format!("Archer: critical finding in {name}"),
                body: format!("The total leaves out the last item · archer show {}", stored.id),
                worktree,
            }]
        );
        engine.stop();
    }

    #[test]
    fn a_repository_that_turns_notifications_off_gets_none() {
        let home = TempDir::new().unwrap();
        let paths = paths_notifying(home.path());
        let off = "[delivery]\ndesktop_notifications = false\n";
        let (dir, _, commit) = repo_with_bug_configured(off);
        let (notifier, shown) = recording();
        let model = finds_a_critical_bug;
        let mut engine = reviewing(&paths, dir.path(), &commit, model, notifier);

        let seen = engine.until(is_job_finished);
        engine.stop();

        assert!(is_done(seen.last().unwrap()), "{seen:?}");
        assert_eq!(open_findings(&paths)[0].severity, finding::Severity::Critical);
        assert_eq!(*shown.lock().unwrap(), []);
    }

    #[test]
    fn a_missing_notification_program_fails_no_review_and_is_reported() {
        let home = TempDir::new().unwrap();
        let paths = paths_notifying(home.path());
        let (dir, _, commit) = repo_with_bug();
        let nowhere = TempDir::new().unwrap();
        let notifier = desktop_notifier(nowhere.path().as_os_str().to_owned());
        let model = finds_a_critical_bug;
        let mut engine = reviewing(&paths, dir.path(), &commit, model, notifier);

        let seen =
            engine.until(|activity| matches!(activity, Activity::NotificationsUnavailable { .. }));

        let [.., finished, Activity::NotificationsUnavailable { detail }] = seen.as_slice() else {
            panic!("{seen:?}")
        };
        assert!(is_done(finished), "{seen:?}");
        assert!(detail.contains("is not installed, or not on PATH"), "{detail}");
        engine.stop();
    }

    #[test]
    fn a_hung_notification_program_is_stopped_after_two_seconds_and_fails_no_review() {
        let home = TempDir::new().unwrap();
        let paths = paths_notifying(home.path());
        let (dir, _, commit) = repo_with_bug();
        let bin = TempDir::new().unwrap();
        for program in ["osascript", "notify-send"] {
            let path = bin.path().join(program);
            fs::write(&path, "#!/bin/sh\nexec sleep 30\n").unwrap();
            fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
        }
        let notifier = desktop_notifier(bin.path().as_os_str().to_owned());
        let model = finds_a_critical_bug;
        let mut engine = reviewing(&paths, dir.path(), &commit, model, notifier);

        engine.until(is_job_finished);
        let finished_at = Instant::now();
        let seen = engine.until(|activity| matches!(activity, Activity::NotificationFailed { .. }));
        let waited = finished_at.elapsed();

        let [Activity::NotificationFailed { detail, .. }] = seen.as_slice() else {
            panic!("{seen:?}")
        };
        assert!(detail.contains("did not finish within 2s"), "{detail}");
        assert!(waited < PATIENCE, "{waited:?}");
        assert!(is_done(engine.seen.iter().find(|activity| is_job_finished(activity)).unwrap()));
        engine.stop();
    }

    /// Archer's files in `home`, as [`paths_in`] makes them, with git notes turned on.
    fn paths_writing_notes(home: &Path) -> Paths {
        let paths = paths_in(home);
        let config = "[notes]\nembed_model = \"\"\n[review]\nrefute = false\n\
                      [delivery]\ngit_notes = true\n";
        fs::write(paths.config_file(), config).unwrap();
        paths
    }

    /// Gives the repository in `dir` the identity git signs the commits of its notes with.
    fn identify(dir: &Path) {
        run_git(dir, &["config", "user.name", "Ada Author"]);
        run_git(dir, &["config", "user.email", "ada@example.com"]);
    }

    /// The note of `commit` in `refs/notes/archer`, if it has one.
    fn note_of(dir: &Path, commit: &CommitId) -> Option<String> {
        let output = Command::new("git")
            .args(["notes", "--ref=refs/notes/archer", "show", commit.as_str()])
            .current_dir(dir)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .output()
            .unwrap();
        output.status.success().then(|| String::from_utf8(output.stdout).unwrap())
    }

    fn has_notes(dir: &Path) -> bool {
        Command::new("git")
            .args(["rev-parse", "--verify", "--quiet", "refs/notes/archer"])
            .current_dir(dir)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .output()
            .unwrap()
            .status
            .success()
    }

    /// Reviews `commit` in `dir` with `model` until its job finishes, then stops the engine,
    /// and returns every activity it reported.
    fn review_until_finished(
        paths: &Paths,
        dir: &Path,
        commit: &CommitId,
        model: Model,
    ) -> Vec<Activity> {
        let mut engine = reviewing(paths, dir, commit, model, Box::new(|_| Ok(())));
        engine.until(is_job_finished);
        engine.stop_and_drain()
    }

    #[test]
    fn git_notes_are_off_by_default() {
        let home = TempDir::new().unwrap();
        let paths = paths_in(home.path());
        let (dir, _, commit) = repo_with_bug();
        identify(dir.path());
        let model = finds_the_bug;

        let seen = review_until_finished(&paths, dir.path(), &commit, model);

        assert!(seen.iter().any(is_done), "{seen:?}");
        assert!(!has_notes(dir.path()));
    }

    #[test]
    fn with_git_notes_on_a_review_writes_its_commits_note_with_each_finding() {
        let home = TempDir::new().unwrap();
        let paths = paths_writing_notes(home.path());
        let (dir, _, commit) = repo_with_bug();
        identify(dir.path());
        let model = finds_the_bug;

        let seen = review_until_finished(&paths, dir.path(), &commit, model);

        let [stored] = open_findings(&paths).try_into().unwrap();
        assert!(!seen.iter().any(|activity| matches!(activity, Activity::GitNoteFailed { .. })));
        assert_eq!(
            note_of(dir.path(), &commit).unwrap(),
            format!(
                "Reviewed by Archer {VERSION} with {MODEL}.\n\
                 #{} high calc.py:2  The total leaves out the last item\n    \
                 Subtracting one changes the sum, not the number of items.\n",
                stored.id
            )
        );
    }

    #[test]
    fn a_review_with_no_findings_writes_a_note_that_says_so() {
        let home = TempDir::new().unwrap();
        let paths = paths_writing_notes(home.path());
        let (dir, _, commit) = repo_with_bug();
        identify(dir.path());
        let model = finds_nothing;

        review_until_finished(&paths, dir.path(), &commit, model);

        assert_eq!(
            note_of(dir.path(), &commit).unwrap(),
            format!("Reviewed by Archer {VERSION} with {MODEL}.\nNo findings.\n")
        );
    }

    #[test]
    fn a_title_with_an_escape_character_is_written_escaped() {
        let home = TempDir::new().unwrap();
        let paths = paths_writing_notes(home.path());
        let (dir, _, commit) = repo_with_bug();
        identify(dir.path());
        let model = || {
            finds(vec![Defect {
                title: "The total \u{1b}[2J leaves out the last item".to_owned(),
                body: "Line one\nline two".to_owned(),
                ..the_bug()
            }])
        };

        review_until_finished(&paths, dir.path(), &commit, model);

        let note = note_of(dir.path(), &commit).unwrap();
        assert!(note.contains("  The total \\u{001B}[2J leaves out the last item\n"), "{note}");
        assert!(note.contains("\n    Line one\\nline two\n"), "{note}");
        assert!(!note.contains('\u{1b}'), "{note}");
    }

    #[test]
    fn a_repository_cannot_turn_git_notes_on_and_is_warned() {
        let home = TempDir::new().unwrap();
        let paths = paths_in(home.path());
        let (dir, _, commit) = repo_with_bug_configured("[delivery]\ngit_notes = true\n");
        identify(dir.path());
        let model = finds_the_bug;

        let seen = review_until_finished(&paths, dir.path(), &commit, model);

        let warnings: Vec<&Activity> = seen
            .iter()
            .filter(|activity| matches!(activity, Activity::ConfigWarning { .. }))
            .collect();
        let [Activity::ConfigWarning { detail }] = &warnings[..] else { panic!("{seen:?}") };
        assert!(detail.starts_with("ignored `delivery.git_notes`"), "{detail}");
        assert!(seen.iter().any(is_done), "{seen:?}");
        assert!(!has_notes(dir.path()));
    }

    #[test]
    fn a_repository_can_turn_git_notes_off() {
        let home = TempDir::new().unwrap();
        let paths = paths_writing_notes(home.path());
        let (dir, _, commit) = repo_with_bug_configured("[delivery]\ngit_notes = false\n");
        identify(dir.path());
        let model = finds_the_bug;

        let seen = review_until_finished(&paths, dir.path(), &commit, model);

        assert!(seen.iter().any(is_done), "{seen:?}");
        assert!(!seen.iter().any(|activity| matches!(activity, Activity::ConfigWarning { .. })));
        assert!(!has_notes(dir.path()));
    }

    #[test]
    fn a_note_that_cannot_be_written_is_reported_and_the_review_is_done() {
        let home = TempDir::new().unwrap();
        let paths = paths_writing_notes(home.path());
        let (dir, _, commit) = repo_with_bug();
        identify(dir.path());
        fs::create_dir_all(dir.path().join(".git/refs/notes")).unwrap();
        fs::write(dir.path().join(".git/refs/notes/archer.lock"), "").unwrap();
        let model = finds_the_bug;
        let mut engine = reviewing(&paths, dir.path(), &commit, model, Box::new(|_| Ok(())));

        let seen = engine.until(|activity| matches!(activity, Activity::GitNoteFailed { .. }));
        engine.stop();

        let [.., finished, Activity::GitNoteFailed { job, detail }] = seen.as_slice() else {
            panic!("{seen:?}")
        };
        assert!(is_done(finished), "{seen:?}");
        assert_eq!(*job, job_of(finished));
        assert!(detail.contains("archer.lock"), "{detail}");
        assert_eq!(open_findings(&paths).len(), 1);
        assert_eq!(note_of(dir.path(), &commit), None);
    }

    #[test]
    fn commits_reviewed_together_each_get_a_note_naming_the_range_and_their_findings() {
        let home = TempDir::new().unwrap();
        let paths = paths_writing_notes(home.path());
        let dir = TempDir::new().unwrap();
        run_git(dir.path(), &["init", "-q", "-b", "main"]);
        identify(dir.path());
        fs::write(dir.path().join("calc.py"), "def total(items):\n    return sum(items)\n")
            .unwrap();
        fs::write(dir.path().join("names.py"), "def name(user):\n    return user.name\n").unwrap();
        run_git(dir.path(), &["add", "-A"]);
        run_git(dir.path(), &["commit", "-q", "-m", "Add total and name"]);
        let base: CommitId = run_git(dir.path(), &["rev-parse", "HEAD"]).parse().unwrap();
        fs::write(dir.path().join("names.py"), "def name(user):\n    return user.full_name\n")
            .unwrap();
        run_git(dir.path(), &["commit", "-q", "-am", "Use the full name"]);
        let first: CommitId = run_git(dir.path(), &["rev-parse", "HEAD"]).parse().unwrap();
        fs::write(dir.path().join("calc.py"), format!("def total(items):\n    {EVIDENCE}\n"))
            .unwrap();
        run_git(dir.path(), &["commit", "-q", "-am", MESSAGE]);
        let second: CommitId = run_git(dir.path(), &["rev-parse", "HEAD"]).parse().unwrap();
        paths.create_data_dir().unwrap();
        {
            let mut store = Store::open(&paths.database()).unwrap();
            for commit in [&first, &second] {
                accept(
                    &mut store,
                    &commit_event(dir.path(), commit),
                    Uncommitted::Reviewed,
                    Timestamp::now(),
                )
                .unwrap();
            }
        }
        let range = Target::Range { base, head: second.clone() };
        let mut engine = Running::new(started(&paths, connect_to(finds_the_bug)));

        let seen = engine.until(is_job_finished);
        engine.stop();

        let Some(Activity::JobFinished { target, outcome: Outcome::Done, .. }) = seen.last() else {
            panic!("{seen:?}")
        };
        assert_eq!(*target, range);
        let [stored] = open_findings(&paths).try_into().unwrap();
        let header = format!(
            "Reviewed by Archer {VERSION} with {MODEL}.\n\
             Reviewed as part of the range {}; these are its findings in this commit's files.\n",
            range.short()
        );
        assert_eq!(
            note_of(dir.path(), &first).unwrap(),
            format!("{header}No findings in this commit's files.\n")
        );
        assert_eq!(
            note_of(dir.path(), &second).unwrap(),
            format!(
                "{header}#{} high calc.py:2  The total leaves out the last item\n    \
                 Subtracting one changes the sum, not the number of items.\n",
                stored.id
            )
        );
    }

    #[test]
    fn stop_makes_run_return_within_a_second() {
        let home = TempDir::new().unwrap();
        let paths = paths_in(home.path());
        let mut engine = Running::new(started(&paths, connect_to(finds_nothing)));
        engine.until(|activity| matches!(activity, Activity::ModelReady { .. }));

        let took = engine.stop();

        assert!(took < Duration::from_secs(1), "{took:?}");
    }

    #[test]
    fn a_model_chosen_while_the_engine_runs_reviews_the_next_commit() {
        let home = TempDir::new().unwrap();
        let paths = paths_in(home.path());
        let (dir, _, commit) = repo_with_bug();
        let connected = Arc::new(Mutex::new(Vec::new()));
        let seen = Arc::clone(&connected);
        let connect: Connect = Box::new(move |config, repository| {
            let folders: Vec<PathBuf> =
                repository.iter().map(|folder| folder.to_path_buf()).collect();
            seen.lock().unwrap().push((config.provider, folders));
            let model = finds_nothing().saying(|_| Some(r#"{"findings":[]}"#.to_owned()));
            Ok(Box::new(model) as Box<dyn Backend>)
        });
        let mut engine = Running::new(started(&paths, connect));
        engine.until(|activity| matches!(activity, Activity::ModelReady { .. }));

        let chosen =
            fs::read_to_string(paths.config_file()).unwrap() + "[model]\nprovider = \"codex\"\n";
        fs::write(paths.config_file(), chosen).unwrap();
        send_patiently(&paths, commit_event(dir.path(), &commit));
        engine.until(is_job_finished);
        engine.stop();

        let connected = connected.lock().unwrap();
        let worktree = fs::canonicalize(dir.path()).unwrap();
        assert_eq!(connected[0], (None, Vec::new()));
        assert_eq!(connected[1].0, Some(crate::hosted::Provider::Codex));
        assert!(connected[1].1.contains(&worktree), "{connected:?}");
    }
}
