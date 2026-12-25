//! The thread that makes the request checks, apart from the worker so that waiting for a
//! hosted model never holds up a review.

use std::ffi::OsString;
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender};
use std::time::Duration;

use super::activity::Activity;
use super::{Stop, is_busy};
use crate::config::Config;
use crate::escape;
use crate::hosted::Provider;
use crate::paths::Paths;
use crate::request_check::{self, Checked, Checker, QueuedCheck};
use crate::store::{Store, StoreError};
use crate::time::Timestamp;

/// How long to wait before another try at a database that another process holds.
const BUSY_RETRY: Duration = Duration::from_secs(1);

pub(super) struct RequestChecks {
    pub(super) store: Store,
    pub(super) paths: Paths,
    /// Where to look for the provider's program, in the form of `PATH`.
    pub(super) search_path: OsString,
    pub(super) stop: Stop,
    /// A message means a check was queued; disconnection means stop.
    pub(super) wake: Receiver<()>,
    pub(super) activity: Sender<Activity>,
}

impl RequestChecks {
    /// Makes each queued check once it is due, until stopped. A database failure that waiting
    /// does not fix ends the checks and is reported; the worker, which uses the same database,
    /// decides whether it ends the engine.
    pub(super) fn run(mut self) {
        while !self.stop.is_requested() {
            let wait = match self.next() {
                Ok(wait) => wait,
                Err(error) if is_busy(&error) => Some(BUSY_RETRY),
                Err(error) => {
                    let detail = escape::error_line(&error);
                    self.report(Activity::RequestChecksStopped { detail });
                    return;
                }
            };
            let woken = match wait {
                Some(wait) => self.wake.recv_timeout(wait),
                None => self.wake.recv().map_err(|_| RecvTimeoutError::Disconnected),
            };
            if woken == Err(RecvTimeoutError::Disconnected) {
                return;
            }
        }
    }

    /// Makes the first queued check if it is due, and returns how long to wait for the next,
    /// or `None` to wait for one to be queued.
    fn next(&mut self) -> Result<Option<Duration>, StoreError> {
        let Some(check) = request_check::next_queued(&self.store)? else {
            return Ok(None);
        };
        let now = Timestamp::now();
        let left = check.due_at().as_millis().saturating_sub(now.as_millis());
        if let Ok(left @ 1..) = u64::try_from(left) {
            return Ok(Some(Duration::from_millis(left)));
        }
        match chosen_provider(&self.paths).filter(|_| !check.is_stale(now)) {
            Some(provider) => self.make(&check, provider)?,
            None => request_check::forget(&mut self.store, &check)?,
        }
        Ok(Some(Duration::ZERO))
    }

    fn make(&mut self, check: &QueuedCheck, provider: Provider) -> Result<(), StoreError> {
        let dir = self.paths.cache_dir().join("request-check").join(provider.as_str());
        let checker = Checker { provider, search_path: &self.search_path, dir: &dir };
        let outcome = checker.check(&self.store, check);
        let now = Timestamp::now();
        match outcome {
            Ok(Checked::Nothing) => request_check::forget(&mut self.store, check),
            Ok(Checked::Answered(answer)) => {
                self.when_not_busy(|store| request_check::record(store, check, &answer, now))?;
                self.report(Activity::RequestChecked {
                    worktree: check.worktree.clone(),
                    commits: answer.commits,
                    gaps: answer.gaps.len(),
                    cost_micros: answer.cost_micros,
                });
                Ok(())
            }
            Err(error) => {
                let detail = escape::error_line(&error);
                self.when_not_busy(|store| {
                    request_check::record_failure(store, check, &detail, now)
                })?;
                self.report(Activity::RequestNotChecked {
                    worktree: check.worktree.clone(),
                    detail,
                });
                Ok(())
            }
        }
    }

    /// Writes with `write` until the database is not busy, so that an answer that was paid for
    /// is not asked for again. Gives up once stopped, and the check is then made again.
    fn when_not_busy(
        &mut self,
        write: impl Fn(&mut Store) -> Result<(), StoreError>,
    ) -> Result<(), StoreError> {
        loop {
            match write(&mut self.store) {
                Err(error) if is_busy(&error) && !self.stop.is_requested() => {}
                written => return written,
            }
        }
    }

    fn report(&self, activity: Activity) {
        // The loop thread only goes away after this thread has ended.
        let _ = self.activity.send(activity);
    }
}

/// Whose model you have had the request check ask, or `None` when it is off. A config that
/// cannot be read turns it off, because nothing may be sent unless you clearly asked for it;
/// the worker reports why.
pub(super) fn chosen_provider(paths: &Paths) -> Option<Provider> {
    let request_check = Config::load(paths, None).ok()?.config.request_check;
    request_check.enabled.then_some(request_check.provider)
}
