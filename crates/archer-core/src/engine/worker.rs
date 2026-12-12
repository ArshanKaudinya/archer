//! The worker thread: connects to the model and runs one claimed job at a time.

use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender};
use std::time::{Duration, Instant};

use super::activity::Activity;
use super::job::{self, JobError, Ran};
use super::{Connect, EngineError, Stop, is_busy};
use crate::model::Backend;
use crate::queue::{self, QueueError};
use crate::review::Budget;
use crate::store::Store;
use crate::time::Timestamp;

/// How long an idle worker waits for a wake-up before looking at the queue again, because
/// a job retried later becomes due without any event.
const IDLE_WAIT: Duration = Duration::from_secs(1);

/// How long the worker waits before it tries again to record an outcome in a busy database.
/// Each attempt also waits the database's own busy timeout.
const RECORD_RETRY: Backoff =
    Backoff { first: Duration::from_millis(100), max: Duration::from_secs(5) };

/// Growing waits between attempts: the first, doubling up to the longest.
#[derive(Debug, Clone, Copy)]
pub(super) struct Backoff {
    pub first: Duration,
    pub max: Duration,
}

pub(super) const RECONNECT: Backoff =
    Backoff { first: Duration::from_secs(5), max: Duration::from_secs(60) };

pub(super) struct Worker {
    pub store: Store,
    pub connect: Connect,
    pub budget: Budget,
    pub reconnect: Backoff,
    pub stop: Stop,
    /// A message means a job may have been queued; disconnection means stop.
    pub wake: Receiver<()>,
    pub activity: Sender<Activity>,
}

enum Waited {
    Woken,
    TimedOut,
    Stopped,
}

impl Worker {
    /// Runs until stopped. Returns an error only for a database failure that is not busy.
    pub fn run(mut self) -> Result<(), EngineError> {
        let mut backend = None;
        let mut delay = self.reconnect.first;
        let mut outage_reported = false;
        while !self.stop.is_requested() {
            let Some(model) = &backend else {
                match (self.connect)() {
                    Ok(connected) => {
                        self.report(Activity::ModelReady {
                            model: connected.model_id().to_owned(),
                        });
                        backend = Some(connected);
                        delay = self.reconnect.first;
                        outage_reported = false;
                    }
                    Err(error) => {
                        if !outage_reported {
                            self.report(Activity::ModelUnavailable { detail: error.to_string() });
                            outage_reported = true;
                        }
                        if !self.sleep(delay) {
                            break;
                        }
                        delay = delay.saturating_mul(2).min(self.reconnect.max);
                    }
                }
                continue;
            };
            match self.run_next(model.as_ref())? {
                Next::LostModel => backend = None,
                Next::Ran => {}
                Next::Idle => {
                    if matches!(self.wait(IDLE_WAIT), Waited::Stopped) {
                        break;
                    }
                }
            }
        }
        Ok(())
    }

    fn run_next(&mut self, backend: &dyn Backend) -> Result<Next, EngineError> {
        let job = match queue::claim_next(&mut self.store, Timestamp::now()) {
            Ok(Some(job)) => job,
            Ok(None) => return Ok(Next::Idle),
            // claim_next has already failed the malformed job, so the queue moves on.
            Err(QueueError::InvalidRow { .. }) => return Ok(Next::Ran),
            Err(QueueError::Store(error)) if is_busy(&error) => return Ok(Next::Idle),
            Err(error) => return Err(error.into()),
        };
        self.report(Activity::JobStarted {
            job: job.id,
            target: job.target.clone(),
            worktree: job.worktree.clone(),
        });
        let ran = match job::run(&mut self.store, backend, &self.budget, &job, &Timestamp::now) {
            Ok(ran) => ran,
            Err(error) => match self.record_when_not_busy(error)? {
                Some(ran) => ran,
                // The job stays running, and the next start requeues it.
                None => return Ok(Next::Idle),
            },
        };
        let next = if ran.model_unreachable { Next::LostModel } else { Next::Ran };
        self.report(Activity::JobFinished {
            job: ran.job,
            target: job.target,
            outcome: ran.outcome,
            summary: ran.review,
        });
        Ok(next)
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

enum Next {
    Ran,
    /// A job ran and found the model server unreachable.
    LostModel,
    Idle,
}
