//! The worker thread: connects to the model, runs one claimed job at a time, writes the git
//! notes of the commits a job reviewed when they are on, notifies you of the new critical
//! findings a job stored, and prunes the code index and the call cache between jobs.

use std::collections::HashSet;
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender};
use std::time::{Duration, Instant};

use super::activity::Activity;
use super::job::{self, JobError, Outcome, Ran, Reviewer};
use super::notification;
use super::{EngineError, Setup, Stop, git_note, is_busy, join, repository};
use crate::config::{Config, ConfigError, Loaded};
use crate::git::Repo;
use crate::index;
use crate::model::{Backend, Cached};
use crate::paths::Paths;
use crate::queue::{self, Job, JobId, QueueError};
use crate::store::Store;
use crate::time::Timestamp;

/// How long an idle worker waits for a wake-up before looking at the queue again, because
/// a job retried later, or done waiting for its agent's report, becomes due without any event.
const IDLE_WAIT: Duration = Duration::from_secs(1);

/// How long after one prune of the code index and the call cache the next is due. Wall-clock time, because a
/// monotonic clock stops while the machine sleeps.
const PRUNE_EVERY: Duration = Duration::from_secs(24 * 60 * 60);

/// How long the worker waits before it tries again to record an outcome in a busy database.
/// Each attempt also waits the database's own busy timeout.
const RECORD_RETRY: Backoff =
    Backoff { first: Duration::from_millis(100), max: Duration::from_secs(5) };

/// Growing waits between attempts: the first, doubling up to the longest.
#[derive(Debug, Clone, Copy)]
pub(super) struct Backoff {
    pub(crate) first: Duration,
    pub(crate) max: Duration,
}

pub(super) const RECONNECT: Backoff =
    Backoff { first: Duration::from_secs(5), max: Duration::from_secs(60) };

pub(super) struct Worker {
    pub(crate) store: Store,
    pub(crate) paths: Paths,
    pub(crate) setup: Setup,
    pub(crate) reconnect: Backoff,
    pub(crate) stop: Stop,
    /// A message means a job may have been queued; disconnection means stop.
    pub(crate) wake: Receiver<()>,
    pub(crate) activity: Sender<Activity>,
    /// The config warnings reported in this run, each reported once.
    pub(crate) warned: HashSet<String>,
    /// Whether this run said that desktop notifications cannot be shown here.
    pub(crate) notifications_unavailable_reported: bool,
}

enum Waited {
    Woken,
    TimedOut,
    Stopped,
}

impl Worker {
    /// Runs until stopped. Returns an error only for a database failure that is not busy.
    ///
    /// While the model server cannot be reached, or the config of the next job is invalid,
    /// jobs wait: the worker says why once and checks again after a growing delay. It connects
    /// again before each job, so that a model pulled again under the same name reviews, and
    /// is cached and stored, under its new digest.
    ///
    /// It prunes the code index and the call cache when it starts and then once a day, always
    /// between jobs.
    pub(crate) fn run(mut self) -> Result<(), EngineError> {
        let mut backend = None;
        let mut delay = self.reconnect.first;
        let mut outage_reported = false;
        let mut next_prune = Timestamp::now();
        while !self.stop.is_requested() {
            if Timestamp::now() >= next_prune {
                self.prune();
                next_prune = Timestamp::now().saturating_add(PRUNE_EVERY);
            }
            let Some(model) = backend.as_mut() else {
                // Read again at each try, so that another model takes over without a restart.
                let config = match Config::load(&self.paths, None) {
                    Ok(loaded) => loaded.config.model,
                    Err(error) => {
                        let why = || Activity::ConfigInvalid { detail: error.to_string() };
                        if !self.wait_out(why, &mut outage_reported, &mut delay) {
                            break;
                        }
                        continue;
                    }
                };
                match (self.setup.connect)(&config, &[]) {
                    Ok(connected) => {
                        self.report(Activity::ModelReady {
                            model: connected.model_id().to_owned(),
                        });
                        backend = Some(connected);
                        delay = self.reconnect.first;
                        outage_reported = false;
                    }
                    Err(error) => {
                        let why = || Activity::ModelUnavailable { error };
                        if !self.wait_out(why, &mut outage_reported, &mut delay) {
                            break;
                        }
                    }
                }
                continue;
            };
            let next = self.run_next(model)?;
            if !matches!(next, Next::ConfigInvalid(_)) {
                delay = self.reconnect.first;
                outage_reported = false;
            }
            match next {
                Next::LostModel => backend = None,
                Next::Ran => {}
                Next::ConfigInvalid(error) => {
                    let why = || Activity::ConfigInvalid { detail: error.to_string() };
                    if !self.wait_out(why, &mut outage_reported, &mut delay) {
                        break;
                    }
                }
                Next::Idle => {
                    if matches!(self.wait(IDLE_WAIT), Waited::Stopped) {
                        break;
                    }
                }
            }
        }
        Ok(())
    }

    /// Reports why jobs wait, unless this outage is reported already, then waits `delay`
    /// and doubles it up to the longest. Returns `false` when stopped.
    fn wait_out(
        &self,
        why: impl FnOnce() -> Activity,
        reported: &mut bool,
        delay: &mut Duration,
    ) -> bool {
        if !*reported {
            self.report(why());
            *reported = true;
        }
        let slept = self.sleep(*delay);
        *delay = delay.saturating_mul(2).min(self.reconnect.max);
        slept
    }

    fn run_next(&mut self, held: &mut Box<dyn Backend>) -> Result<Next, EngineError> {
        let job = match queue::claim_next(&mut self.store, Timestamp::now()) {
            Ok(Some(job)) => job,
            Ok(None) => return Ok(Next::Idle),
            // claim_next has already failed the malformed job, so the queue moves on.
            Err(QueueError::InvalidRow { .. }) => return Ok(Next::Ran),
            Err(QueueError::Store(error)) if is_busy(&error) => return Ok(Next::Idle),
            Err(error) => return Err(error.into()),
        };
        let job = match join::join_queued_commits(&mut self.store, &job, Timestamp::now()) {
            Ok(Some(joined)) => {
                self.report(Activity::CommitsJoined {
                    job: joined.range.id,
                    target: joined.range.target.clone(),
                    commits: joined.commits,
                    worktree: joined.range.worktree.clone(),
                });
                joined.range
            }
            Ok(None) => job,
            // The commit is still claimed, and is reviewed alone.
            Err(QueueError::Store(error)) if is_busy(&error) => job,
            Err(error) => return Err(error.into()),
        };
        // The job reads its change with the same git calls, and fails saying why.
        let repo = repository::open(&self.store, &job).ok();
        let loaded = match review_config(repo.as_ref(), &self.paths, &job) {
            Ok(loaded) => loaded,
            Err(error) => {
                self.release(job.id)?;
                return Ok(Next::ConfigInvalid(error));
            }
        };
        let folders = repo.as_ref().map_or_else(|| vec![job.worktree.as_path()], Repo::own_folders);
        let Ok(current) = (self.setup.connect)(&loaded.config.model, &folders) else {
            self.release(job.id)?;
            return Ok(Next::LostModel);
        };
        if current.model_id() != held.model_id() {
            self.report(Activity::ModelReady { model: current.model_id().to_owned() });
        }
        *held = current;
        let backend = held.as_ref();
        for warning in &loaded.warnings {
            let detail = warning.to_string();
            if self.warned.insert(detail.clone()) {
                self.report(Activity::ConfigWarning { detail });
            }
        }
        self.report(Activity::JobStarted {
            job: job.id,
            target: job.target.clone(),
            worktree: job.worktree.clone(),
        });
        let reviewer = Reviewer {
            backend,
            config: &loaded.config,
            config_warnings: &loaded.warnings,
            search_path: &self.setup.search_path,
            cache_dir: self.paths.cache_dir(),
            home_instructions: self.setup.home_instructions.as_deref(),
            // Only the sender is borrowed, so the job can have the store. The loop thread only
            // goes away after this thread has ended.
            report: &|activity| {
                let _ = self.activity.send(activity);
            },
        };
        let ran = match job::run(&mut self.store, &reviewer, &job, &Timestamp::now, &Instant::now) {
            Ok(ran) => ran,
            Err(error) => match self.record_when_not_busy(error)? {
                Some(ran) => ran,
                // The job stays running, and the next start requeues it.
                None => return Ok(Next::Idle),
            },
        };
        let next = if ran.model_unreachable { Next::LostModel } else { Next::Ran };
        let done = ran.outcome == Outcome::Done;
        self.report(Activity::JobFinished {
            job: ran.job,
            target: job.target.clone(),
            outcome: ran.outcome,
            summary: ran.review.map(Box::new),
        });
        if loaded.config.delivery.git_notes
            && done
            && let Err(error) = git_note::write(&self.store, &job, backend.model_id())
        {
            self.report(Activity::GitNoteFailed { job: ran.job, detail: error.to_string() });
        }
        if loaded.config.delivery.desktop_notifications {
            let notified = notification::notify(
                &self.setup.notifier,
                &mut self.notifications_unavailable_reported,
                ran.job,
                &job.worktree,
                &ran.new_critical,
            );
            if let Some(activity) = notified {
                self.report(activity);
            }
        }
        Ok(next)
    }

    /// Puts claimed job `id` back in the queue unrun.
    fn release(&mut self, id: JobId) -> Result<(), EngineError> {
        match queue::release(&mut self.store, id, Timestamp::now()) {
            Ok(()) => Ok(()),
            // A busy database leaves the job running, and the next start requeues it.
            Err(QueueError::Store(store)) if is_busy(&store) => Ok(()),
            Err(other) => Err(other.into()),
        }
    }

    /// Records the outcome `error` carries until the database is no longer busy. Requeueing
    /// instead would throw away a finished review. Returns `None` when stopped first.
    fn record_when_not_busy(&mut self, mut error: JobError) -> Result<Option<Ran>, EngineError> {
        let mut delay = RECORD_RETRY.first;
        loop {
            if !matches!(&error.source, QueueError::Store(store) if is_busy(store)) {
                return Err(error.into());
            }
            if !self.sleep(delay) {
                return Ok(None);
            }
            delay = delay.saturating_mul(2).min(RECORD_RETRY.max);
            match job::record(&mut self.store, error.job, *error.conclusion, Timestamp::now()) {
                Ok(ran) => return Ok(Some(ran)),
                Err(again) => error = again,
            }
        }
    }

    /// A failure is only reported: both are caches, and a larger one harms nothing.
    fn prune(&mut self) {
        let now = Timestamp::now();
        match index::prune(&mut self.store, now) {
            Ok(0) => {}
            Ok(files) => self.report(Activity::IndexPruned { files }),
            Err(error) => self.report(Activity::IndexPruneFailed { detail: error.to_string() }),
        }
        if let Err(error) = Cached::prune(&mut self.store, now) {
            self.report(Activity::CallCachePruneFailed { detail: error.to_string() });
        }
    }

    fn report(&self, activity: Activity) {
        // The loop thread only goes away after this thread has ended.
        let _ = self.activity.send(activity);
    }

    /// Waits for a wake-up or `timeout`.
    fn wait(&self, timeout: Duration) -> Waited {
        match self.wake.recv_timeout(timeout) {
            Ok(()) => Waited::Woken,
            Err(RecvTimeoutError::Timeout) => Waited::TimedOut,
            Err(RecvTimeoutError::Disconnected) => Waited::Stopped,
        }
    }

    /// Waits all of `duration`, ignoring wake-ups. Returns `false` when stopped.
    fn sleep(&self, duration: Duration) -> bool {
        let deadline = Instant::now() + duration;
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return true;
            }
            match self.wait(left) {
                Waited::Woken => {}
                Waited::TimedOut => return true,
                Waited::Stopped => return false,
            }
        }
    }
}

/// The configuration `job` is reviewed with: the repository's file as the commit before the
/// change records it, as its `.archerignore` is read, so that neither the change nor an
/// uncommitted edit can set how it is reviewed.
fn review_config(repo: Option<&Repo>, paths: &Paths, job: &Job) -> Result<Loaded, ConfigError> {
    match repo {
        Some(repo) => Config::load_for_change(paths, repo, &job.target),
        None => Config::load(paths, None),
    }
}

enum Next {
    Ran,
    /// The config of the claimed job is invalid, so the job went back to the queue unrun.
    ConfigInvalid(ConfigError),
    /// A job ran and found the model server unreachable, or it was unreachable before the
    /// job started, which went back to the queue unrun.
    LostModel,
    Idle,
}
