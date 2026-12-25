//! The job queue: idempotent enqueueing, priorities, retries and cancellation.

use std::collections::{HashMap, HashSet};
use std::fmt;
use std::path::{Path, PathBuf};
use std::time::Duration;

use rusqlite::types::FromSql;
use rusqlite::{Connection, OptionalExtension, Row, params};

use crate::agent::Agent;
use crate::closed_set;
use crate::escape;
use crate::finding::Pass;
use crate::git::{CommitId, Snapshot};
use crate::review::Triage;
use crate::store::{Store, StoreError};
use crate::time::Timestamp;

/// Raised when a change to the review pipeline should make already-reviewed targets be
/// reviewed again: jobs are unique per pipeline version.
pub(crate) const PIPELINE_VERSION: u32 = 12;

const FIRST_RETRY_DELAY: Duration = Duration::from_secs(5);
const MAX_RETRY_DELAY: Duration = Duration::from_secs(10 * 60);

/// How long the review of a commit made by an agent's command waits for the agent's own hook
/// to report the session's transcript, which it does only once the whole command has ended.
/// Long enough for a push after the commit; a longer command is better reviewed while it runs.
const TRANSCRIPT_WAIT: Duration = Duration::from_secs(10);

/// How many runs of a job the model server may fail before the job fails for good, after
/// about 11 minutes of waits between them: a server that answers but never manages a review
/// would otherwise have it tried again for ever.
const MAX_MODEL_FAILURES: u32 = 8;

/// How many more times a commit a hosted model refused that often is tried once it answers again:
/// a backlog can reach the usage limit again, but a commit that always fails must end.
const MAX_CATCH_UPS: u32 = 4;

const JOB_COLUMNS: &str = "id, repo_id, worktree, target_kind, target, priority, state, attempts, \
                           agent, session, transcript, error";

/// A repository registered in the database, identified by its git common directory.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct RepoId(pub(crate) i64);

impl fmt::Display for RepoId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}

/// A job in the queue.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Serialize)]
#[serde(transparent)]
pub struct JobId(pub(crate) i64);

impl fmt::Display for JobId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}

/// What a job reviews.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Target {
    /// One commit.
    Commit(CommitId),
    /// The commits after `base`, up to and including `head`.
    Range {
        /// The last commit not reviewed.
        base: CommitId,
        /// The last commit reviewed.
        head: CommitId,
    },
    /// Uncommitted changes, recorded as a tree against the commit they were made on.
    Snapshot(Snapshot),
}

impl Target {
    /// The target on one line for people: `9fceb02`, `9fceb02..1b2e1d6`, or
    /// `uncommitted changes on 9fceb02`, each commit by [`CommitId::short`].
    #[must_use]
    pub fn short(&self) -> String {
        match self {
            Target::Commit(commit) => commit.short().to_owned(),
            Target::Range { base, head } => format!("{}..{}", base.short(), head.short()),
            Target::Snapshot(snapshot) => match &snapshot.base {
                Some(base) => format!("uncommitted changes on {}", base.short()),
                None => "uncommitted changes".to_owned(),
            },
        }
    }

    fn kind(&self) -> &'static str {
        match self {
            Target::Commit(_) => "commit",
            Target::Range { .. } => "range",
            Target::Snapshot(_) => "tree",
        }
    }

    fn encode(&self) -> String {
        match self {
            Target::Commit(id) => id.to_string(),
            Target::Range { base, head } => format!("{base}..{head}"),
            Target::Snapshot(Snapshot { base, tree }) => {
                format!("{}..{tree}", base.as_ref().map_or("", CommitId::as_str))
            }
        }
    }

    pub(crate) fn decode(kind: &str, target: &str) -> Result<Target, String> {
        let invalid = |reason: &dyn fmt::Display| format!("{kind} target `{target}`: {reason}");
        let halves = || target.split_once("..").ok_or_else(|| invalid(&"expected `base..head`"));
        match kind {
            "commit" => target.parse().map(Target::Commit).map_err(|e| invalid(&e)),
            "range" => {
                let (base, head) = halves()?;
                Ok(Target::Range {
                    base: base.parse().map_err(|e| invalid(&e))?,
                    head: head.parse().map_err(|e| invalid(&e))?,
                })
            }
            "tree" => {
                let (base, tree) = halves()?;
                let base = match base {
                    "" => None,
                    base => Some(base.parse().map_err(|e| invalid(&e))?),
                };
                Ok(Target::Snapshot(Snapshot {
                    base,
                    tree: tree.parse().map_err(|e| invalid(&e))?,
                }))
            }
            _ => Err(format!("unknown target kind `{kind}`")),
        }
    }
}

/// As the target is stored: the commit id, `base..head`, or `base..tree`.
impl serde::Serialize for Target {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.encode())
    }
}

/// How urgently a job should run.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Priority {
    /// A commit made by a coding agent.
    AgentCommit,
    /// A commit made by the user, or a review the user asked for.
    UserCommit,
    /// Uncommitted changes at the end of an agent's turn.
    Uncommitted,
}

impl Priority {
    /// Lower runs first.
    fn value(self) -> i64 {
        match self {
            Priority::AgentCommit => 0,
            Priority::UserCommit => 1,
            Priority::Uncommitted => 2,
        }
    }

    fn from_value(value: i64) -> Option<Priority> {
        match value {
            0 => Some(Priority::AgentCommit),
            1 => Some(Priority::UserCommit),
            2 => Some(Priority::Uncommitted),
            _ => None,
        }
    }
}

closed_set! {
    /// Where a job is in its life: `queued → running → done | failed | cancelled`.
    JobState as "job state" {
        /// Waiting to run once its next attempt is due.
        Queued = "queued",
        /// Being reviewed now.
        Running = "running",
        /// Reviewed.
        Done = "done",
        /// Ended with an error that cannot be retried.
        Failed = "failed",
        /// Superseded before it ran.
        Cancelled = "cancelled",
    }
}

/// Who asked for a job.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Request {
    /// A hook or an agent adapter reported a commit or a turn end.
    Event,
    /// The user asked for a review. It revives a failed or cancelled job, and with
    /// `force` a done one too.
    Review {
        /// Review again even if this target was already reviewed.
        force: bool,
    },
}

/// A job to add to the queue.
#[derive(Debug, Clone)]
pub struct NewJob {
    /// The repository to review.
    pub repo: RepoId,
    /// Absolute path of the worktree the request came from.
    pub worktree: PathBuf,
    /// What to review.
    pub target: Target,
    /// How urgently.
    pub priority: Priority,
    /// The agent that caused the request, if known.
    pub agent: Option<Agent>,
    /// The agent's session id, if known.
    pub session: Option<String>,
    /// Absolute path of the transcript file of the agent's session, if known.
    pub transcript: Option<PathBuf>,
    /// Who asked.
    pub requested: Request,
}

impl Request {
    /// As `jobs.requested` stores it: once you ask for a target, its job stays yours.
    fn stored(self) -> &'static str {
        match self {
            Request::Event => "event",
            Request::Review { .. } => "review",
        }
    }
}

impl NewJob {
    /// When a review of this job may start: at once, unless a report with the transcript of
    /// the agent's session should follow soon, because git reported a commit of Claude
    /// Code's, the only agent whose transcript a review reads.
    fn due(&self, has_transcript: bool, now: Timestamp) -> Timestamp {
        let expects_transcript = !has_transcript
            && self.requested == Request::Event
            && self.agent == Some(Agent::Claude)
            && matches!(self.target, Target::Commit(_));
        if expects_transcript { now.saturating_add(TRANSCRIPT_WAIT) } else { now }
    }

    /// The states of an existing job with the same target that this request puts back in
    /// the queue. A snapshot revives a cancelled job because the worktree has returned to a
    /// state whose review was cancelled.
    fn revives(&self) -> &'static [JobState] {
        let snapshot = matches!(self.target, Target::Snapshot(_));
        match self.requested {
            Request::Event if snapshot => &[JobState::Cancelled],
            Request::Event => &[],
            Request::Review { force: false } => &[JobState::Failed, JobState::Cancelled],
            Request::Review { force: true } => {
                &[JobState::Failed, JobState::Cancelled, JobState::Done]
            }
        }
    }
}

/// A job as stored in the queue.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Job {
    /// The job.
    pub id: JobId,
    /// The repository it reviews.
    pub(crate) repo: RepoId,
    /// Absolute path of the worktree it came from.
    pub(crate) worktree: PathBuf,
    /// What it reviews.
    pub target: Target,
    /// How urgently it runs.
    pub(crate) priority: Priority,
    /// Where it is in its life.
    pub state: JobState,
    /// How many times it has been claimed.
    pub(crate) attempts: u32,
    /// The agent whose work it reviews, if known.
    pub(crate) agent: Option<Agent>,
    /// The agent's session id, if known.
    pub(crate) session: Option<String>,
    /// Absolute path of the transcript file of the agent's session, if known.
    pub transcript: Option<PathBuf>,
    /// The last failure, if any.
    pub error: Option<String>,
}

impl Job {
    /// Whether the job reviews work that `agent` did in its session `session`.
    #[must_use]
    pub fn is_from_session(&self, agent: Agent, session: &str) -> bool {
        self.agent == Some(agent) && self.session.as_deref() == Some(session)
    }
}

/// What [`enqueue`] did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Enqueued {
    /// Added a new job.
    New(JobId),
    /// Put the existing job for this target back in the queue: it had ended, done, failed or
    /// cancelled, and the request revives that state.
    Requeued(JobId),
    /// Merged into the existing job for this target, which is queued or running.
    Merged(JobId),
    /// Left the existing job for this target as it is: it failed or was cancelled, and the
    /// request does not revive that state.
    Unchanged(JobId),
    /// The target was already reviewed, and the request did not force another review.
    AlreadyDone(JobId),
}

/// What a job cost, as [`cost`] reads it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct JobCost {
    /// From the job's creation to its last change: for a job that has ended, to its end.
    pub took: Duration,
    /// The model calls its latest run made, retries and cached answers included.
    pub calls: u32,
}

/// How many jobs are in each state that needs attention.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct JobCounts {
    /// Waiting to run, including those waiting for a retry or for their agent's report.
    pub queued: u32,
    /// Those of the queued that failed at least once and wait for a retry.
    pub retrying: u32,
    /// Being reviewed now.
    pub running: u32,
    /// Ended with an error, and what they review was not reviewed since.
    pub failed: u32,
}

/// A failure of a job, as [`last_problem`] reads it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Problem {
    /// What the job reviews.
    pub target: Target,
    /// Absolute path of the worktree it came from.
    pub worktree: PathBuf,
    /// When it failed, or was last put back in the queue since.
    pub at: Timestamp,
    /// Why it failed the last time, unless the database does not say.
    pub error: Option<String>,
    /// Whether it is tried again.
    pub next: NextTry,
}

/// When a job that failed is tried again.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NextTry {
    /// It failed for good, until you ask for the review again.
    Never,
    /// It runs again now.
    Now,
    /// It is due at this time, and runs then or when the engine is next free.
    At(Timestamp),
}

/// Why a queue operation failed.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum QueueError {
    /// The database failed.
    #[error(transparent)]
    Store(#[from] StoreError),

    /// A job was to leave `running`, but is in another state.
    #[error(
        "job {id} is {state}, not running, so its result was not recorded; another Archer \
         process may have finished or requeued it"
    )]
    NotRunning {
        /// The job.
        id: JobId,
        /// The state it is actually in.
        state: JobState,
    },

    /// No job has this id.
    #[error("there is no job {id} in the database; check the id with `archer status`")]
    UnknownJob {
        /// The id that was looked up.
        id: JobId,
    },

    /// A job row holds a value this version of Archer cannot read.
    #[error(
        "job {id} in the database is malformed ({detail}); it was written by another version \
         of Archer or edited by hand"
    )]
    InvalidRow {
        /// The job.
        id: JobId,
        /// What is wrong with it.
        detail: String,
    },

    /// A path the database must store as text is not valid UTF-8.
    #[error(
        "{} is not a valid UTF-8 path; Archer needs UTF-8 paths, so rename or move the repository",
        escape::for_display(&path.to_string_lossy())
    )]
    NonUtf8Path {
        /// The path, with invalid bytes replaced.
        path: PathBuf,
    },
}

/// Registers the repository whose git common directory is `git_dir`, or finds it if it is
/// already registered.
///
/// # Errors
///
/// Fails if `git_dir` is not UTF-8 or the database fails.
pub fn register_repo(
    store: &mut Store,
    git_dir: &Path,
    now: Timestamp,
) -> Result<RepoId, QueueError> {
    let git_dir = utf8(git_dir)?;
    let id = store.write(|tx| {
        tx.execute(
            "INSERT INTO repos (git_dir, created_at) VALUES (?1, ?2)
             ON CONFLICT (git_dir) DO NOTHING",
            params![git_dir, now.as_millis()],
        )?;
        Ok(tx.query_row("SELECT id FROM repos WHERE git_dir = ?1", [git_dir], |row| row.get(0))?)
    })?;
    Ok(RepoId(id))
}

/// The registered repository whose git common directory is `git_dir`, or `None` if it has
/// never been registered. Registers nothing.
///
/// # Errors
///
/// Fails if `git_dir` is not UTF-8 or the database fails.
pub fn find_repo(store: &Store, git_dir: &Path) -> Result<Option<RepoId>, QueueError> {
    let git_dir = utf8(git_dir)?;
    let id = store.read(|conn| {
        Ok(conn
            .query_row("SELECT id FROM repos WHERE git_dir = ?1", [git_dir], |row| row.get(0))
            .optional()?)
    })?;
    Ok(id.map(RepoId))
}

/// The git common directory of `repo`.
///
/// # Errors
///
/// Fails if the database fails.
pub(crate) fn git_dir(store: &Store, repo: RepoId) -> Result<PathBuf, StoreError> {
    store.read(|conn| {
        Ok(conn.query_row("SELECT git_dir FROM repos WHERE id = ?1", [repo.0], |row| {
            row.get::<_, String>(0).map(PathBuf::from)
        })?)
    })
}

/// The git common directory of every registered repository.
///
/// # Errors
///
/// Fails if the database fails.
pub(crate) fn git_dirs(store: &Store) -> Result<Vec<PathBuf>, StoreError> {
    store.read(|conn| {
        Ok(conn
            .prepare("SELECT git_dir FROM repos ORDER BY id")?
            .query_map([], |row| row.get::<_, String>(0).map(PathBuf::from))?
            .collect::<rusqlite::Result<_>>()?)
    })
}

/// Whether any review of `repo` has finished.
///
/// # Errors
///
/// Fails if the database fails.
pub fn has_reviewed(store: &Store, repo: RepoId) -> Result<bool, QueueError> {
    Ok(store.read(|conn| {
        Ok(conn.query_row(
            "SELECT EXISTS (SELECT 1 FROM jobs WHERE repo_id = ?1 AND state = 'done')",
            [repo.0],
            |row| row.get(0),
        )?)
    })?)
}

/// Adds a job, or merges it into the existing job for the same repository, target and
/// pipeline version. A snapshot job also cancels every other queued snapshot job from the
/// same worktree.
///
/// A job without a transcript takes the one its agent's session reported before. While a
/// commit of Claude Code's has none, its job is due 10 seconds from now, or as soon as a
/// request of an agent's or yours that need not wait merges into it.
///
/// # Errors
///
/// Fails if the worktree or transcript path is not UTF-8, the repository is not registered,
/// or the database fails.
pub fn enqueue(store: &mut Store, job: &NewJob, now: Timestamp) -> Result<Enqueued, QueueError> {
    let paths = JobPaths::of(job)?;
    Ok(store.write(|tx| Ok(enqueue_in(tx, job, paths, now)?))?)
}

/// Gives `transcript`, which `agent` reported for its session `session`, to every unfinished
/// job of that session that has none, and makes those that waited for it due.
///
/// # Errors
///
/// Fails if `transcript` is not UTF-8 or the database fails.
pub(crate) fn share_transcript(
    store: &mut Store,
    agent: Agent,
    session: &str,
    transcript: &Path,
    now: Timestamp,
) -> Result<(), QueueError> {
    let transcript = utf8(transcript)?;
    Ok(store.write(|tx| {
        tx.execute(
            "UPDATE jobs SET transcript = ?3,
                 next_attempt_at = CASE WHEN state = 'queued' AND attempts = 0
                                        THEN min(next_attempt_at, ?4) ELSE next_attempt_at END
             WHERE state IN ('queued', 'running') AND agent = ?1 AND session = ?2
               AND transcript IS NULL",
            params![agent.as_str(), session, transcript, now.as_millis()],
        )?;
        Ok(())
    })?)
}

/// The transcript job `id` has now, which its agent may have reported after it was claimed.
///
/// # Errors
///
/// Fails if the database fails.
pub(crate) fn transcript(store: &Store, id: JobId) -> Result<Option<PathBuf>, StoreError> {
    store.read(|conn| {
        Ok(conn
            .query_row("SELECT transcript FROM jobs WHERE id = ?1", [id.0], |row| {
                row.get::<_, Option<String>>(0)
            })
            .optional()?
            .flatten()
            .map(PathBuf::from))
    })
}

/// Cancels the queued snapshot jobs of `repo` that came from `worktree`, and returns them.
/// Run when the worktree has no uncommitted changes, so that their work is now committed.
///
/// # Errors
///
/// Fails if `worktree` is not UTF-8 or the database fails.
pub(crate) fn cancel_queued_snapshots(
    store: &mut Store,
    repo: RepoId,
    worktree: &Path,
    now: Timestamp,
) -> Result<Vec<JobId>, QueueError> {
    let worktree = utf8(worktree)?;
    Ok(store.write(|tx| Ok(cancel_queued_snapshots_in(tx, repo, worktree, None, now)?))?)
}

/// What [`replace_queued_commits`] changed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Replaced {
    /// The queued jobs of old commits, now cancelled.
    pub(crate) cancelled: Vec<JobId>,
    /// The jobs enqueued for their new commits.
    pub(crate) queued: Vec<(JobId, Enqueued)>,
}

/// For each `(old, new)` pair whose old commit has a queued job in `repo`, cancels that job
/// and enqueues one for the new commit in `worktree`, with the cancelled job's priority,
/// agent, session and transcript, because a rebase does not change whose work a commit is.
/// Both happen in one transaction, so an old commit is never cancelled without its new
/// commit being queued. A pair whose old commit has no queued job changes nothing, and a new
/// commit shared by several pairs is enqueued once, for the first of them. An old commit
/// joined into a range that is still queued counts as queued: the range is cancelled, and
/// the other commits it joined go back in the queue on their own.
///
/// # Errors
///
/// Fails if `worktree` is not UTF-8 or the database fails; then nothing is changed.
pub(crate) fn replace_queued_commits(
    store: &mut Store,
    repo: RepoId,
    worktree: &Path,
    rewrites: &[(CommitId, CommitId)],
    now: Timestamp,
) -> Result<Replaced, QueueError> {
    let olds: Vec<CommitId> = rewrites.iter().map(|(old, _)| old.clone()).collect();
    let worktree_text = utf8(worktree)?;
    Ok(store.write(|tx| {
        let ranges = cancel_queued_ranges_joining(tx, repo, &olds, now)?;
        let cancelled = cancel_queued_commits_in(tx, repo, &olds, now)?;
        let replaced: HashMap<&CommitId, &CancelledCommit> =
            cancelled.iter().map(|cancelled| (&cancelled.commit, cancelled)).collect();
        let mut enqueued_news = HashSet::new();
        let mut queued = Vec::new();
        for (old, new) in rewrites {
            if let Some(cancelled) = replaced.get(old)
                && enqueued_news.insert(new)
            {
                let old_job = cancelled.job.as_ref();
                let job = NewJob {
                    repo,
                    worktree: worktree.to_owned(),
                    target: Target::Commit(new.clone()),
                    priority: old_job.map_or(Priority::UserCommit, |job| job.priority),
                    agent: old_job.and_then(|job| job.agent),
                    session: old_job.and_then(|job| job.session.clone()),
                    transcript: old_job.and_then(|job| job.transcript.clone()),
                    requested: Request::Event,
                };
                let paths = JobPaths {
                    worktree: worktree_text,
                    transcript: job.transcript.as_deref().and_then(Path::to_str),
                };
                let enqueued = enqueue_in(tx, &job, paths, now)?;
                let (Enqueued::New(id)
                | Enqueued::Requeued(id)
                | Enqueued::Merged(id)
                | Enqueued::Unchanged(id)
                | Enqueued::AlreadyDone(id)) = enqueued;
                queued.push((id, enqueued));
            }
        }
        let cancelled = ranges.into_iter().chain(cancelled.iter().map(|cancelled| cancelled.id));
        Ok(Replaced { cancelled: cancelled.collect(), queued })
    })?)
}

/// Cancels the queued range jobs that joined one of `commits`, and puts every commit job they
/// joined back in the queue. Returns the ranges.
fn cancel_queued_ranges_joining(
    tx: &Connection,
    repo: RepoId,
    commits: &[CommitId],
    now: Timestamp,
) -> rusqlite::Result<Vec<JobId>> {
    let mut cancel = tx.prepare_cached(
        "UPDATE jobs SET state = 'cancelled', error = ?3, updated_at = ?4
         WHERE state = 'queued' AND target_kind = 'range'
           AND id = (SELECT joined_into FROM jobs
                     WHERE repo_id = ?1 AND target_kind = 'commit' AND target = ?2
                       AND pipeline_version = ?5)
         RETURNING id",
    )?;
    let reason = "cancelled because commits it joined were rewritten";
    let mut ranges = Vec::new();
    for commit in commits {
        let args = params![repo.0, commit.as_str(), reason, now.as_millis(), PIPELINE_VERSION];
        if let Some(range) = cancel.query_row(args, |row| row.get(0).map(JobId)).optional()? {
            requeue_joined_in(tx, range, now)?;
            ranges.push(range);
        }
    }
    Ok(ranges)
}

/// Puts the commit jobs joined into `range` back in the queue, due at once, because the range
/// will not review them.
fn requeue_joined_in(tx: &Connection, range: JobId, now: Timestamp) -> rusqlite::Result<usize> {
    tx.prepare_cached(
        "UPDATE jobs SET state = 'queued', joined_into = NULL, error = NULL,
                         next_attempt_at = ?2, updated_at = ?2
         WHERE joined_into = ?1",
    )?
    .execute(params![range.0, now.as_millis()])
}

/// A job's paths as the text the database stores.
#[derive(Clone, Copy)]
struct JobPaths<'a> {
    worktree: &'a str,
    transcript: Option<&'a str>,
}

impl<'a> JobPaths<'a> {
    fn of(job: &'a NewJob) -> Result<Self, QueueError> {
        Ok(Self {
            worktree: utf8(&job.worktree)?,
            transcript: job.transcript.as_deref().map(utf8).transpose()?,
        })
    }
}

/// The job a request for a target finds, with the range it was joined into, as stored.
struct Existing {
    id: JobId,
    state: String,
    range: Option<(JobId, String)>,
}

fn enqueue_in(
    tx: &Connection,
    job: &NewJob,
    paths: JobPaths<'_>,
    now: Timestamp,
) -> rusqlite::Result<Enqueued> {
    let worktree = paths.worktree;
    let transcript = match paths.transcript {
        Some(transcript) => Some(transcript.to_owned()),
        None => session_transcript(tx, job)?,
    };
    let transcript = transcript.as_deref();
    let due = job.due(transcript.is_some(), now);
    let kind = job.target.kind();
    let target = job.target.encode();
    let revives = job.revives();
    let revives_state = |state: &str| revives.iter().any(|revived| revived.as_str() == state);
    let revivable = |i: usize| revives.get(i).map(|state| state.as_str());
    let before = tx
        .query_row(
            "SELECT own.id, own.state, range.id, range.state
             FROM jobs AS own LEFT JOIN jobs AS range ON range.id = own.joined_into
             WHERE own.repo_id = ?1 AND own.target_kind = ?2 AND own.target = ?3
               AND own.pipeline_version = ?4",
            params![job.repo.0, kind, target, PIPELINE_VERSION],
            |row| {
                Ok(Existing {
                    id: JobId(row.get(0)?),
                    state: row.get(1)?,
                    range: match (row.get(2)?, row.get(3)?) {
                        (Some(id), Some(state)) => Some((JobId(id), state)),
                        _ => None,
                    },
                })
            },
        )
        .optional()?;
    let forced = matches!(job.requested, Request::Review { force: true });
    if let Some(Existing { id: own, range: Some((range, range_state)), .. }) = &before
        && !forced
        && !revives_state(range_state)
    {
        fill_in(tx, *own, job, transcript)?;
        fill_in(tx, *range, job, transcript)?;
        return Ok(match range_state.as_str() {
            "done" => Enqueued::AlreadyDone(*range),
            "failed" | "cancelled" => Enqueued::Unchanged(*own),
            _ => Enqueued::Merged(*range),
        });
    }
    let id: i64 = tx.query_row(
        "INSERT INTO jobs (repo_id, worktree, target_kind, target, pipeline_version, priority,
                           state, next_attempt_at, agent, session, transcript, requested,
                           created_at, updated_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, 'queued', ?16, ?8, ?9, ?10, ?14, ?7, ?7)
         ON CONFLICT (repo_id, target_kind, target, pipeline_version) DO UPDATE SET
             state = CASE WHEN state IN (?11, ?12, ?13) THEN 'queued' ELSE state END,
             attempts = CASE WHEN state IN (?11, ?12, ?13) THEN 0 ELSE attempts END,
             model_failures = CASE WHEN state IN (?11, ?12, ?13) THEN 0 ELSE model_failures END,
             error = CASE WHEN state IN (?11, ?12, ?13) THEN NULL ELSE error END,
             next_attempt_at = CASE WHEN state IN (?11, ?12, ?13)
                                    THEN excluded.next_attempt_at
                                    WHEN state = 'queued' AND attempts = 0
                                         AND (excluded.agent IS NOT NULL
                                              OR excluded.requested = 'review')
                                    THEN min(next_attempt_at, excluded.next_attempt_at)
                                    ELSE next_attempt_at END,
             joined_into = CASE WHEN state IN (?11, ?12, ?13) THEN NULL ELSE joined_into END,
             token_ratio = CASE WHEN ?15 AND state IN (?11, ?12, ?13)
                                THEN NULL ELSE token_ratio END,
             requested = CASE WHEN excluded.requested = 'review' THEN 'review' ELSE requested END,
             updated_at = excluded.updated_at
         RETURNING id",
        params![
            job.repo.0,
            worktree,
            kind,
            target,
            PIPELINE_VERSION,
            job.priority.value(),
            now.as_millis(),
            job.agent.map(Agent::as_str),
            job.session,
            transcript,
            revivable(0),
            revivable(1),
            revivable(2),
            job.requested.stored(),
            forced,
            due.as_millis(),
        ],
        |row| row.get(0),
    )?;
    let id = JobId(id);
    fill_in(tx, id, job, transcript)?;
    if let Target::Snapshot(_) = job.target {
        cancel_queued_snapshots_in(tx, job.repo, worktree, Some(id), now)?;
    }
    Ok(match before.as_ref().map(|existing| existing.state.as_str()) {
        None => Enqueued::New(id),
        Some(state) if revives_state(state) => Enqueued::Requeued(id),
        Some("done") => Enqueued::AlreadyDone(id),
        Some("failed" | "cancelled") => Enqueued::Unchanged(id),
        Some(_) => Enqueued::Merged(id),
    })
}

/// The transcript the agent's session of `job` reported with an earlier job, if any.
fn session_transcript(tx: &Connection, job: &NewJob) -> rusqlite::Result<Option<String>> {
    let (Some(agent), Some(session)) = (job.agent, &job.session) else {
        return Ok(None);
    };
    tx.prepare_cached(
        "SELECT transcript FROM jobs
         WHERE agent = ?1 AND session = ?2 AND transcript IS NOT NULL
         ORDER BY id DESC LIMIT 1",
    )?
    .query_row(params![agent.as_str(), session], |row| row.get(0))
    .optional()
}

/// Raises the priority of the existing job `id` to that of `job`, and fills in what is still
/// empty of its agent, session and transcript, never pairing one session with another's
/// transcript. A transcript that `job` itself carries, rather than takes from an earlier job,
/// replaces that of the same session, whose file may have moved.
fn fill_in(
    tx: &Connection,
    id: JobId,
    job: &NewJob,
    transcript: Option<&str>,
) -> rusqlite::Result<usize> {
    tx.prepare_cached(
        "UPDATE jobs SET
             priority = min(priority, ?2),
             agent = coalesce(agent, ?3),
             session = CASE WHEN session IS NULL AND (agent IS NULL OR agent = ?3)
                            THEN ?4 ELSE session END,
             transcript = CASE WHEN ?6 AND agent = ?3 AND session = ?4 THEN ?5
                               WHEN transcript IS NULL
                                    AND (agent IS NULL OR agent = ?3)
                                    AND (session IS NULL OR session = ?4)
                               THEN ?5 ELSE transcript END
         WHERE id = ?1",
    )?
    .execute(params![
        id.0,
        job.priority.value(),
        job.agent.map(Agent::as_str),
        job.session,
        transcript,
        job.transcript.is_some(),
    ])
}

fn cancel_queued_snapshots_in(
    tx: &Connection,
    repo: RepoId,
    worktree: &str,
    keep: Option<JobId>,
    now: Timestamp,
) -> rusqlite::Result<Vec<JobId>> {
    tx.prepare_cached(
        "UPDATE jobs SET state = 'cancelled', updated_at = ?4
         WHERE repo_id = ?1 AND worktree = ?2 AND target_kind = 'tree'
           AND state = 'queued' AND id IS NOT ?3
         RETURNING id",
    )?
    .query_map(params![repo.0, worktree, keep.map(|id| id.0), now.as_millis()], |row| {
        row.get(0).map(JobId)
    })?
    .collect()
}

/// A queued commit job that was cancelled.
struct CancelledCommit {
    id: JobId,
    commit: CommitId,
    /// The job as it was, unless its row is malformed.
    job: Option<Job>,
}

fn cancel_queued_commits_in(
    tx: &Connection,
    repo: RepoId,
    commits: &[CommitId],
    now: Timestamp,
) -> rusqlite::Result<Vec<CancelledCommit>> {
    let mut cancel = tx.prepare_cached(&format!(
        "UPDATE jobs SET state = 'cancelled', updated_at = ?3
         WHERE repo_id = ?1 AND target_kind = 'commit' AND target = ?2 AND state = 'queued'
         RETURNING {JOB_COLUMNS}"
    ))?;
    let mut cancelled = Vec::new();
    for commit in commits {
        let args = params![repo.0, commit.as_str(), now.as_millis()];
        for row in cancel.query_map(args, read_job)? {
            let (id, job) = row?;
            cancelled.push(CancelledCommit { id, commit: commit.clone(), job: job.ok() });
        }
    }
    Ok(cancelled)
}

/// What makes job `j` one that can join job `c`, which was claimed, into one range: `j` is
/// a commit job queued by a hook, of the same pipeline version, repository, worktree, agent
/// and session as `c`, and neither job is one you asked for with `archer review`, or one whose
/// commit a failed range gave back to be reviewed on its own. An agent's jobs without a session
/// may come from different ones, so they join nothing.
const JOINS_CLAIMED: &str = "j.id != c.id AND j.target_kind = 'commit' AND j.state = 'queued'
     AND j.requested = 'event' AND c.requested = 'event'
     AND j.failed_range IS NULL AND c.failed_range IS NULL
     AND j.pipeline_version = c.pipeline_version AND j.repo_id = c.repo_id
     AND j.worktree = c.worktree AND j.agent IS c.agent AND j.session IS c.session
     AND (c.agent IS NULL OR c.session IS NOT NULL)";

/// The queued commit jobs that could be reviewed in one range with `claimed`, due by `now`,
/// oldest first: see [`JOINS_CLAIMED`]. A job whose commit cannot be read is left out, to
/// fail on its own when it is claimed.
///
/// # Errors
///
/// Fails if the database fails.
pub(crate) fn joinable_commits(
    store: &Store,
    claimed: &Job,
    now: Timestamp,
) -> Result<Vec<(JobId, CommitId)>, QueueError> {
    let rows = store.read(|conn| {
        let sql = format!(
            "SELECT j.id, j.target FROM jobs AS j, jobs AS c
             WHERE c.id = ?1 AND j.next_attempt_at <= ?2 AND {JOINS_CLAIMED}
             ORDER BY j.created_at, j.id"
        );
        Ok(conn
            .prepare(&sql)?
            .query_map(params![claimed.id.0, now.as_millis()], |row| {
                Ok((JobId(row.get(0)?), row.get::<_, String>(1)?))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?)
    })?;
    Ok(rows
        .into_iter()
        .filter_map(|(id, target)| target.parse().ok().map(|commit| (id, commit)))
        .collect())
}

/// Replaces `claimed`, a running commit job, and `joined`, queued commit jobs, with one
/// running job that reviews the range `base..head`, all in one transaction. Each replaced
/// job becomes `cancelled`, names the range in its error, and records the range's job in
/// `joined_into`. The range's job takes the worktree, priority, agent, session and
/// transcript of `claimed`, and counts as many attempts as the joined job claimed most
/// often, this claim included, so a commit that keeps failing keeps its backoff.
///
/// Changes nothing and returns `None` when `claimed` is no longer running or was given an
/// agent or session since it was claimed, one of `joined` can no longer join it (see
/// [`JOINS_CLAIMED`]) or is not due, or a job for the range already exists.
///
/// # Errors
///
/// Fails if a path is not UTF-8 or the database fails.
pub(crate) fn join_into_range(
    store: &mut Store,
    claimed: &Job,
    joined: &[JobId],
    base: CommitId,
    head: CommitId,
    now: Timestamp,
) -> Result<Option<Job>, QueueError> {
    let reason = format!("reviewed as part of the range {}..{}", base.short(), head.short());
    let range = NewJob {
        repo: claimed.repo,
        worktree: claimed.worktree.clone(),
        target: Target::Range { base, head },
        priority: claimed.priority,
        agent: claimed.agent,
        session: claimed.session.clone(),
        transcript: claimed.transcript.clone(),
        requested: Request::Event,
    };
    let paths = JobPaths::of(&range)?;
    let found = store.write(|tx| {
        let counts = |row: &Row<'_>| Ok((row.get::<_, u32>(0)?, row.get::<_, u32>(1)?));
        let Some((mut attempts, mut model_failures)) = tx
            .query_row(
                "SELECT attempts, model_failures FROM jobs
                 WHERE id = ?1 AND state = 'running' AND target_kind = 'commit'
                   AND requested = 'event' AND agent IS ?2 AND session IS ?3",
                params![claimed.id.0, claimed.agent.map(Agent::as_str), claimed.session],
                counts,
            )
            .optional()?
        else {
            return Ok(None);
        };
        let mut joinable = tx.prepare_cached(&format!(
            "SELECT j.attempts, j.model_failures FROM jobs AS j, jobs AS c
             WHERE c.id = ?1 AND j.id = ?2 AND j.next_attempt_at <= ?3 AND {JOINS_CLAIMED}"
        ))?;
        for id in joined {
            let args = params![claimed.id.0, id.0, now.as_millis()];
            let Some((earlier, failures)) = joinable.query_row(args, counts).optional()? else {
                return Ok(None);
            };
            attempts = attempts.max(earlier.saturating_add(1));
            model_failures = model_failures.max(failures);
        }
        let range_exists: bool = tx.query_row(
            "SELECT EXISTS (SELECT 1 FROM jobs WHERE repo_id = ?1 AND target_kind = ?2
                                                 AND target = ?3 AND pipeline_version = ?4)",
            params![range.repo.0, range.target.kind(), range.target.encode(), PIPELINE_VERSION],
            |row| row.get(0),
        )?;
        if range_exists {
            return Ok(None);
        }
        let id = match enqueue_in(tx, &range, paths, now)? {
            Enqueued::New(id) => id,
            // Ruled out above: no job for the range existed.
            Enqueued::Requeued(_)
            | Enqueued::Merged(_)
            | Enqueued::Unchanged(_)
            | Enqueued::AlreadyDone(_) => return Ok(None),
        };
        let sql = format!(
            "UPDATE jobs SET state = 'running', attempts = ?2, model_failures = ?4, updated_at = ?3
             WHERE id = ?1 RETURNING {JOB_COLUMNS}"
        );
        let args = params![id.0, attempts, now.as_millis(), model_failures];
        let started = tx.query_row(&sql, args, read_job)?;
        let mut cancel = tx.prepare_cached(
            "UPDATE jobs SET state = 'cancelled', error = ?2, joined_into = ?3, updated_at = ?4
             WHERE id = ?1 AND state IN ('queued', 'running')",
        )?;
        for replaced in std::iter::once(claimed.id).chain(joined.iter().copied()) {
            cancel.execute(params![replaced.0, reason, id.0, now.as_millis()])?;
        }
        Ok(Some(started))
    })?;
    found.map(|(id, job)| job.map_err(|detail| QueueError::InvalidRow { id, detail })).transpose()
}

/// Starts the most urgent job of the current pipeline version that is due: lowest
/// priority value first, then the oldest, then the lowest id. The job becomes `running` and
/// its attempt count goes up by one.
///
/// # Errors
///
/// Fails if the database fails, or if the claimed job's row is malformed. A malformed job
/// is still claimed, so it cannot block the jobs behind it.
pub fn claim_next(store: &mut Store, now: Timestamp) -> Result<Option<Job>, QueueError> {
    let claimed = store.write(|tx| {
        let sql = format!(
            "UPDATE jobs SET state = 'running', attempts = attempts + 1, updated_at = ?1
             WHERE id = (SELECT id FROM jobs
                         WHERE state = 'queued' AND next_attempt_at <= ?1
                           AND pipeline_version = ?2
                         ORDER BY priority, created_at, id LIMIT 1)
             RETURNING {JOB_COLUMNS}"
        );
        let args = params![now.as_millis(), PIPELINE_VERSION];
        let Some((id, job)) = tx.query_row(&sql, args, read_job).optional()? else {
            return Ok(None);
        };
        if let Err(detail) = &job {
            tx.execute(
                "UPDATE jobs SET state = 'failed', error = ?2, updated_at = ?3
                 WHERE id = ?1 AND state = 'running'",
                params![id.0, format!("malformed job row: {detail}"), now.as_millis()],
            )?;
            requeue_joined_in(tx, id, now)?;
        }
        Ok(Some((id, job)))
    })?;
    claimed.map(|(id, job)| job.map_err(|detail| QueueError::InvalidRow { id, detail })).transpose()
}

/// Marks a running job as reviewed and clears its error.
///
/// # Errors
///
/// [`QueueError::NotRunning`] if the job is not running, [`QueueError::UnknownJob`] if it
/// does not exist, or another error if the database fails.
pub fn complete(store: &mut Store, id: JobId, now: Timestamp) -> Result<(), QueueError> {
    finish_running(
        store,
        id,
        "UPDATE jobs SET state = 'done', error = NULL, updated_at = ?2
         WHERE id = ?1 AND state = 'running'",
        None,
        now,
    )
}

/// Marks a running job as reviewed, as [`complete`] does, and keeps what triage decided
/// about it, as JSON in `triage`.
///
/// # Errors
///
/// As [`complete`].
pub(crate) fn complete_triaged(
    store: &mut Store,
    id: JobId,
    triage: &Triage,
    now: Timestamp,
) -> Result<(), QueueError> {
    // Cannot fail: every field serializes to a string, a number, null or an array.
    let triage = serde_json::to_string(triage).unwrap_or_default();
    finish_running(
        store,
        id,
        "UPDATE jobs SET state = 'done', error = NULL, triage = ?3, updated_at = ?2
         WHERE id = ?1 AND state = 'running'",
        Some(&triage),
        now,
    )
}

/// Whether a run of job `id` has ever ended `done`: every such run keeps its triage.
pub(crate) fn has_ended_done(conn: &Connection, id: JobId) -> rusqlite::Result<bool> {
    conn.query_row("SELECT triage IS NOT NULL FROM jobs WHERE id = ?1", [id.0], |row| row.get(0))
}

/// The bytes per token job `id` planned its calls with the first time, if it has been
/// planned since it was last queued as a new review.
///
/// # Errors
///
/// Fails if the database fails.
pub(crate) fn planned_ratio(store: &Store, id: JobId) -> Result<Option<f64>, StoreError> {
    store.read(|conn| {
        Ok(conn
            .query_row("SELECT token_ratio FROM jobs WHERE id = ?1", [id.0], |row| row.get(0))
            .optional()?
            .flatten())
    })
}

/// Keeps `bytes_per_token` as the ratio job `id` plans with, unless it already has one.
///
/// # Errors
///
/// Fails if the database fails.
pub(crate) fn keep_planned_ratio(
    store: &mut Store,
    id: JobId,
    bytes_per_token: f64,
) -> Result<(), StoreError> {
    store.write(|tx| {
        tx.execute(
            "UPDATE jobs SET token_ratio = ?2 WHERE id = ?1 AND token_ratio IS NULL",
            params![id.0, bytes_per_token],
        )?;
        Ok(())
    })
}

/// Puts a running job back in the queue after a failure that may be temporary. The next
/// attempt waits 5 seconds after the first failure, doubling each time up to 10 minutes.
/// Returns when the next attempt is due.
///
/// # Errors
///
/// [`QueueError::NotRunning`] if the job is not running, [`QueueError::UnknownJob`] if it
/// does not exist, or another error if the database fails.
pub(crate) fn retry_later(
    store: &mut Store,
    id: JobId,
    error: &str,
    now: Timestamp,
) -> Result<Timestamp, QueueError> {
    let outcome = store.write(|tx| {
        let attempts: Option<u32> = tx
            .query_row(
                "SELECT attempts FROM jobs WHERE id = ?1 AND state = 'running'",
                [id.0],
                |row| row.get(0),
            )
            .optional()?;
        match attempts {
            Some(attempts) => Ok(Ok(retry_in(tx, id, attempts, error, now)?)),
            None => Ok(Err(current_state(tx, id)?)),
        }
    })?;
    outcome.map_err(|state| not_running(id, state.as_deref()))
}

/// As [`retry_later`], after the model server was reached and failed the job, which counts:
/// the [`MAX_MODEL_FAILURES`]th such failure marks the job as failed for good, as [`fail`]
/// does, and returns `None`.
///
/// # Errors
///
/// As [`retry_later`].
pub(crate) fn retry_model_failure(
    store: &mut Store,
    id: JobId,
    error: &str,
    now: Timestamp,
) -> Result<Option<Timestamp>, QueueError> {
    let outcome = store.write(|tx| {
        let counted: Option<(u32, u32)> = tx
            .query_row(
                "UPDATE jobs SET model_failures = model_failures + 1
                 WHERE id = ?1 AND state = 'running' RETURNING attempts, model_failures",
                [id.0],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?;
        match counted {
            None => Ok(Err(current_state(tx, id)?)),
            Some((_, failures)) if failures >= MAX_MODEL_FAILURES => {
                fail_in(tx, id, error, now)?;
                Ok(Ok(None))
            }
            Some((attempts, _)) => Ok(Ok(Some(retry_in(tx, id, attempts, error, now)?))),
        }
    })?;
    outcome.map_err(|state| not_running(id, state.as_deref()))
}

/// Queues the running job `id` again for after the wait its `attempts` call for, which it
/// returns the end of.
fn retry_in(
    tx: &Connection,
    id: JobId,
    attempts: u32,
    error: &str,
    now: Timestamp,
) -> rusqlite::Result<Timestamp> {
    let next_attempt_at = now.saturating_add(retry_delay(attempts));
    tx.execute(
        "UPDATE jobs SET state = 'queued', next_attempt_at = ?2, error = ?3, updated_at = ?4
         WHERE id = ?1 AND state = 'running'",
        params![id.0, next_attempt_at.as_millis(), error, now.as_millis()],
    )?;
    Ok(next_attempt_at)
}

/// Puts a running job back in the queue unrun, as if it had never been claimed: its attempt
/// is not counted, and it is due at once.
///
/// # Errors
///
/// [`QueueError::NotRunning`] if the job is not running, [`QueueError::UnknownJob`] if it
/// does not exist, or another error if the database fails.
pub(crate) fn release(store: &mut Store, id: JobId, now: Timestamp) -> Result<(), QueueError> {
    finish_running(
        store,
        id,
        "UPDATE jobs SET state = 'queued', attempts = max(attempts - 1, 0), updated_at = ?2
         WHERE id = ?1 AND state = 'running'",
        None,
        now,
    )
}

/// Cancels a running job, recording why.
///
/// # Errors
///
/// [`QueueError::NotRunning`] if the job is not running, [`QueueError::UnknownJob`] if it
/// does not exist, or another error if the database fails.
pub(crate) fn cancel(
    store: &mut Store,
    id: JobId,
    reason: &str,
    now: Timestamp,
) -> Result<(), QueueError> {
    finish_running(
        store,
        id,
        "UPDATE jobs SET state = 'cancelled', error = ?3, updated_at = ?2
         WHERE id = ?1 AND state = 'running'",
        Some(reason),
        now,
    )
}

/// Marks a running job as failed for good, recording why. The commit jobs a failed range
/// joined go back in the queue, each to be reviewed on its own.
///
/// # Errors
///
/// [`QueueError::NotRunning`] if the job is not running, [`QueueError::UnknownJob`] if it
/// does not exist, or another error if the database fails.
pub fn fail(store: &mut Store, id: JobId, error: &str, now: Timestamp) -> Result<(), QueueError> {
    let refused = store.write(|tx| {
        if fail_in(tx, id, error, now)? {
            // Only a job the model server failed for good keeps its count.
            tx.execute("UPDATE jobs SET model_failures = 0 WHERE id = ?1", [id.0])?;
            Ok(None)
        } else {
            Ok(Some(current_state(tx, id)?))
        }
    })?;
    match refused {
        None => Ok(()),
        Some(state) => Err(not_running(id, state.as_deref())),
    }
}

/// Fails job `id` as [`fail`] does, and says whether it was running, as it must be.
fn fail_in(tx: &Connection, id: JobId, error: &str, now: Timestamp) -> rusqlite::Result<bool> {
    let changed = tx.execute(
        "UPDATE jobs SET state = 'failed', error = ?3, updated_at = ?2
         WHERE id = ?1 AND state = 'running'",
        params![id.0, now.as_millis(), error],
    )?;
    if changed == 0 {
        return Ok(false);
    }
    tx.execute("UPDATE jobs SET failed_range = joined_into WHERE joined_into = ?1", [id.0])?;
    requeue_joined_in(tx, id, now)?;
    Ok(true)
}

/// Puts the commits that failed for good because a hosted model refused each try, as it does at a
/// usage limit, back in the queue, unless they were reviewed since. Run once a hosted model has
/// answered. Each gets one try, at most [`MAX_CATCH_UPS`] times.
///
/// # Errors
///
/// Fails if the database fails.
pub(crate) fn requeue_refused_commits(store: &mut Store, now: Timestamp) -> Result<(), QueueError> {
    let sql = format!(
        "UPDATE jobs SET state = 'queued', error = NULL, next_attempt_at = ?1, updated_at = ?1
         WHERE state = 'failed' AND target_kind = 'commit' AND pipeline_version = ?2
           AND model_failures >= ?3 AND model_failures < ?4
           AND EXISTS (SELECT 1 FROM model_calls WHERE job_id = jobs.id AND stage = ?5
                                                   AND outcome = 'failed')
           AND NOT {}",
        reviewed_since("jobs", "jobs")
    );
    let last = MAX_MODEL_FAILURES + MAX_CATCH_UPS;
    let stage = Pass::Hosted.as_str();
    Ok(store.write(|tx| {
        tx.execute(
            &sql,
            params![now.as_millis(), PIPELINE_VERSION, MAX_MODEL_FAILURES, last, stage],
        )?;
        Ok(())
    })?)
}

/// Moves every queued or running job of an older [`PIPELINE_VERSION`] to the current one,
/// in one transaction, so the current pipeline reviews it. When a job of the current version
/// for the same target already exists, the old job is cancelled instead. The commit jobs an
/// upgraded range joined move with it, so that a range that fails puts them back in the
/// queue at the current version; those a cancelled range joined go back in the queue at the
/// current version, because no range will review them; one whose commit has a current job
/// instead leaves the range, staying cancelled. Run when the engine starts, before
/// [`requeue_interrupted`].
///
/// # Errors
///
/// Fails if the database fails.
pub(crate) fn upgrade_old_jobs(store: &mut Store, now: Timestamp) -> Result<(), QueueError> {
    Ok(store.write(|tx| {
        let old = tx
            .prepare(
                "SELECT id, repo_id, target_kind, target FROM jobs
                 WHERE pipeline_version < ?1 AND state IN ('queued', 'running')
                 ORDER BY pipeline_version DESC, id",
            )?
            .query_map([PIPELINE_VERSION], old_job)?
            .collect::<rusqlite::Result<Vec<OldJob>>>()?;
        let reason = format!(
            "cancelled because a job of pipeline version {PIPELINE_VERSION} reviews the same target"
        );
        let mut joined_by = tx.prepare(
            "SELECT id, repo_id, target_kind, target FROM jobs
             WHERE joined_into = ?1 AND pipeline_version < ?2",
        )?;
        for job in old {
            let cancelled = has_current_job(tx, &job)?;
            if cancelled {
                tx.execute(
                    "UPDATE jobs SET state = 'cancelled', error = ?2, updated_at = ?3 WHERE id = ?1",
                    params![job.id, reason, now.as_millis()],
                )?;
            } else {
                upgrade(tx, job.id, now)?;
            }
            let joined = joined_by
                .query_map(params![job.id, PIPELINE_VERSION], old_job)?
                .collect::<rusqlite::Result<Vec<OldJob>>>()?;
            for commit in joined {
                if has_current_job(tx, &commit)? {
                    tx.execute(
                        "UPDATE jobs SET joined_into = NULL, error = ?2, updated_at = ?3
                         WHERE id = ?1",
                        params![commit.id, reason, now.as_millis()],
                    )?;
                } else if cancelled {
                    tx.execute(
                        "UPDATE jobs SET pipeline_version = ?2, state = 'queued', joined_into = NULL,
                                         error = NULL, next_attempt_at = ?3, updated_at = ?3
                         WHERE id = ?1",
                        params![commit.id, PIPELINE_VERSION, now.as_millis()],
                    )?;
                } else {
                    upgrade(tx, commit.id, now)?;
                }
            }
        }
        Ok(())
    })?)
}

/// A job of an older pipeline version, as [`upgrade_old_jobs`] reads it.
struct OldJob {
    id: i64,
    repo: i64,
    kind: String,
    target: String,
}

fn old_job(row: &rusqlite::Row<'_>) -> rusqlite::Result<OldJob> {
    Ok(OldJob { id: row.get(0)?, repo: row.get(1)?, kind: row.get(2)?, target: row.get(3)? })
}

fn has_current_job(tx: &Connection, job: &OldJob) -> rusqlite::Result<bool> {
    tx.query_row(
        "SELECT EXISTS (SELECT 1 FROM jobs WHERE repo_id = ?1 AND target_kind = ?2
                                             AND target = ?3 AND pipeline_version = ?4)",
        params![job.repo, job.kind, job.target, PIPELINE_VERSION],
        |row| row.get(0),
    )
}

fn upgrade(tx: &Connection, id: i64, now: Timestamp) -> rusqlite::Result<usize> {
    tx.execute(
        "UPDATE jobs SET pipeline_version = ?2, updated_at = ?3 WHERE id = ?1",
        params![id, PIPELINE_VERSION, now.as_millis()],
    )
}

/// Puts every running job back in the queue. Run when the engine starts, because a job
/// still running then was left behind by an engine that stopped mid-review. A job
/// interrupted once is due at once, so a stopped review resumes on the next start. A job
/// claimed `n` times waits the backoff [`retry_later`] gives after `n - 1` attempts, so a
/// job that keeps crashing the engine is retried ever more slowly. Returns how many jobs it
/// moved.
///
/// # Errors
///
/// Fails if the database fails.
pub(crate) fn requeue_interrupted(store: &mut Store, now: Timestamp) -> Result<usize, QueueError> {
    Ok(store.write(|tx| {
        let interrupted = tx
            .prepare("SELECT id, attempts FROM jobs WHERE state = 'running'")?
            .query_map([], |row| Ok((row.get::<_, i64>(0)?, row.get::<_, i64>(1)?)))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        for &(id, attempts) in &interrupted {
            // A malformed count gets the longest delay rather than stopping the engine start.
            let delay = interrupted_delay(u32::try_from(attempts).unwrap_or(u32::MAX));
            tx.execute(
                "UPDATE jobs SET state = 'queued', next_attempt_at = ?2, updated_at = ?3
                 WHERE id = ?1 AND state = 'running'",
                params![id, now.saturating_add(delay).as_millis(), now.as_millis()],
            )?;
        }
        Ok(interrupted.len())
    })?)
}

/// The job with this id, if there is one.
///
/// # Errors
///
/// Fails if the database fails or the job's row is malformed.
pub(crate) fn get(store: &Store, id: JobId) -> Result<Option<Job>, QueueError> {
    let found = store.read(|conn| {
        let sql = format!("SELECT {JOB_COLUMNS} FROM jobs WHERE id = ?1");
        Ok(conn.query_row(&sql, [id.0], read_job).optional()?)
    })?;
    found.map(|(id, job)| job.map_err(|detail| QueueError::InvalidRow { id, detail })).transpose()
}

/// The job that reviews `target` in `repo` under the current pipeline version, if
/// there is one. Changes nothing.
///
/// # Errors
///
/// Fails if the database fails or the job's row is malformed.
pub fn find_job(store: &Store, repo: RepoId, target: &Target) -> Result<Option<Job>, QueueError> {
    let found = store.read(|conn| {
        let sql = format!(
            "SELECT {JOB_COLUMNS} FROM jobs
             WHERE repo_id = ?1 AND target_kind = ?2 AND target = ?3 AND pipeline_version = ?4"
        );
        let args = params![repo.0, target.kind(), target.encode(), PIPELINE_VERSION];
        Ok(conn.query_row(&sql, args, read_job).optional()?)
    })?;
    found.map(|(id, job)| job.map_err(|detail| QueueError::InvalidRow { id, detail })).transpose()
}

/// The job that reviews `target` in `repo` under the current pipeline version, if
/// there is one: the target's own job, or, for a commit joined into a range, the range's
/// job. Changes nothing.
///
/// # Errors
///
/// Fails if the database fails or the job's row is malformed.
pub fn find_review(
    store: &Store,
    repo: RepoId,
    target: &Target,
) -> Result<Option<Job>, QueueError> {
    let found = store.read(|conn| {
        let sql = format!(
            "SELECT {JOB_COLUMNS} FROM jobs
             WHERE id = (SELECT coalesce(joined_into, id) FROM jobs
                         WHERE repo_id = ?1 AND target_kind = ?2 AND target = ?3
                           AND pipeline_version = ?4)"
        );
        let args = params![repo.0, target.kind(), target.encode(), PIPELINE_VERSION];
        Ok(conn.query_row(&sql, args, read_job).optional()?)
    })?;
    found.map(|(id, job)| job.map_err(|detail| QueueError::InvalidRow { id, detail })).transpose()
}

/// What job `id` cost, as recorded, if there is such a job. Changes nothing.
///
/// # Errors
///
/// Fails if the database fails.
pub fn cost(store: &Store, id: JobId) -> Result<Option<JobCost>, QueueError> {
    Ok(store.read(|conn| {
        Ok(conn
            .query_row(
                "SELECT updated_at - created_at,
                        (SELECT count(*) FROM model_calls WHERE job_id = jobs.id)
                 FROM jobs WHERE id = ?1",
                [id.0],
                |row| {
                    let took_ms = u64::try_from(row.get::<_, i64>(0)?).unwrap_or(0);
                    Ok(JobCost { took: Duration::from_millis(took_ms), calls: row.get(1)? })
                },
            )
            .optional()?)
    })?)
}

/// SQL for whether what job `job` reviews was reviewed since job `failed` failed: by a job for
/// the same target, of any pipeline version, or by the range that job was joined into.
fn reviewed_since(job: &str, failed: &str) -> String {
    format!(
        "EXISTS (SELECT 1 FROM jobs AS own LEFT JOIN jobs AS joined ON joined.id = own.joined_into
                 WHERE own.repo_id = {job}.repo_id AND own.target_kind = {job}.target_kind
                   AND own.target = {job}.target
                   AND ((own.state = 'done' AND own.updated_at >= {failed}.updated_at)
                        OR (joined.state = 'done' AND joined.updated_at >= {failed}.updated_at)))"
    )
}

/// SQL for whether job `jobs` failed for good and was not made up for since: neither its own
/// target was reviewed, nor every commit it gave back when it failed, if it is a range that
/// joined some.
fn failed_and_not_reviewed_since() -> String {
    let itself = reviewed_since("jobs", "jobs");
    let commit = reviewed_since("given_back", "jobs");
    format!(
        "(jobs.state = 'failed' AND NOT {itself}
          AND (NOT EXISTS (SELECT 1 FROM jobs AS given_back WHERE given_back.failed_range = jobs.id)
               OR EXISTS (SELECT 1 FROM jobs AS given_back
                          WHERE given_back.failed_range = jobs.id AND NOT {commit})))"
    )
}

/// How many jobs are queued, running, and failed and not reviewed since, across all
/// repositories.
///
/// # Errors
///
/// Fails if the database fails.
pub fn counts(store: &Store) -> Result<JobCounts, QueueError> {
    Ok(store.read(|conn| {
        let sql = format!(
            "SELECT count(*) FILTER (WHERE state = 'queued'),
                    count(*) FILTER (WHERE state = 'queued' AND error IS NOT NULL),
                    count(*) FILTER (WHERE state = 'running'),
                    count(*) FILTER (WHERE {})
             FROM jobs",
            failed_and_not_reviewed_since()
        );
        Ok(conn.query_row(&sql, [], |row| {
            Ok(JobCounts {
                queued: row.get(0)?,
                retrying: row.get(1)?,
                running: row.get(2)?,
                failed: row.get(3)?,
            })
        })?)
    })?)
}

/// The [`last_problem`], if no review has finished since: Archer reviews nothing now, as when a
/// hosted model's usage limit is reached.
///
/// # Errors
///
/// As [`last_problem`].
pub fn problem_since_last_review(store: &Store) -> Result<Option<Problem>, QueueError> {
    let Some(problem) = last_problem(store)? else { return Ok(None) };
    let reviewed_since = store.read(|conn| {
        let sql = "SELECT EXISTS (SELECT 1 FROM jobs WHERE state = 'done' AND updated_at > ?1)";
        Ok(conn.query_row(sql, [problem.at.as_millis()], |row| row.get(0))?)
    })?;
    Ok(if reviewed_since { None } else { Some(problem) })
}

/// The most recent failure of a job that is not reviewed since: one that failed for good, or
/// that is tried again.
///
/// # Errors
///
/// Fails if the database fails or the job's row is malformed.
pub fn last_problem(store: &Store) -> Result<Option<Problem>, QueueError> {
    let found = store.read(|conn| {
        let sql = format!(
            "SELECT {JOB_COLUMNS}, next_attempt_at, updated_at FROM jobs
             WHERE {} OR (state IN ('queued', 'running') AND error IS NOT NULL)
             ORDER BY updated_at DESC, id DESC LIMIT 1",
            failed_and_not_reviewed_since()
        );
        let read = |row: &Row<'_>| {
            Ok((read_job(row)?, row.get("next_attempt_at")?, row.get("updated_at")?))
        };
        Ok(conn.query_row(&sql, [], read).optional()?)
    })?;
    let Some(((id, job), next_attempt_at, at)) = found else {
        return Ok(None);
    };
    let job = job.map_err(|detail| QueueError::InvalidRow { id, detail })?;
    let next = match job.state {
        JobState::Queued => NextTry::At(Timestamp::from_millis(next_attempt_at)),
        JobState::Running => NextTry::Now,
        JobState::Failed | JobState::Done | JobState::Cancelled => NextTry::Never,
    };
    Ok(Some(Problem {
        target: job.target,
        worktree: job.worktree,
        at: Timestamp::from_millis(at),
        error: job.error,
        next,
    }))
}

fn interrupted_delay(attempts: u32) -> Duration {
    match attempts {
        0 | 1 => Duration::ZERO,
        attempts => retry_delay(attempts - 1),
    }
}

fn retry_delay(attempts: u32) -> Duration {
    let doublings = attempts.saturating_sub(1);
    FIRST_RETRY_DELAY.saturating_mul(2_u32.saturating_pow(doublings)).min(MAX_RETRY_DELAY)
}

/// Runs `sql`, a guarded `UPDATE` of one running job taking the id as `?1`, `now` as `?2`
/// and `error` as `?3` when given.
/// Runs `sql`, which moves the running job `id` on, with `id` as `?1`, `now` as `?2` and
/// `text`, if any, as `?3`.
fn finish_running(
    store: &mut Store,
    id: JobId,
    sql: &str,
    text: Option<&str>,
    now: Timestamp,
) -> Result<(), QueueError> {
    let refused = store.write(|tx| {
        let changed = match text {
            Some(text) => tx.execute(sql, params![id.0, now.as_millis(), text])?,
            None => tx.execute(sql, params![id.0, now.as_millis()])?,
        };
        if changed == 0 { Ok(Some(current_state(tx, id)?)) } else { Ok(None) }
    })?;
    match refused {
        None => Ok(()),
        Some(state) => Err(not_running(id, state.as_deref())),
    }
}

fn current_state(conn: &Connection, id: JobId) -> rusqlite::Result<Option<String>> {
    conn.query_row("SELECT state FROM jobs WHERE id = ?1", [id.0], |row| row.get(0)).optional()
}

fn not_running(id: JobId, state: Option<&str>) -> QueueError {
    match state {
        None => QueueError::UnknownJob { id },
        Some(state) => match state.parse::<JobState>() {
            Ok(state) => QueueError::NotRunning { id, state },
            Err(error) => QueueError::InvalidRow { id, detail: error.to_string() },
        },
    }
}

fn utf8(path: &Path) -> Result<&str, QueueError> {
    path.to_str().ok_or_else(|| QueueError::NonUtf8Path { path: path.to_path_buf() })
}

/// Reads a row selected as [`JOB_COLUMNS`]. The id is always readable; any other value
/// that is malformed is described in the inner error, with control characters escaped.
fn read_job(row: &Row<'_>) -> rusqlite::Result<(JobId, Result<Job, String>)> {
    let id = JobId(row.get("id")?);
    Ok((id, parse_job(id, row).map_err(|detail| escape::for_display(&detail).into_owned())))
}

fn parse_job(id: JobId, row: &Row<'_>) -> Result<Job, String> {
    let kind: String = column(row, "target_kind")?;
    let target: String = column(row, "target")?;
    let priority: i64 = column(row, "priority")?;
    let state: String = column(row, "state")?;
    let agent: Option<String> = column(row, "agent")?;
    Ok(Job {
        id,
        repo: RepoId(column(row, "repo_id")?),
        worktree: PathBuf::from(column::<String>(row, "worktree")?),
        target: Target::decode(&kind, &target)?,
        priority: Priority::from_value(priority)
            .ok_or_else(|| format!("unknown priority {priority}"))?,
        state: state.parse::<JobState>().map_err(|e| e.to_string())?,
        attempts: column(row, "attempts")?,
        agent: agent.map(|agent| agent.parse::<Agent>()).transpose().map_err(|e| e.to_string())?,
        session: column(row, "session")?,
        transcript: column::<Option<String>>(row, "transcript")?.map(PathBuf::from),
        error: column(row, "error")?,
    })
}

fn column<T: FromSql>(row: &Row<'_>, name: &str) -> Result<T, String> {
    row.get(name).map_err(|e| format!("column `{name}`: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    const T0: Timestamp = Timestamp::from_millis(1_000_000);

    fn at(offset_ms: i64) -> Timestamp {
        Timestamp::from_millis(T0.as_millis() + offset_ms)
    }

    fn commit(c: char) -> CommitId {
        c.to_string().repeat(40).parse().unwrap()
    }

    fn snapshot(base: Option<char>, tree: char) -> Target {
        Target::Snapshot(Snapshot {
            base: base.map(commit),
            tree: tree.to_string().repeat(40).parse().unwrap(),
        })
    }

    fn cancel_queued_commits(
        store: &mut Store,
        repo: RepoId,
        commits: &[CommitId],
        now: Timestamp,
    ) -> Result<Vec<(JobId, CommitId)>, StoreError> {
        let cancelled = store.write(|tx| Ok(cancel_queued_commits_in(tx, repo, commits, now)?))?;
        Ok(cancelled.into_iter().map(|cancelled| (cancelled.id, cancelled.commit)).collect())
    }

    fn setup() -> (Store, RepoId) {
        let mut store = Store::open_in_memory().unwrap();
        let repo = register_repo(&mut store, Path::new("/src/shop/.git"), T0).unwrap();
        (store, repo)
    }

    fn new_job(repo: RepoId, target: Target) -> NewJob {
        NewJob {
            repo,
            worktree: PathBuf::from("/src/shop"),
            target,
            priority: Priority::UserCommit,
            agent: None,
            session: None,
            transcript: None,
            requested: Request::Event,
        }
    }

    fn id_of(enqueued: Enqueued) -> JobId {
        match enqueued {
            Enqueued::New(id)
            | Enqueued::Requeued(id)
            | Enqueued::Merged(id)
            | Enqueued::Unchanged(id)
            | Enqueued::AlreadyDone(id) => id,
        }
    }

    fn job(store: &Store, id: JobId) -> Job {
        get(store, id).unwrap().unwrap()
    }

    fn job_state(store: &Store, id: JobId) -> JobState {
        job(store, id).state
    }

    fn run_to_failure(store: &mut Store, job: &NewJob) -> JobId {
        let id = id_of(enqueue(store, job, T0).unwrap());
        assert_eq!(claim_next(store, T0).unwrap().unwrap().id, id);
        fail(store, id, "commit no longer exists", T0).unwrap();
        id
    }

    fn run_to_done(store: &mut Store, job: &NewJob) -> JobId {
        let id = id_of(enqueue(store, job, T0).unwrap());
        assert_eq!(claim_next(store, T0).unwrap().unwrap().id, id);
        complete(store, id, T0).unwrap();
        id
    }

    #[test]
    fn job_states_are_stored_as_the_check_constraint_spells_them() {
        assert_eq!(
            JobState::ALL.map(JobState::as_str),
            ["queued", "running", "done", "failed", "cancelled"]
        );
    }

    #[test]
    fn a_target_shows_short_commit_ids() {
        assert_eq!(Target::Commit(commit('a')).short(), "aaaaaaa");
        assert_eq!(
            Target::Range { base: commit('a'), head: commit('b') }.short(),
            "aaaaaaa..bbbbbbb"
        );
        assert_eq!(snapshot(Some('c'), 'd').short(), "uncommitted changes on ccccccc");
        assert_eq!(snapshot(None, 'd').short(), "uncommitted changes");
    }

    #[test]
    fn register_repo_is_idempotent() {
        let mut store = Store::open_in_memory().unwrap();

        let first = register_repo(&mut store, Path::new("/src/shop/.git"), T0).unwrap();
        let again = register_repo(&mut store, Path::new("/src/shop/.git"), at(5)).unwrap();
        let other = register_repo(&mut store, Path::new("/src/blog/.git"), T0).unwrap();

        assert_eq!(first, again);
        assert_ne!(first, other);
    }

    #[test]
    fn find_repo_finds_a_registered_repo() {
        let (store, repo) = setup();

        assert_eq!(find_repo(&store, Path::new("/src/shop/.git")).unwrap(), Some(repo));
    }

    #[test]
    fn find_repo_never_registers_an_unknown_repo() {
        let (mut store, _) = setup();

        assert_eq!(find_repo(&store, Path::new("/src/blog/.git")).unwrap(), None);
        assert_eq!(find_repo(&store, Path::new("/src/blog/.git")).unwrap(), None);
        let blog = register_repo(&mut store, Path::new("/src/blog/.git"), T0).unwrap();
        assert_eq!(find_repo(&store, Path::new("/src/blog/.git")).unwrap(), Some(blog));
    }

    #[test]
    fn enqueue_gives_new_then_merged_then_already_done() {
        let (mut store, repo) = setup();
        let job = new_job(repo, Target::Commit(commit('a')));

        let Enqueued::New(id) = enqueue(&mut store, &job, T0).unwrap() else {
            panic!("expected a new job");
        };
        assert_eq!(enqueue(&mut store, &job, at(1)).unwrap(), Enqueued::Merged(id));
        claim_next(&mut store, at(2)).unwrap().unwrap();
        assert_eq!(enqueue(&mut store, &job, at(2)).unwrap(), Enqueued::Merged(id));
        assert_eq!(job_state(&store, id), JobState::Running);
        complete(&mut store, id, at(3)).unwrap();
        assert_eq!(enqueue(&mut store, &job, at(4)).unwrap(), Enqueued::AlreadyDone(id));
        assert_eq!(job_state(&store, id), JobState::Done);
    }

    #[test]
    fn merging_keeps_the_more_urgent_priority() {
        let (mut store, repo) = setup();
        let mut job = new_job(repo, Target::Commit(commit('a')));
        let id = id_of(enqueue(&mut store, &job, T0).unwrap());

        job.priority = Priority::AgentCommit;
        enqueue(&mut store, &job, T0).unwrap();
        assert_eq!(self::job(&store, id).priority, Priority::AgentCommit);

        job.priority = Priority::Uncommitted;
        enqueue(&mut store, &job, T0).unwrap();
        assert_eq!(self::job(&store, id).priority, Priority::AgentCommit);
    }

    #[test]
    fn merging_fills_agent_and_session_only_while_empty() {
        let (mut store, repo) = setup();
        let mut job = new_job(repo, Target::Commit(commit('a')));
        let id = id_of(enqueue(&mut store, &job, T0).unwrap());
        assert_eq!((self::job(&store, id).agent, self::job(&store, id).session), (None, None));

        job.agent = Some(Agent::Claude);
        job.session = Some("s1".to_owned());
        enqueue(&mut store, &job, T0).unwrap();
        let merged = self::job(&store, id);
        assert_eq!(merged.agent, Some(Agent::Claude));
        assert_eq!(merged.session.as_deref(), Some("s1"));

        job.agent = Some(Agent::Codex);
        job.session = Some("s2".to_owned());
        enqueue(&mut store, &job, T0).unwrap();
        let kept = self::job(&store, id);
        assert_eq!(kept.agent, Some(Agent::Claude));
        assert_eq!(kept.session.as_deref(), Some("s1"));
    }

    #[test]
    fn merging_never_pairs_one_agent_with_another_agents_session() {
        let (mut store, repo) = setup();
        let mut job = new_job(repo, Target::Commit(commit('a')));
        job.agent = Some(Agent::Claude);
        let id = id_of(enqueue(&mut store, &job, T0).unwrap());

        job.agent = Some(Agent::Codex);
        job.session = Some("s2".to_owned());
        enqueue(&mut store, &job, T0).unwrap();
        let kept = self::job(&store, id);
        assert_eq!((kept.agent, kept.session), (Some(Agent::Claude), None));

        job.agent = Some(Agent::Claude);
        job.session = Some("s1".to_owned());
        enqueue(&mut store, &job, T0).unwrap();
        let filled = self::job(&store, id);
        assert_eq!((filled.agent, filled.session.as_deref()), (Some(Agent::Claude), Some("s1")));
    }

    #[test]
    fn a_session_reporting_a_new_transcript_path_replaces_the_one_it_reported_before() {
        let (mut store, repo) = setup();
        let mut job = new_job(repo, Target::Commit(commit('a')));
        let id = id_of(enqueue(&mut store, &job, T0).unwrap());
        assert_eq!(self::job(&store, id).transcript, None);

        job.agent = Some(Agent::Claude);
        job.session = Some("s1".to_owned());
        job.transcript = Some(PathBuf::from("/home/ana/.claude/s1.jsonl"));
        enqueue(&mut store, &job, T0).unwrap();
        let filled = self::job(&store, id).transcript;
        assert_eq!(filled.as_deref(), Some(Path::new("/home/ana/.claude/s1.jsonl")));

        job.transcript = None;
        enqueue(&mut store, &job, T0).unwrap();
        assert_eq!(self::job(&store, id).transcript, filled);
        job.transcript = Some(PathBuf::from("/home/ana/moved/s1.jsonl"));
        enqueue(&mut store, &job, T0).unwrap();
        assert_eq!(self::job(&store, id).transcript, job.transcript);
    }

    #[test]
    fn a_commits_own_report_replaces_the_transcript_its_session_reported_before() {
        let (mut store, repo) = setup();
        enqueue(&mut store, &agent_commit(repo, 'a'), T0).unwrap();
        let id = id_of(enqueue(&mut store, &commit_in_claude(repo, 'b'), T0).unwrap());
        let moved = Some(PathBuf::from("/home/ana/moved/s1.jsonl"));

        let report = NewJob { transcript: moved.clone(), ..agent_commit(repo, 'b') };
        enqueue(&mut store, &report, at(1)).unwrap();

        assert_eq!(job(&store, id).transcript, moved);
    }

    #[test]
    fn a_rebased_commit_keeps_the_agent_session_transcript_and_priority_it_had() {
        let (mut store, repo) = setup();
        let yours = new_job(repo, Target::Commit(commit('a')));
        for job in [&yours, &agent_commit(repo, 'b')] {
            enqueue(&mut store, job, T0).unwrap();
        }
        let rewrites = [(commit('a'), commit('c')), (commit('b'), commit('d'))];

        let replaced =
            replace_queued_commits(&mut store, repo, Path::new("/src/shop"), &rewrites, at(1))
                .unwrap();

        let [(yours, _), (claudes, _)] = replaced.queued[..] else {
            panic!("expected two new jobs, got {:?}", replaced.queued);
        };
        let claimed = [(); 2].map(|()| claim_next(&mut store, at(1)).unwrap().unwrap());
        assert_eq!(claimed.each_ref().map(|job| job.id), [claudes, yours], "neither waits");
        let [claudes, yours] = claimed;
        assert!(claudes.is_from_session(Agent::Claude, "s1"), "{claudes:?}");
        assert_eq!(claudes.transcript, agent_commit(repo, 'b').transcript);
        assert_eq!(claudes.priority, Priority::AgentCommit);
        assert_eq!((yours.agent, yours.session, yours.transcript), (None, None, None));
        assert_eq!(yours.priority, Priority::UserCommit);
    }

    #[test]
    fn claudes_amend_of_your_queued_commit_still_waits_for_its_transcript() {
        let (mut store, repo) = setup();
        enqueue(&mut store, &new_job(repo, Target::Commit(commit('a'))), T0).unwrap();
        enqueue(&mut store, &commit_in_claude(repo, 'b'), T0).unwrap();

        let amend = [(commit('a'), commit('b'))];
        replace_queued_commits(&mut store, repo, Path::new("/src/shop"), &amend, at(1)).unwrap();

        assert_eq!(claim_next(&mut store, at(1)).unwrap(), None);
    }

    #[test]
    fn an_agents_commits_without_a_session_are_never_joined() {
        let (mut store, repo) = setup();
        for c in ['a', 'b'] {
            let job = NewJob { session: None, ..commit_in_claude(repo, c) };
            enqueue(&mut store, &job, T0).unwrap();
        }
        let due = at(millis(TRANSCRIPT_WAIT));

        let claimed = claim_next(&mut store, due).unwrap().unwrap();

        assert_eq!(joinable_commits(&store, &claimed, due).unwrap(), []);
    }

    #[test]
    fn merging_never_pairs_a_session_with_another_sessions_transcript() {
        let (mut store, repo) = setup();
        let mut job = new_job(repo, Target::Commit(commit('a')));
        job.agent = Some(Agent::Claude);
        job.session = Some("s1".to_owned());
        let id = id_of(enqueue(&mut store, &job, T0).unwrap());

        job.session = Some("s2".to_owned());
        job.transcript = Some(PathBuf::from("/home/ana/.claude/s2.jsonl"));
        enqueue(&mut store, &job, T0).unwrap();
        assert_eq!(self::job(&store, id).transcript, None);

        job.agent = Some(Agent::Codex);
        job.session = Some("s1".to_owned());
        enqueue(&mut store, &job, T0).unwrap();
        assert_eq!(self::job(&store, id).transcript, None);

        job.agent = Some(Agent::Claude);
        job.transcript = Some(PathBuf::from("/home/ana/.claude/s1.jsonl"));
        enqueue(&mut store, &job, T0).unwrap();
        let filled = self::job(&store, id);
        assert_eq!(
            (filled.session.as_deref(), filled.transcript.as_deref()),
            (Some("s1"), Some(Path::new("/home/ana/.claude/s1.jsonl")))
        );
    }

    /// A commit as git's hook reports it from a command Claude Code runs.
    fn commit_in_claude(repo: RepoId, c: char) -> NewJob {
        NewJob { transcript: None, ..agent_commit(repo, c) }
    }

    fn millis(duration: Duration) -> i64 {
        i64::try_from(duration.as_millis()).unwrap()
    }

    #[test]
    fn a_claude_commit_waits_for_its_transcript_but_no_longer_than_the_limit() {
        let limit = millis(TRANSCRIPT_WAIT);
        let (mut store, repo) = setup();
        enqueue(&mut store, &commit_in_claude(repo, 'a'), T0).unwrap();
        enqueue(&mut store, &commit_in_claude(repo, 'a'), at(5)).unwrap();

        assert_eq!(claim_next(&mut store, at(limit - 1)).unwrap(), None);
        assert_eq!(claim_next(&mut store, at(limit)).unwrap().unwrap().transcript, None);
    }

    #[test]
    fn a_waiting_claude_commit_is_due_at_once_when_it_is_reported_or_asked_for() {
        let (_, repo) = setup();
        let waiting = commit_in_claude(repo, 'a');
        let report = agent_commit(repo, 'a');
        let requested = Request::Review { force: false };
        let asked = NewJob { requested, ..new_job(repo, waiting.target.clone()) };
        for (first, second) in [
            (waiting.clone(), &report),
            (NewJob { session: None, ..waiting.clone() }, &report),
            (waiting, &asked),
        ] {
            let (mut store, _) = setup();
            let id = id_of(enqueue(&mut store, &first, T0).unwrap());

            assert_eq!(enqueue(&mut store, second, at(1)).unwrap(), Enqueued::Merged(id));

            let claimed = claim_next(&mut store, at(1)).unwrap().unwrap();
            assert_eq!((claimed.id, &claimed.transcript), (id, &second.transcript));
        }
    }

    #[test]
    fn only_a_claude_commit_waits_for_a_transcript() {
        let (mut store, repo) = setup();
        let claude = commit_in_claude(repo, 'a');
        for job in [
            new_job(repo, Target::Commit(commit('b'))),
            NewJob { agent: Some(Agent::Codex), ..commit_in_claude(repo, 'c') },
            NewJob { requested: Request::Review { force: false }, ..commit_in_claude(repo, 'd') },
            NewJob { target: snapshot(Some('a'), 'e'), ..claude },
        ] {
            let id = id_of(enqueue(&mut store, &job, T0).unwrap());
            assert_eq!(claim_next(&mut store, T0).unwrap().unwrap().id, id);
        }
    }

    #[test]
    fn a_later_commit_of_a_session_takes_its_transcript_and_does_not_wait() {
        let (mut store, repo) = setup();
        run_to_done(&mut store, &agent_commit(repo, 'a'));
        let other = NewJob { session: Some("s2".to_owned()), ..commit_in_claude(repo, 'c') };

        enqueue(&mut store, &other, T0).unwrap();
        let later = id_of(enqueue(&mut store, &commit_in_claude(repo, 'b'), T0).unwrap());

        let claimed = claim_next(&mut store, T0).unwrap().unwrap();
        assert_eq!((claimed.id, claimed.transcript), (later, agent_commit(repo, 'a').transcript));
        assert_eq!(claim_next(&mut store, T0).unwrap(), None, "the other session's still waits");
    }

    #[test]
    fn a_shared_transcript_reaches_the_sessions_unfinished_jobs_and_keeps_a_retrys_backoff() {
        let (mut store, repo) = setup();
        let ids = ['a', 'b', 'c']
            .map(|c| id_of(enqueue(&mut store, &commit_in_claude(repo, c), T0).unwrap()));
        let [retrying, running, waiting] = ids;
        let expired = at(millis(TRANSCRIPT_WAIT));
        assert_eq!(claim_next(&mut store, expired).unwrap().unwrap().id, retrying);
        let retry_at = retry_later(&mut store, retrying, "busy", expired).unwrap();
        assert_eq!(claim_next(&mut store, expired).unwrap().unwrap().id, running);
        let path = Path::new("/home/ana/.claude/s1.jsonl");

        share_transcript(&mut store, Agent::Claude, "s1", path, T0).unwrap();

        for id in ids {
            assert_eq!(transcript(&store, id).unwrap().as_deref(), Some(path));
        }
        assert_eq!(claim_next(&mut store, T0).unwrap().unwrap().id, waiting);
        assert_eq!(claim_next(&mut store, expired).unwrap(), None);
        assert_eq!(claim_next(&mut store, retry_at).unwrap().unwrap().id, retrying);
    }

    #[test]
    fn a_new_job_stores_its_transcript() {
        let (mut store, repo) = setup();
        let mut job = new_job(repo, snapshot(Some('a'), 'b'));
        job.agent = Some(Agent::Claude);
        job.transcript = Some(PathBuf::from("/home/ana/.claude/s1.jsonl"));

        let id = id_of(enqueue(&mut store, &job, T0).unwrap());

        assert_eq!(self::job(&store, id).transcript, job.transcript);
        assert_eq!(claim_next(&mut store, T0).unwrap().unwrap().transcript, job.transcript);
    }

    #[test]
    fn a_review_requeues_a_failed_job() {
        let (mut store, repo) = setup();
        let mut job = new_job(repo, Target::Commit(commit('a')));
        let id = run_to_failure(&mut store, &job);

        job.requested = Request::Review { force: false };
        assert_eq!(enqueue(&mut store, &job, at(100)).unwrap(), Enqueued::Requeued(id));

        let requeued = self::job(&store, id);
        assert_eq!((requeued.state, requeued.attempts), (JobState::Queued, 0));
        assert_eq!(claim_next(&mut store, at(99)).unwrap(), None);
        assert_eq!(claim_next(&mut store, at(100)).unwrap().unwrap().id, id);
    }

    #[test]
    fn only_a_review_requeues_a_cancelled_commit_job() {
        let (mut store, repo) = setup();
        let mut job = new_job(repo, Target::Commit(commit('a')));
        let id = id_of(enqueue(&mut store, &job, T0).unwrap());
        store
            .write(|tx| {
                tx.execute("UPDATE jobs SET state = 'cancelled' WHERE id = ?1", [id.0])?;
                Ok(())
            })
            .unwrap();

        assert_eq!(enqueue(&mut store, &job, T0).unwrap(), Enqueued::Unchanged(id));
        assert_eq!(job_state(&store, id), JobState::Cancelled);

        job.requested = Request::Review { force: false };
        assert_eq!(enqueue(&mut store, &job, T0).unwrap(), Enqueued::Requeued(id));
        assert_eq!(job_state(&store, id), JobState::Queued);
    }

    #[test]
    fn a_worktree_that_returns_to_a_cancelled_snapshot_is_reviewed() {
        let (mut store, repo) = setup();
        let t1 = new_job(repo, snapshot(Some('a'), '1'));
        let t2 = new_job(repo, snapshot(Some('a'), '2'));
        let t1_id = id_of(enqueue(&mut store, &t1, at(1)).unwrap());
        let t2_id = id_of(enqueue(&mut store, &t2, at(2)).unwrap());
        assert_eq!(job_state(&store, t1_id), JobState::Cancelled);

        assert_eq!(enqueue(&mut store, &t1, at(3)).unwrap(), Enqueued::Requeued(t1_id));

        let revived = job(&store, t1_id);
        assert_eq!((revived.state, revived.attempts), (JobState::Queued, 0));
        assert_eq!(job_state(&store, t2_id), JobState::Cancelled);
        assert_eq!(claim_next(&mut store, at(2)).unwrap(), None);
        assert_eq!(claim_next(&mut store, at(3)).unwrap().unwrap().id, t1_id);
    }

    #[test]
    fn an_event_never_requeues_a_failed_job() {
        let (mut store, repo) = setup();
        let job = new_job(repo, Target::Commit(commit('a')));
        let id = run_to_failure(&mut store, &job);

        assert_eq!(enqueue(&mut store, &job, T0).unwrap(), Enqueued::Unchanged(id));

        let failed = self::job(&store, id);
        assert_eq!((failed.state, failed.attempts), (JobState::Failed, 1));
    }

    #[test]
    fn only_a_forced_review_requeues_a_done_job() {
        let (mut store, repo) = setup();
        let mut job = new_job(repo, Target::Commit(commit('a')));
        let id = run_to_done(&mut store, &job);

        job.requested = Request::Review { force: false };
        assert_eq!(enqueue(&mut store, &job, T0).unwrap(), Enqueued::AlreadyDone(id));
        assert_eq!(job_state(&store, id), JobState::Done);

        job.requested = Request::Review { force: true };
        assert_eq!(enqueue(&mut store, &job, T0).unwrap(), Enqueued::Requeued(id));
        let requeued = self::job(&store, id);
        assert_eq!((requeued.state, requeued.attempts), (JobState::Queued, 0));
    }

    #[test]
    fn a_job_keeps_the_first_ratio_it_planned_with_until_a_forced_review_of_it() {
        let (mut store, repo) = setup();
        let mut job = new_job(repo, Target::Commit(commit('a')));
        let id = id_of(enqueue(&mut store, &job, T0).unwrap());
        claim_next(&mut store, T0).unwrap().unwrap();
        keep_planned_ratio(&mut store, id, 3.25).unwrap();
        keep_planned_ratio(&mut store, id, 4.0).unwrap();
        fail(&mut store, id, "the model answered badly", T0).unwrap();
        job.requested = Request::Review { force: false };
        assert_eq!(enqueue(&mut store, &job, T0).unwrap(), Enqueued::Requeued(id));
        assert_eq!(planned_ratio(&store, id).unwrap(), Some(3.25), "a failed job resumes");
        claim_next(&mut store, T0).unwrap().unwrap();
        fail(&mut store, id, "the model answered badly again", T0).unwrap();
        job.requested = Request::Review { force: true };
        assert_eq!(enqueue(&mut store, &job, T0).unwrap(), Enqueued::Requeued(id));
        assert_eq!(planned_ratio(&store, id).unwrap(), None, "a forced review of a failed job");
        claim_next(&mut store, T0).unwrap().unwrap();
        keep_planned_ratio(&mut store, id, 3.5).unwrap();
        complete(&mut store, id, T0).unwrap();

        assert_eq!(enqueue(&mut store, &job, T0).unwrap(), Enqueued::Requeued(id));

        assert_eq!(planned_ratio(&store, id).unwrap(), None, "a forced review of a done job");
    }

    #[test]
    fn a_snapshot_cancels_only_queued_snapshots_from_the_same_worktree() {
        let (mut store, repo) = setup();
        let running = id_of(enqueue(&mut store, &new_job(repo, snapshot(None, '1')), T0).unwrap());
        claim_next(&mut store, T0).unwrap().unwrap();
        let mut elsewhere = new_job(repo, snapshot(None, '2'));
        elsewhere.worktree = PathBuf::from("/src/shop-feature");
        let elsewhere = id_of(enqueue(&mut store, &elsewhere, T0).unwrap());
        let commit_job =
            id_of(enqueue(&mut store, &new_job(repo, Target::Commit(commit('a'))), T0).unwrap());
        let older = id_of(enqueue(&mut store, &new_job(repo, snapshot(None, '3')), T0).unwrap());

        let newer = id_of(enqueue(&mut store, &new_job(repo, snapshot(None, '4')), T0).unwrap());

        assert_eq!(job_state(&store, older), JobState::Cancelled);
        assert_eq!(job_state(&store, newer), JobState::Queued);
        assert_eq!(job_state(&store, running), JobState::Running);
        assert_eq!(job_state(&store, elsewhere), JobState::Queued);
        assert_eq!(job_state(&store, commit_job), JobState::Queued);
    }

    #[test]
    fn cancel_queued_commits_cancels_only_queued_commit_jobs_of_the_repository() {
        let (mut store, repo) = setup();
        let other_repo = register_repo(&mut store, Path::new("/src/blog/.git"), T0).unwrap();
        let running =
            id_of(enqueue(&mut store, &new_job(repo, Target::Commit(commit('b'))), T0).unwrap());
        claim_next(&mut store, T0).unwrap().unwrap();
        let done = run_to_done(&mut store, &new_job(repo, Target::Commit(commit('c'))));
        let queued =
            id_of(enqueue(&mut store, &new_job(repo, Target::Commit(commit('a'))), T0).unwrap());
        let elsewhere = id_of(
            enqueue(&mut store, &new_job(other_repo, Target::Commit(commit('a'))), T0).unwrap(),
        );
        let range = id_of(
            enqueue(
                &mut store,
                &new_job(repo, Target::Range { base: commit('d'), head: commit('a') }),
                T0,
            )
            .unwrap(),
        );
        let unlisted =
            id_of(enqueue(&mut store, &new_job(repo, Target::Commit(commit('e'))), T0).unwrap());

        let cancelled = cancel_queued_commits(
            &mut store,
            repo,
            &[commit('a'), commit('b'), commit('c'), commit('f')],
            at(1),
        )
        .unwrap();

        assert_eq!(cancelled, [(queued, commit('a'))]);
        assert_eq!(job_state(&store, queued), JobState::Cancelled);
        assert_eq!(job_state(&store, running), JobState::Running);
        assert_eq!(job_state(&store, done), JobState::Done);
        assert_eq!(job_state(&store, elsewhere), JobState::Queued);
        assert_eq!(job_state(&store, range), JobState::Queued);
        assert_eq!(job_state(&store, unlisted), JobState::Queued);
    }

    #[test]
    fn cancel_queued_commits_takes_the_most_commits_a_rewrite_event_carries() {
        let (mut store, repo) = setup();
        let commits: Vec<CommitId> =
            (0..256).map(|i| format!("{i:040x}").parse().unwrap()).collect();
        let ids: Vec<JobId> = commits
            .iter()
            .map(|c| {
                id_of(enqueue(&mut store, &new_job(repo, Target::Commit(c.clone())), T0).unwrap())
            })
            .collect();

        let cancelled = cancel_queued_commits(&mut store, repo, &commits, at(1)).unwrap();

        let expected: Vec<(JobId, CommitId)> = ids.into_iter().zip(commits).collect();
        assert_eq!(cancelled, expected);
        assert_eq!(counts(&store).unwrap().queued, 0);
    }

    #[test]
    fn replace_queued_commits_replaces_only_queued_old_commits_and_each_new_commit_once() {
        let (mut store, repo) = setup();
        let reviewed = run_to_done(&mut store, &new_job(repo, Target::Commit(commit('c'))));
        let squashed_first =
            id_of(enqueue(&mut store, &new_job(repo, Target::Commit(commit('a'))), T0).unwrap());
        let squashed_second =
            id_of(enqueue(&mut store, &new_job(repo, Target::Commit(commit('b'))), T0).unwrap());
        let rewrites = [
            (commit('a'), commit('e')),
            (commit('b'), commit('e')),
            (commit('c'), commit('f')),
            (commit('d'), commit('1')),
        ];

        let replaced =
            replace_queued_commits(&mut store, repo, Path::new("/src/shop"), &rewrites, at(1))
                .unwrap();

        assert_eq!(replaced.cancelled, [squashed_first, squashed_second]);
        let [(id, Enqueued::New(new_id))] = replaced.queued[..] else {
            panic!("expected one new job, got {:?}", replaced.queued);
        };
        assert_eq!(id, new_id);
        assert_eq!(job(&store, id).target, Target::Commit(commit('e')));
        assert_eq!(job_state(&store, reviewed), JobState::Done);
        assert_eq!(counts(&store).unwrap().queued, 1);
    }

    #[test]
    fn cancel_queued_snapshots_cancels_only_queued_snapshots_of_the_worktree() {
        let (mut store, repo) = setup();
        let running = id_of(enqueue(&mut store, &new_job(repo, snapshot(None, '1')), T0).unwrap());
        claim_next(&mut store, T0).unwrap().unwrap();
        let mut elsewhere = new_job(repo, snapshot(None, '2'));
        elsewhere.worktree = PathBuf::from("/src/shop-feature");
        let elsewhere = id_of(enqueue(&mut store, &elsewhere, T0).unwrap());
        let commit_job =
            id_of(enqueue(&mut store, &new_job(repo, Target::Commit(commit('a'))), T0).unwrap());
        let queued = id_of(enqueue(&mut store, &new_job(repo, snapshot(None, '3')), T0).unwrap());

        let cancelled =
            cancel_queued_snapshots(&mut store, repo, Path::new("/src/shop"), at(1)).unwrap();

        assert_eq!(cancelled, [queued]);
        assert_eq!(job_state(&store, queued), JobState::Cancelled);
        assert_eq!(job_state(&store, running), JobState::Running);
        assert_eq!(job_state(&store, elsewhere), JobState::Queued);
        assert_eq!(job_state(&store, commit_job), JobState::Queued);
    }

    #[test]
    fn claims_go_by_priority_then_age() {
        let (mut store, repo) = setup();
        let enqueue_at = |store: &mut Store, c: char, priority: Priority, time: Timestamp| {
            let mut job = new_job(repo, Target::Commit(commit(c)));
            job.priority = priority;
            id_of(enqueue(store, &job, time).unwrap())
        };
        let uncommitted = enqueue_at(&mut store, 'a', Priority::Uncommitted, at(1));
        let user_old = enqueue_at(&mut store, 'b', Priority::UserCommit, at(2));
        let agent = enqueue_at(&mut store, 'c', Priority::AgentCommit, at(3));
        let user_new = enqueue_at(&mut store, 'd', Priority::UserCommit, at(4));

        let order: Vec<JobId> = std::iter::from_fn(|| claim_next(&mut store, at(10)).unwrap())
            .map(|job| job.id)
            .collect();

        assert_eq!(order, [agent, user_old, user_new, uncommitted]);
    }

    #[test]
    fn a_claim_starts_the_job_and_counts_the_attempt() {
        let (mut store, repo) = setup();
        let id =
            id_of(enqueue(&mut store, &new_job(repo, Target::Commit(commit('a'))), T0).unwrap());

        let claimed = claim_next(&mut store, T0).unwrap().unwrap();

        assert_eq!((claimed.id, claimed.state, claimed.attempts), (id, JobState::Running, 1));
        assert_eq!(job(&store, id), claimed);
        assert_eq!(claim_next(&mut store, T0).unwrap(), None);
    }

    #[test]
    fn a_job_is_not_claimable_before_its_next_attempt() {
        let (mut store, repo) = setup();
        let id =
            id_of(enqueue(&mut store, &new_job(repo, Target::Commit(commit('a'))), T0).unwrap());
        claim_next(&mut store, T0).unwrap().unwrap();

        let next = retry_later(&mut store, id, "model server not reachable", T0).unwrap();

        assert_eq!(next, at(5_000));
        assert_eq!(claim_next(&mut store, at(4_999)).unwrap(), None);
        assert_eq!(claim_next(&mut store, at(5_000)).unwrap().unwrap().id, id);
    }

    #[test]
    fn retries_back_off_from_5_seconds_doubling_up_to_10_minutes() {
        let (mut store, repo) = setup();
        let id =
            id_of(enqueue(&mut store, &new_job(repo, Target::Commit(commit('a'))), T0).unwrap());
        let mut now = T0;
        let mut delays = Vec::new();

        for _ in 0..10 {
            claim_next(&mut store, now).unwrap().unwrap();
            let next = retry_later(&mut store, id, "timeout", now).unwrap();
            delays.push((next.as_millis() - now.as_millis()) / 1_000);
            now = next;
        }

        assert_eq!(delays, [5, 10, 20, 40, 80, 160, 320, 600, 600, 600]);
        assert_eq!(job(&store, id).error.as_deref(), Some("timeout"));
    }

    #[test]
    fn complete_clears_the_error_of_an_earlier_attempt() {
        let (mut store, repo) = setup();
        let id =
            id_of(enqueue(&mut store, &new_job(repo, Target::Commit(commit('a'))), T0).unwrap());
        claim_next(&mut store, T0).unwrap().unwrap();
        let next = retry_later(&mut store, id, "timeout", T0).unwrap();
        claim_next(&mut store, next).unwrap().unwrap();

        complete(&mut store, id, next).unwrap();

        let done = job(&store, id);
        assert_eq!((done.state, done.error), (JobState::Done, None));
    }

    #[test]
    fn fail_records_the_error() {
        let (mut store, repo) = setup();
        let id = run_to_failure(&mut store, &new_job(repo, Target::Commit(commit('a'))));

        let failed = job(&store, id);

        assert_eq!(failed.state, JobState::Failed);
        assert_eq!(failed.error.as_deref(), Some("commit no longer exists"));
    }

    #[test]
    fn finishing_a_job_that_is_not_running_is_refused() {
        let (mut store, repo) = setup();
        let done = run_to_done(&mut store, &new_job(repo, Target::Commit(commit('b'))));
        let queued =
            id_of(enqueue(&mut store, &new_job(repo, Target::Commit(commit('a'))), T0).unwrap());

        let not_running = |result: Result<(), QueueError>| match result {
            Err(QueueError::NotRunning { id, state }) => (id, state),
            other => panic!("expected NotRunning, got {other:?}"),
        };
        assert_eq!(not_running(complete(&mut store, queued, T0)), (queued, JobState::Queued));
        assert_eq!(not_running(fail(&mut store, queued, "x", T0)), (queued, JobState::Queued));
        assert_eq!(
            not_running(retry_later(&mut store, queued, "x", T0).map(drop)),
            (queued, JobState::Queued)
        );
        assert_eq!(not_running(complete(&mut store, done, T0)), (done, JobState::Done));
        assert_eq!(not_running(fail(&mut store, done, "x", T0)), (done, JobState::Done));
        assert_eq!(job_state(&store, queued), JobState::Queued);
        assert_eq!(job_state(&store, done), JobState::Done);
    }

    #[test]
    fn finishing_an_unknown_job_says_so() {
        let (mut store, _) = setup();

        let error = complete(&mut store, JobId(42), T0).unwrap_err();

        assert!(matches!(error, QueueError::UnknownJob { id: JobId(42) }), "{error:?}");
    }

    #[test]
    fn requeue_interrupted_resumes_a_first_interruption_at_once_and_backs_off_repeats() {
        let (mut store, repo) = setup();
        let first =
            id_of(enqueue(&mut store, &new_job(repo, Target::Commit(commit('a'))), T0).unwrap());
        let second =
            id_of(enqueue(&mut store, &new_job(repo, Target::Commit(commit('b'))), T0).unwrap());
        let waiting = id_of(
            enqueue(&mut store, &new_job(repo, Target::Commit(commit('c'))), at(50)).unwrap(),
        );
        claim_next(&mut store, T0).unwrap().unwrap();
        claim_next(&mut store, T0).unwrap().unwrap();

        assert_eq!(requeue_interrupted(&mut store, at(10)).unwrap(), 2);

        for id in [first, second] {
            let requeued = job(&store, id);
            assert_eq!((requeued.state, requeued.attempts), (JobState::Queued, 1));
        }
        assert_eq!(claim_next(&mut store, at(10)).unwrap().unwrap().id, first);
        assert_eq!(claim_next(&mut store, at(10)).unwrap().unwrap().id, second);

        assert_eq!(requeue_interrupted(&mut store, at(6_000)).unwrap(), 2);

        assert_eq!(claim_next(&mut store, at(10_999)).unwrap().unwrap().id, waiting);
        assert_eq!(claim_next(&mut store, at(10_999)).unwrap(), None);
        assert_eq!(claim_next(&mut store, at(11_000)).unwrap().unwrap().id, first);
        assert_eq!(claim_next(&mut store, at(11_000)).unwrap().unwrap().id, second);
        assert_eq!(requeue_interrupted(&mut store, at(12_000)).unwrap(), 3);
        assert_eq!(claim_next(&mut store, at(12_000)).unwrap().unwrap().id, waiting);
        assert_eq!(claim_next(&mut store, at(21_999)).unwrap(), None);
        assert_eq!(claim_next(&mut store, at(22_000)).unwrap().unwrap().id, first);
    }

    #[test]
    fn targets_are_stored_as_specified_and_read_back() {
        let (mut store, repo) = setup();
        let a = "a".repeat(40);
        let b = "b".repeat(40);
        let cases = [
            (Target::Commit(commit('a')), "commit", a.clone()),
            (Target::Range { base: commit('a'), head: commit('b') }, "range", format!("{a}..{b}")),
            (snapshot(Some('a'), 'b'), "tree", format!("{a}..{b}")),
            (snapshot(None, 'b'), "tree", format!("..{b}")),
        ];

        for (target, kind, text) in cases {
            let mut new = new_job(repo, target.clone());
            new.worktree = PathBuf::from(format!("/src/shop-{kind}-{text}"));
            let id = id_of(enqueue(&mut store, &new, T0).unwrap());

            let stored: (String, String) = store
                .read(|conn| {
                    Ok(conn.query_row(
                        "SELECT target_kind, target FROM jobs WHERE id = ?1",
                        [id.0],
                        |row| Ok((row.get(0)?, row.get(1)?)),
                    )?)
                })
                .unwrap();
            assert_eq!(stored, (kind.to_owned(), text));
            assert_eq!(job(&store, id).target, target);
        }
    }

    #[test]
    fn a_malformed_row_is_reported_not_trusted() {
        let (mut store, repo) = setup();
        let a = "a".repeat(40);
        let cases = [
            ("commit", "not-a-sha".to_owned()),
            ("range", a.clone()),
            ("range", format!("{a}..{a}..{a}")),
            ("tree", "..".to_owned()),
            ("tree", format!("{a}..")),
        ];

        for (kind, target) in cases {
            let id = store
                .write(|tx| {
                    tx.execute(
                        "INSERT INTO jobs (repo_id, worktree, target_kind, target, pipeline_version,
                                           priority, state, next_attempt_at, created_at, updated_at)
                         VALUES (?1, '/src/shop', ?2, ?3, 1, 1, 'queued', 0, 0, 0)",
                        params![repo.0, kind, &target],
                    )?;
                    Ok(JobId(tx.last_insert_rowid()))
                })
                .unwrap();

            let error = get(&store, id).unwrap_err();

            assert!(
                matches!(&error, QueueError::InvalidRow { id: bad, .. } if *bad == id),
                "{kind} {target}: {error:?}"
            );
        }
    }

    #[test]
    fn a_malformed_job_is_failed_on_claim_and_does_not_block_the_queue() {
        let (mut store, repo) = setup();
        let good =
            id_of(enqueue(&mut store, &new_job(repo, Target::Commit(commit('a'))), T0).unwrap());
        let bad = store
            .write(|tx| {
                tx.execute(
                    "INSERT INTO jobs (repo_id, worktree, target_kind, target, pipeline_version,
                                       priority, state, next_attempt_at, created_at, updated_at)
                     VALUES (?1, '/src/shop', 'commit', 'bad\n\u{1b}[2J', ?2, 0, 'queued', 0, 0, 0)",
                    params![repo.0, PIPELINE_VERSION],
                )?;
                Ok(JobId(tx.last_insert_rowid()))
            })
            .unwrap();

        let error = claim_next(&mut store, T0).unwrap_err();

        let QueueError::InvalidRow { id, detail } = error else {
            panic!("expected InvalidRow, got {error:?}");
        };
        assert_eq!(id, bad);
        assert!(!detail.contains(char::is_control), "{detail:?}");
        let (state, stored_error): (String, String) = store
            .read(|conn| {
                Ok(conn.query_row(
                    "SELECT state, error FROM jobs WHERE id = ?1",
                    [bad.0],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )?)
            })
            .unwrap();
        assert_eq!(state, "failed");
        assert!(stored_error.contains("bad\\n\\u{001B}[2J"), "{stored_error}");
        assert_eq!(claim_next(&mut store, T0).unwrap().unwrap().id, good);
        assert_eq!(requeue_interrupted(&mut store, T0).unwrap(), 1);
        assert_eq!(claim_next(&mut store, at(5_000)).unwrap().unwrap().id, good);
    }

    #[test]
    fn a_repository_is_reviewed_once_a_review_of_it_finished() {
        let (mut store, repo) = setup();
        let other = register_repo(&mut store, Path::new("/src/blog/.git"), T0).unwrap();
        let id =
            id_of(enqueue(&mut store, &new_job(repo, Target::Commit(commit('a'))), T0).unwrap());
        claim_next(&mut store, T0).unwrap().unwrap();
        assert!(!has_reviewed(&store, repo).unwrap());

        complete(&mut store, id, T0).unwrap();

        assert!(has_reviewed(&store, repo).unwrap());
        assert!(!has_reviewed(&store, other).unwrap());
    }

    #[test]
    fn the_last_problem_is_the_job_that_failed_most_recently_and_when_it_is_tried_again() {
        let (mut store, repo) = setup();
        assert_eq!(last_problem(&store).unwrap(), None);
        run_to_done(&mut store, &new_job(repo, Target::Commit(commit('a'))));
        assert_eq!(last_problem(&store).unwrap(), None);

        for (c, failed_at) in [('b', at(2_000)), ('c', at(1_000))] {
            let id =
                id_of(enqueue(&mut store, &new_job(repo, Target::Commit(commit(c))), T0).unwrap());
            claim_next(&mut store, T0).unwrap().unwrap();
            fail(&mut store, id, &format!("{c} is gone"), failed_at).unwrap();
        }

        let last = last_problem(&store).unwrap().unwrap();
        assert_eq!(last.target, Target::Commit(commit('b')));
        assert_eq!((last.error.as_deref(), last.next), (Some("b is gone"), NextTry::Never));
        assert_eq!(last.at, at(2_000));

        let id =
            id_of(enqueue(&mut store, &new_job(repo, Target::Commit(commit('d'))), T0).unwrap());
        claim_next(&mut store, T0).unwrap().unwrap();
        let next = retry_later(&mut store, id, "timeout", at(3_000)).unwrap();
        let last = last_problem(&store).unwrap().unwrap();
        assert_eq!((last.error.as_deref(), last.next), (Some("timeout"), NextTry::At(next)));
        claim_next(&mut store, next).unwrap().unwrap();
        assert_eq!(last_problem(&store).unwrap().unwrap().next, NextTry::Now);
        complete(&mut store, id, next).unwrap();
        let last = last_problem(&store).unwrap().unwrap();
        assert_eq!(last.error.as_deref(), Some("b is gone"), "the other is reviewed");
    }

    #[test]
    fn counts_report_queued_running_and_failed_jobs() {
        let (mut store, repo) = setup();
        let none = JobCounts { queued: 0, retrying: 0, running: 0, failed: 0 };
        assert_eq!(counts(&store).unwrap(), none);
        run_to_failure(&mut store, &new_job(repo, Target::Commit(commit('a'))));
        run_to_done(&mut store, &new_job(repo, Target::Commit(commit('b'))));
        enqueue(&mut store, &new_job(repo, Target::Commit(commit('c'))), T0).unwrap();
        claim_next(&mut store, T0).unwrap().unwrap();
        enqueue(&mut store, &new_job(repo, Target::Commit(commit('d'))), T0).unwrap();
        enqueue(&mut store, &new_job(repo, Target::Commit(commit('e'))), at(60_000)).unwrap();

        let counted = JobCounts { queued: 2, retrying: 0, running: 1, failed: 1 };
        assert_eq!(counts(&store).unwrap(), counted);
    }

    /// How many jobs [`counts`] says failed, and the target [`last_problem`] names.
    fn failures(store: &Store) -> (u32, Option<Target>) {
        (counts(store).unwrap().failed, last_problem(store).unwrap().map(|last| last.target))
    }

    fn review_next(store: &mut Store, now: Timestamp) -> Target {
        let claimed = claim_next(store, now).unwrap().unwrap();
        complete(store, claimed.id, now).unwrap();
        claimed.target
    }

    #[test]
    fn a_failed_range_is_a_problem_until_every_one_of_its_commits_is_reviewed() {
        let (mut store, repo) = setup();
        let range = joined_abc(&mut store, repo);
        fail(&mut store, range.id, "HTTP status 500", at(1)).unwrap();
        let problem = (1, Some(range.target));

        assert_eq!(failures(&store), problem);
        for c in ['a', 'b'] {
            assert_eq!(review_next(&mut store, at(2)), Target::Commit(commit(c)));
            assert_eq!(failures(&store), problem, "not all of its commits are reviewed");
        }
        review_next(&mut store, at(2));
        assert_eq!(failures(&store), (0, None));
    }

    #[test]
    fn a_failed_range_you_asked_for_is_a_problem_until_it_is_reviewed() {
        let (mut store, repo) = setup();
        let range = Target::Range { base: commit('0'), head: commit('b') };
        let asked =
            NewJob { requested: Request::Review { force: false }, ..new_job(repo, range.clone()) };
        run_to_failure(&mut store, &asked);
        run_to_done(&mut store, &new_job(repo, Target::Commit(commit('b'))));

        assert_eq!(failures(&store), (1, Some(range)), "its other commits may not be reviewed");
        run_to_done(&mut store, &asked);
        assert_eq!(failures(&store), (0, None));
    }

    #[test]
    fn a_failure_of_an_older_pipeline_is_a_problem_until_its_commit_is_reviewed_since() {
        let (mut store, repo) = setup();
        let other = register_repo(&mut store, Path::new("/src/blog/.git"), T0).unwrap();
        let [a, b, c] = ['a', 'b', 'c'].map(|c| Target::Commit(commit(c)));
        for target in [&a, &b, &c] {
            insert_old_job(&mut store, repo, target, "failed");
        }
        run_to_done(&mut store, &new_job(other, a.clone()));
        assert_eq!(failures(&store).0, 3, "a review in another repository changes nothing");

        run_to_done(&mut store, &new_job(repo, a));
        assert_eq!(failures(&store).0, 2);

        for joins in ['b', 'c'] {
            enqueue(&mut store, &agent_commit(repo, joins), T0).unwrap();
        }
        let claimed = claim_next(&mut store, T0).unwrap().unwrap();
        let waiting = joinable_commits(&store, &claimed, T0).unwrap()[0].0;
        let range = join_into_range(&mut store, &claimed, &[waiting], commit('a'), commit('c'), T0)
            .unwrap()
            .unwrap();
        assert_eq!(failures(&store).0, 2, "the range is not reviewed yet");
        complete(&mut store, range.id, T0).unwrap();
        assert_eq!(failures(&store), (0, None));
    }

    #[test]
    fn a_review_before_a_failure_does_not_make_up_for_it() {
        let (mut store, repo) = setup();
        let a = Target::Commit(commit('a'));
        insert_old_job(&mut store, repo, &a, "done");

        run_to_failure(&mut store, &new_job(repo, a.clone()));

        assert_eq!(failures(&store), (1, Some(a)));
    }

    #[test]
    fn a_job_waiting_to_be_tried_again_counts_as_retrying_until_it_is_reviewed_or_asked_for() {
        let (mut store, repo) = setup();
        let wanted = NewJob {
            requested: Request::Review { force: false },
            ..new_job(repo, Target::Commit(commit('a')))
        };
        let id = id_of(enqueue(&mut store, &wanted, T0).unwrap());
        claim_next(&mut store, T0).unwrap().unwrap();
        let next = retry_later(&mut store, id, "timeout", T0).unwrap();
        let waiting = counts(&store).unwrap();
        assert_eq!((waiting.queued, waiting.retrying), (1, 1));

        claim_next(&mut store, next).unwrap().unwrap();
        assert_eq!(counts(&store).unwrap().retrying, 0);
        fail(&mut store, id, "gone", next).unwrap();
        enqueue(&mut store, &wanted, next).unwrap();

        let asked_again = counts(&store).unwrap();
        assert_eq!((asked_again.queued, asked_again.retrying), (1, 0));
        assert_eq!(job(&store, id).error, None);
    }

    /// Claims job `id`, whose attempt is due by `now`, and has the model server fail it.
    fn model_fails(store: &mut Store, id: JobId, now: Timestamp) -> Option<Timestamp> {
        assert_eq!(claim_next(store, now).unwrap().unwrap().id, id);
        retry_model_failure(store, id, "HTTP status 500", now).unwrap()
    }

    #[test]
    fn a_job_the_model_server_failed_8_times_fails_for_good_until_you_ask_for_it_again() {
        let (mut store, repo) = setup();
        let new = new_job(repo, Target::Commit(commit('a')));
        let id = id_of(enqueue(&mut store, &new, T0).unwrap());
        let mut now = T0;

        for _ in 0..7 {
            now = model_fails(&mut store, id, now).expect("a retry");
        }
        assert_eq!(model_fails(&mut store, id, now), None);

        assert_eq!(now.as_millis() - T0.as_millis(), 635_000);
        let failed = job(&store, id);
        assert_eq!(failed.state, JobState::Failed);
        assert_eq!(failed.error.as_deref(), Some("HTTP status 500"));

        let review = NewJob { requested: Request::Review { force: false }, ..new };
        assert_eq!(enqueue(&mut store, &review, now).unwrap(), Enqueued::Requeued(id));
        assert!(model_fails(&mut store, id, now).is_some(), "it starts from none");
    }

    /// A commit job that failed for good after the model server failed it `failures` times, last
    /// in a call for `stage`.
    fn failed_by_the_model(
        store: &mut Store,
        repo: RepoId,
        c: char,
        stage: &str,
        failures: u32,
    ) -> JobId {
        let id = run_to_failure(store, &new_job(repo, Target::Commit(commit(c))));
        store
            .write(|tx| {
                tx.execute(
                    "UPDATE jobs SET model_failures = ?2 WHERE id = ?1",
                    params![id.0, failures],
                )?;
                tx.execute(
                    "INSERT INTO model_calls (job_id, stage, seed, cached, outcome, at)
                     VALUES (?1, ?2, 0, 0, 'failed', 0)",
                    params![id.0, stage],
                )?;
                Ok(())
            })
            .unwrap();
        id
    }

    #[test]
    fn only_commits_a_hosted_model_refused_to_the_end_are_queued_again_when_it_answers() {
        let (mut store, repo) = setup();
        let refused = failed_by_the_model(&mut store, repo, 'a', "hosted", 8);
        let local = failed_by_the_model(&mut store, repo, 'b', "correctness", 8);
        let another_reason = failed_by_the_model(&mut store, repo, 'c', "hosted", 0);
        let caught_up_enough = failed_by_the_model(&mut store, repo, 'd', "hosted", 12);

        requeue_refused_commits(&mut store, at(1)).unwrap();

        assert_eq!(job_state(&store, refused), JobState::Queued);
        for id in [local, another_reason, caught_up_enough] {
            assert_eq!(job_state(&store, id), JobState::Failed);
        }
    }

    #[test]
    fn a_commit_queued_again_when_a_hosted_model_answers_gets_one_try_each_time() {
        let (mut store, repo) = setup();
        let id = failed_by_the_model(&mut store, repo, 'a', "hosted", 8);
        let mut tries = 0;

        for _ in 0..10 {
            requeue_refused_commits(&mut store, at(1)).unwrap();
            if job_state(&store, id) == JobState::Queued {
                tries += 1;
                assert_eq!(model_fails(&mut store, id, at(1)), None);
            }
        }
        assert_eq!(tries, MAX_CATCH_UPS);
    }

    #[test]
    fn a_job_that_ends_for_another_reason_is_not_queued_again_when_a_hosted_model_answers() {
        let (mut store, repo) = setup();
        let id = failed_by_the_model(&mut store, repo, 'a', "hosted", 8);
        requeue_refused_commits(&mut store, at(1)).unwrap();
        claim_next(&mut store, at(1)).unwrap().unwrap();
        fail(&mut store, id, "the answer could not be read", at(1)).unwrap();

        requeue_refused_commits(&mut store, at(2)).unwrap();

        assert_eq!(job_state(&store, id), JobState::Failed);
    }

    #[test]
    fn losing_the_model_server_or_being_interrupted_never_uses_up_a_job_s_tries() {
        let (mut store, repo) = setup();
        let id =
            id_of(enqueue(&mut store, &new_job(repo, Target::Commit(commit('a'))), T0).unwrap());
        let mut now = T0;
        for _ in 0..20 {
            claim_next(&mut store, now).unwrap().unwrap();
            now = retry_later(&mut store, id, "cannot connect", now).unwrap();
            claim_next(&mut store, now).unwrap().unwrap();
            requeue_interrupted(&mut store, now).unwrap();
            now = now.saturating_add(MAX_RETRY_DELAY);
        }

        for _ in 0..7 {
            now = model_fails(&mut store, id, now).expect("a retry");
        }
        assert_eq!(model_fails(&mut store, id, now), None);
    }

    #[test]
    fn a_range_the_model_server_keeps_failing_gives_its_commits_back_to_be_reviewed_alone() {
        let (mut store, repo) = setup();
        let (claimed, b, c) = three_queued_and_the_first_claimed(&mut store, repo);
        store
            .write(|tx| {
                tx.execute("UPDATE jobs SET model_failures = 6 WHERE id = ?1", [c.0])?;
                Ok(())
            })
            .unwrap();
        let range = join_into_range(&mut store, &claimed, &[b, c], commit('0'), commit('c'), T0)
            .unwrap()
            .unwrap();

        let next = retry_model_failure(&mut store, range.id, "timeout", T0).unwrap();
        let next = next.expect("the 7th failure of commit c is retried");
        assert_eq!(model_fails(&mut store, range.id, next), None);

        assert_eq!(job_state(&store, range.id), JobState::Failed);
        for commit in [claimed.id, b, c] {
            assert_eq!(job_state(&store, commit), JobState::Queued);
        }
    }

    #[test]
    fn find_job_finds_the_job_for_a_target_in_its_repository_only() {
        let (mut store, repo) = setup();
        let other = register_repo(&mut store, Path::new("/src/blog/.git"), T0).unwrap();
        let done = run_to_done(&mut store, &new_job(repo, Target::Commit(commit('a'))));
        let range = Target::Range { base: commit('a'), head: commit('b') };
        let queued = id_of(enqueue(&mut store, &new_job(repo, range.clone()), T0).unwrap());

        let found = find_job(&store, repo, &Target::Commit(commit('a'))).unwrap().unwrap();

        assert_eq!((found.id, found.state), (done, JobState::Done));
        assert_eq!(find_job(&store, repo, &range).unwrap().unwrap().id, queued);
        assert_eq!(find_job(&store, repo, &Target::Commit(commit('b'))).unwrap(), None);
        assert_eq!(find_job(&store, other, &Target::Commit(commit('a'))).unwrap(), None);
    }

    fn insert_old_job(store: &mut Store, repo: RepoId, target: &Target, state: &str) -> JobId {
        store
            .write(|tx| {
                tx.execute(
                    "INSERT INTO jobs (repo_id, worktree, target_kind, target, pipeline_version,
                                       priority, state, next_attempt_at, created_at, updated_at)
                     VALUES (?1, '/src/shop', ?2, ?3, ?4, 1, ?5, 0, 0, 0)",
                    params![repo.0, target.kind(), target.encode(), PIPELINE_VERSION - 1, state],
                )?;
                Ok(JobId(tx.last_insert_rowid()))
            })
            .unwrap()
    }

    fn pipeline_version(store: &Store, id: JobId) -> u32 {
        store
            .read(|conn| {
                Ok(conn.query_row(
                    "SELECT pipeline_version FROM jobs WHERE id = ?1",
                    [id.0],
                    |row| row.get(0),
                )?)
            })
            .unwrap()
    }

    #[test]
    fn a_released_job_is_queued_again_due_at_once_without_counting_its_attempt() {
        let (mut store, repo) = setup();
        let id =
            id_of(enqueue(&mut store, &new_job(repo, Target::Commit(commit('a'))), T0).unwrap());
        claim_next(&mut store, T0).unwrap().unwrap();

        release(&mut store, id, at(1)).unwrap();

        assert_eq!((job(&store, id).state, job(&store, id).attempts), (JobState::Queued, 0));
        assert_eq!(claim_next(&mut store, at(1)).unwrap().unwrap().id, id);
        assert!(matches!(
            release(&mut store, JobId(id.0 + 1), at(2)),
            Err(QueueError::UnknownJob { .. })
        ));
    }

    #[test]
    fn claim_next_skips_jobs_of_an_older_pipeline_version() {
        let (mut store, repo) = setup();
        insert_old_job(&mut store, repo, &Target::Commit(commit('a')), "queued");

        assert_eq!(claim_next(&mut store, T0).unwrap(), None);
    }

    #[test]
    fn an_unfinished_job_of_an_older_pipeline_is_upgraded_and_then_claimed() {
        let (mut store, repo) = setup();
        let queued = insert_old_job(&mut store, repo, &Target::Commit(commit('a')), "queued");
        let running = insert_old_job(&mut store, repo, &Target::Commit(commit('b')), "running");
        let done = insert_old_job(&mut store, repo, &Target::Commit(commit('c')), "done");

        upgrade_old_jobs(&mut store, T0).unwrap();

        assert_eq!(pipeline_version(&store, queued), PIPELINE_VERSION);
        assert_eq!(pipeline_version(&store, running), PIPELINE_VERSION);
        assert_eq!(pipeline_version(&store, done), PIPELINE_VERSION - 1);
        assert_eq!(claim_next(&mut store, T0).unwrap().unwrap().id, queued);
        let found = find_job(&store, repo, &Target::Commit(commit('a'))).unwrap().unwrap();
        assert_eq!((found.id, found.state), (queued, JobState::Running));
    }

    #[test]
    fn an_old_job_whose_target_has_a_current_job_is_cancelled_with_the_reason() {
        let (mut store, repo) = setup();
        let target = Target::Commit(commit('a'));
        let old = insert_old_job(&mut store, repo, &target, "queued");
        let current = id_of(enqueue(&mut store, &new_job(repo, target.clone()), T0).unwrap());

        upgrade_old_jobs(&mut store, at(1)).unwrap();

        let cancelled = job(&store, old);
        assert_eq!(cancelled.state, JobState::Cancelled);
        assert!(cancelled.error.unwrap().contains("reviews the same target"));
        assert_eq!(pipeline_version(&store, old), PIPELINE_VERSION - 1);
        assert_eq!(find_job(&store, repo, &target).unwrap().unwrap().id, current);
        assert_eq!(claim_next(&mut store, at(1)).unwrap().unwrap().id, current);
    }

    #[test]
    fn find_job_ignores_jobs_of_other_pipeline_versions() {
        let (mut store, repo) = setup();
        store
            .write(|tx| {
                tx.execute(
                    "INSERT INTO jobs (repo_id, worktree, target_kind, target, pipeline_version,
                                       priority, state, next_attempt_at, created_at, updated_at)
                     VALUES (?1, '/src/shop', 'commit', ?2, ?3, 1, 'done', 0, 0, 0)",
                    params![repo.0, commit('a').as_str(), PIPELINE_VERSION + 1],
                )?;
                Ok(())
            })
            .unwrap();

        assert_eq!(find_job(&store, repo, &Target::Commit(commit('a'))).unwrap(), None);
    }

    fn agent_commit(repo: RepoId, c: char) -> NewJob {
        NewJob {
            priority: Priority::AgentCommit,
            agent: Some(Agent::Claude),
            session: Some("s1".to_owned()),
            transcript: Some(PathBuf::from("/home/ana/.claude/s1.jsonl")),
            ..new_job(repo, Target::Commit(commit(c)))
        }
    }

    /// Queues an agent's commits `a`, `b` and `c`, claims the first, and returns their jobs.
    fn three_queued_and_the_first_claimed(store: &mut Store, repo: RepoId) -> (Job, JobId, JobId) {
        let ids: Vec<JobId> = ['a', 'b', 'c']
            .into_iter()
            .map(|c| id_of(enqueue(store, &agent_commit(repo, c), T0).unwrap()))
            .collect();
        let claimed = claim_next(store, T0).unwrap().unwrap();
        assert_eq!(claimed.id, ids[0]);
        (claimed, ids[1], ids[2])
    }

    #[test]
    fn joinable_commits_are_the_due_queued_commits_of_the_same_worktree_agent_and_session() {
        let (mut store, repo) = setup();
        let blog = register_repo(&mut store, Path::new("/src/blog/.git"), T0).unwrap();
        let (claimed, b, c) = three_queued_and_the_first_claimed(&mut store, repo);
        let others = [
            NewJob { session: Some("s2".to_owned()), ..agent_commit(repo, 'd') },
            NewJob { worktree: PathBuf::from("/src/shop-feature"), ..agent_commit(repo, 'e') },
            NewJob { agent: None, session: None, ..agent_commit(repo, 'f') },
            agent_commit(blog, '1'),
            NewJob { target: snapshot(Some('c'), '9'), ..agent_commit(repo, '2') },
        ];
        for other in &others {
            enqueue(&mut store, other, T0).unwrap();
        }
        let retrying = id_of(enqueue(&mut store, &agent_commit(repo, '3'), T0).unwrap());
        store
            .write(|tx| {
                tx.execute(
                    "UPDATE jobs SET next_attempt_at = ?2 WHERE id = ?1",
                    params![retrying.0, at(1).as_millis()],
                )?;
                Ok(())
            })
            .unwrap();

        let joinable = joinable_commits(&store, &claimed, T0).unwrap();

        assert_eq!(joinable, [(b, commit('b')), (c, commit('c'))]);
        assert_eq!(joinable_commits(&store, &claimed, at(1)).unwrap().len(), 3, "once due");
    }

    #[test]
    fn joining_replaces_the_commit_jobs_with_one_running_range_job() {
        let (mut store, repo) = setup();
        let (claimed, b, c) = three_queued_and_the_first_claimed(&mut store, repo);

        let range = join_into_range(&mut store, &claimed, &[b, c], commit('0'), commit('c'), at(5))
            .unwrap()
            .unwrap();

        assert_eq!(range.target, Target::Range { base: commit('0'), head: commit('c') });
        assert_eq!((range.state, range.attempts), (JobState::Running, 1));
        assert_eq!(range.priority, Priority::AgentCommit);
        assert_eq!((range.agent, range.session.as_deref()), (Some(Agent::Claude), Some("s1")));
        assert_eq!(range.transcript, claimed.transcript);
        assert_eq!(range.worktree, claimed.worktree);
        for id in [claimed.id, b, c] {
            let joined = job(&store, id);
            assert_eq!(joined.state, JobState::Cancelled);
            assert_eq!(
                joined.error.as_deref(),
                Some("reviewed as part of the range 0000000..ccccccc")
            );
        }
        for c in ['a', 'b', 'c'] {
            let review = find_review(&store, repo, &Target::Commit(commit(c))).unwrap().unwrap();
            assert_eq!(review.id, range.id);
        }
        assert_eq!(claim_next(&mut store, at(5)).unwrap(), None);
    }

    #[test]
    fn joining_changes_nothing_once_a_job_has_moved_on_or_the_range_has_a_job() {
        let (mut store, repo) = setup();
        let (claimed, b, c) = three_queued_and_the_first_claimed(&mut store, repo);
        let range = Target::Range { base: commit('0'), head: commit('c') };
        let snapshot_of = |store: &Store| {
            [claimed.id, b, c].map(|id| (job(store, id).state, job(store, id).error))
        };
        let before = snapshot_of(&store);
        cancel_queued_commits(&mut store, repo, &[commit('c')], T0).unwrap();

        let gone = join_into_range(&mut store, &claimed, &[b, c], commit('0'), commit('c'), T0);

        assert_eq!(gone.unwrap(), None);
        assert_eq!(find_job(&store, repo, &range).unwrap(), None);
        let existing = id_of(enqueue(&mut store, &new_job(repo, range.clone()), T0).unwrap());
        let taken = join_into_range(&mut store, &claimed, &[b], commit('0'), commit('c'), T0);
        assert_eq!(taken.unwrap(), None);
        assert_eq!(job(&store, existing).state, JobState::Queued);
        assert_eq!(snapshot_of(&store)[..2], before[..2]);
    }

    fn joined_abc(store: &mut Store, repo: RepoId) -> Job {
        let (claimed, b, c) = three_queued_and_the_first_claimed(store, repo);
        join_into_range(store, &claimed, &[b, c], commit('0'), commit('c'), T0).unwrap().unwrap()
    }

    #[test]
    fn an_unforced_request_for_a_joined_commit_is_answered_by_its_range() {
        let (mut store, repo) = setup();
        let range = joined_abc(&mut store, repo);
        let target = Target::Commit(commit('b'));
        let b = find_job(&store, repo, &target).unwrap().unwrap().id;
        let event = new_job(repo, target.clone());
        let review = NewJob { requested: Request::Review { force: false }, ..event.clone() };

        assert_eq!(enqueue(&mut store, &event, T0).unwrap(), Enqueued::Merged(range.id));
        assert_eq!(enqueue(&mut store, &review, T0).unwrap(), Enqueued::Merged(range.id));
        assert_eq!(job_state(&store, b), JobState::Cancelled);
        assert_eq!(find_review(&store, repo, &target).unwrap().unwrap().id, range.id);
        complete(&mut store, range.id, T0).unwrap();
        assert_eq!(enqueue(&mut store, &review, T0).unwrap(), Enqueued::AlreadyDone(range.id));
        assert_eq!(job_state(&store, b), JobState::Cancelled);
        assert_eq!(claim_next(&mut store, T0).unwrap(), None);
    }

    #[test]
    fn an_agents_report_of_a_joined_commit_reaches_its_range() {
        let (mut store, repo) = setup();
        for c in ['a', 'b', 'c'] {
            enqueue(&mut store, &new_job(repo, Target::Commit(commit(c))), T0).unwrap();
        }
        let claimed = claim_next(&mut store, T0).unwrap().unwrap();
        let waiting: Vec<JobId> =
            joinable_commits(&store, &claimed, T0).unwrap().into_iter().map(|(id, _)| id).collect();
        let range = join_into_range(&mut store, &claimed, &waiting, commit('0'), commit('c'), T0)
            .unwrap()
            .unwrap();
        assert_eq!((range.agent, &range.session, &range.transcript), (None, &None, &None));

        let report = agent_commit(repo, 'c');
        assert_eq!(enqueue(&mut store, &report, at(1)).unwrap(), Enqueued::Merged(range.id));

        let own = find_job(&store, repo, &report.target).unwrap().unwrap().id;
        for id in [range.id, own] {
            let told = job(&store, id);
            assert_eq!(told.priority, Priority::AgentCommit);
            assert!(told.is_from_session(Agent::Claude, "s1"), "{told:?}");
            assert_eq!(told.transcript, report.transcript);
        }
    }

    #[test]
    fn a_forced_review_of_a_joined_commit_revives_its_own_job() {
        let (mut store, repo) = setup();
        joined_abc(&mut store, repo);
        let target = Target::Commit(commit('b'));
        let forced =
            NewJob { requested: Request::Review { force: true }, ..new_job(repo, target.clone()) };

        let Enqueued::Requeued(b) = enqueue(&mut store, &forced, T0).unwrap() else {
            panic!("expected the commit's own job back in the queue");
        };

        let revived = find_review(&store, repo, &target).unwrap().unwrap();
        assert_eq!((revived.id, revived.state), (b, JobState::Queued));
    }

    #[test]
    fn a_range_that_fails_for_good_puts_its_commits_back_in_the_queue() {
        let (mut store, repo) = setup();
        let range = joined_abc(&mut store, repo);

        fail(&mut store, range.id, "the range no longer exists", T0).unwrap();

        for c in ['a', 'b', 'c'] {
            let own = find_review(&store, repo, &Target::Commit(commit(c))).unwrap().unwrap();
            assert_ne!(own.id, range.id);
            assert_eq!((own.state, own.error), (JobState::Queued, None));
        }
        let claimed = claim_next(&mut store, T0).unwrap().unwrap();
        assert_eq!(claimed.target, Target::Commit(commit('a')));
        assert_eq!(joinable_commits(&store, &claimed, T0).unwrap(), []);
        let b = find_job(&store, repo, &Target::Commit(commit('b'))).unwrap().unwrap().id;
        let again = join_into_range(&mut store, &claimed, &[b], commit('0'), commit('b'), T0);
        assert_eq!(again.unwrap(), None, "no other range is formed of them either");
    }

    #[test]
    fn the_commits_an_upgraded_old_range_joined_go_back_in_the_queue_at_the_current_version() {
        let (mut store, repo) = setup();
        let range = joined_abc(&mut store, repo);
        store
            .write(|tx| {
                tx.execute("UPDATE jobs SET pipeline_version = ?1", [PIPELINE_VERSION - 1])?;
                Ok(())
            })
            .unwrap();
        let c_now =
            id_of(enqueue(&mut store, &new_job(repo, Target::Commit(commit('c'))), T0).unwrap());
        let c_before = store
            .read(|conn| {
                Ok(conn.query_row(
                    "SELECT id FROM jobs WHERE target = ?1 AND pipeline_version = ?2",
                    params![commit('c').as_str(), PIPELINE_VERSION - 1],
                    |row| row.get(0).map(JobId),
                )?)
            })
            .unwrap();

        upgrade_old_jobs(&mut store, T0).unwrap();
        fail(&mut store, range.id, "the range no longer exists", at(1)).unwrap();

        for c in ['a', 'b'] {
            let own = find_review(&store, repo, &Target::Commit(commit(c))).unwrap().unwrap();
            assert_ne!(own.id, range.id);
            assert_eq!(own.state, JobState::Queued);
            assert_eq!(pipeline_version(&store, own.id), PIPELINE_VERSION);
        }
        assert_eq!(
            find_review(&store, repo, &Target::Commit(commit('c'))).unwrap().unwrap().id,
            c_now
        );
        assert_eq!(job_state(&store, c_before), JobState::Cancelled);
        assert_eq!(counts(&store).unwrap().queued, 3);
        let claimed: Vec<Target> = std::iter::from_fn(|| claim_next(&mut store, at(1)).unwrap())
            .map(|j| j.target)
            .collect();
        assert_eq!(claimed.len(), 3, "{claimed:?}");
    }

    #[test]
    fn the_commits_an_old_range_cancelled_for_a_current_range_joined_go_back_in_the_queue() {
        let (mut store, repo) = setup();
        let old_range = joined_abc(&mut store, repo);
        store
            .write(|tx| {
                tx.execute("UPDATE jobs SET pipeline_version = ?1", [PIPELINE_VERSION - 1])?;
                Ok(())
            })
            .unwrap();
        let range_target = Target::Range { base: commit('0'), head: commit('c') };
        let range_now = id_of(enqueue(&mut store, &new_job(repo, range_target), T0).unwrap());
        let c_now =
            id_of(enqueue(&mut store, &new_job(repo, Target::Commit(commit('c'))), T0).unwrap());
        let old_commit_jobs: Vec<(JobId, String)> = store
            .read(|conn| {
                let mut statement = conn.prepare(
                    "SELECT id, target FROM jobs WHERE joined_into = ?1 ORDER BY target",
                )?;
                let rows = statement
                    .query_map([old_range.id.0], |row| Ok((JobId(row.get(0)?), row.get(1)?)))?;
                Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
            })
            .unwrap();
        assert_eq!(old_commit_jobs.len(), 3);
        let joined_into = |store: &Store, id: JobId| -> Option<i64> {
            store
                .read(|conn| {
                    Ok(conn.query_row(
                        "SELECT joined_into FROM jobs WHERE id = ?1",
                        [id.0],
                        |row| row.get(0),
                    )?)
                })
                .unwrap()
        };

        upgrade_old_jobs(&mut store, at(1)).unwrap();

        assert_eq!(job_state(&store, old_range.id), JobState::Cancelled);
        for c in ['a', 'b'] {
            let own = find_review(&store, repo, &Target::Commit(commit(c))).unwrap().unwrap();
            assert!(old_commit_jobs.contains(&(own.id, commit(c).as_str().to_owned())));
            assert_eq!((own.state, own.error), (JobState::Queued, None));
            assert_eq!(pipeline_version(&store, own.id), PIPELINE_VERSION);
            assert_eq!(joined_into(&store, own.id), None);
        }
        let (c_before, _) = &old_commit_jobs[2];
        assert_eq!(job_state(&store, *c_before), JobState::Cancelled);
        assert_eq!(joined_into(&store, *c_before), None);
        assert_eq!(
            find_review(&store, repo, &Target::Commit(commit('c'))).unwrap().unwrap().id,
            c_now
        );
        assert_eq!(counts(&store).unwrap().queued, 4, "a, b, c and the current range");
        assert_eq!(job_state(&store, range_now), JobState::Queued);
    }

    #[test]
    fn a_rewrite_of_a_commit_in_a_queued_range_cancels_the_range_and_requeues_its_commits() {
        let (mut store, repo) = setup();
        let range = joined_abc(&mut store, repo);
        retry_later(&mut store, range.id, "model busy", T0).unwrap();

        let replaced = replace_queued_commits(
            &mut store,
            repo,
            Path::new("/src/shop"),
            &[(commit('c'), commit('d'))],
            T0,
        )
        .unwrap();

        let cancelled = job(&store, range.id);
        assert_eq!(cancelled.state, JobState::Cancelled);
        let own = |c| find_review(&store, repo, &Target::Commit(commit(c))).unwrap().unwrap();
        assert_eq!((own('a').state, own('b').state), (JobState::Queued, JobState::Queued));
        assert_eq!(own('c').state, JobState::Cancelled);
        assert_ne!(own('c').id, range.id);
        assert_eq!(replaced.queued.len(), 1);
        assert_eq!(own('d').state, JobState::Queued);
        let claimed = claim_next(&mut store, T0).unwrap().unwrap();
        assert_eq!(claimed.target, Target::Commit(commit('a')));
        let joinable = joinable_commits(&store, &claimed, T0).unwrap();
        assert!(joinable.iter().any(|(_, joins)| *joins == commit('b')), "{joinable:?}");
    }

    #[test]
    fn a_running_range_is_left_to_finish_when_its_commits_are_rewritten() {
        let (mut store, repo) = setup();
        let range = joined_abc(&mut store, repo);

        let replaced = replace_queued_commits(
            &mut store,
            repo,
            Path::new("/src/shop"),
            &[(commit('c'), commit('d'))],
            T0,
        )
        .unwrap();

        assert_eq!(replaced, Replaced { cancelled: Vec::new(), queued: Vec::new() });
        assert_eq!(job_state(&store, range.id), JobState::Running);
    }

    #[test]
    fn a_job_you_asked_for_is_never_joined() {
        let (mut store, repo) = setup();
        let asked =
            NewJob { requested: Request::Review { force: false }, ..agent_commit(repo, 'a') };
        let asked = id_of(enqueue(&mut store, &asked, T0).unwrap());
        let b = id_of(enqueue(&mut store, &agent_commit(repo, 'b'), T0).unwrap());
        let reasked =
            NewJob { requested: Request::Review { force: true }, ..agent_commit(repo, 'c') };
        id_of(enqueue(&mut store, &agent_commit(repo, 'c'), T0).unwrap());
        enqueue(&mut store, &reasked, T0).unwrap();

        let claimed = claim_next(&mut store, T0).unwrap().unwrap();
        assert_eq!(claimed.id, asked);
        assert_eq!(joinable_commits(&store, &claimed, T0).unwrap(), []);
        let joined = join_into_range(&mut store, &claimed, &[b], commit('0'), commit('b'), T0);
        assert_eq!(joined.unwrap(), None);
        complete(&mut store, asked, T0).unwrap();
        let claimed = claim_next(&mut store, T0).unwrap().unwrap();
        assert_eq!(claimed.id, b);
        assert_eq!(joinable_commits(&store, &claimed, T0).unwrap(), []);
    }

    #[test]
    fn a_job_whose_agent_was_reported_since_it_was_claimed_is_not_joined() {
        let (mut store, repo) = setup();
        for c in ['a', 'b'] {
            enqueue(&mut store, &new_job(repo, Target::Commit(commit(c))), T0).unwrap();
        }
        let claimed = claim_next(&mut store, T0).unwrap().unwrap();
        let [(b, _)] = joinable_commits(&store, &claimed, T0).unwrap()[..] else {
            panic!("expected one commit to join");
        };
        for c in ['a', 'b'] {
            enqueue(&mut store, &agent_commit(repo, c), T0).unwrap();
        }

        let range = join_into_range(&mut store, &claimed, &[b], commit('0'), commit('b'), T0);

        assert_eq!(range.unwrap(), None);
    }

    #[test]
    fn joining_rechecks_the_agent_and_session_of_each_job() {
        let (mut store, repo) = setup();
        let claimed = id_of(enqueue(&mut store, &agent_commit(repo, 'a'), T0).unwrap());
        let other = NewJob { session: Some("s2".to_owned()), ..agent_commit(repo, 'b') };
        let other = id_of(enqueue(&mut store, &other, T0).unwrap());
        let claimed_job = claim_next(&mut store, T0).unwrap().unwrap();
        assert_eq!(claimed_job.id, claimed);

        let joined =
            join_into_range(&mut store, &claimed_job, &[other], commit('0'), commit('b'), T0);

        assert_eq!(joined.unwrap(), None);
        assert_eq!(job_state(&store, other), JobState::Queued);
    }

    #[test]
    fn a_range_counts_the_most_attempts_of_the_jobs_it_joins() {
        let (mut store, repo) = setup();
        let (claimed, b, c) = three_queued_and_the_first_claimed(&mut store, repo);
        store
            .write(|tx| {
                tx.execute("UPDATE jobs SET attempts = 3 WHERE id = ?1", [c.0])?;
                Ok(())
            })
            .unwrap();

        let range = join_into_range(&mut store, &claimed, &[b, c], commit('0'), commit('c'), T0)
            .unwrap()
            .unwrap();

        assert_eq!(range.attempts, 4, "the fourth time commit c is claimed");
    }

    #[test]
    fn find_review_of_a_job_never_joined_is_its_own() {
        let (mut store, repo) = setup();
        let id = run_to_done(&mut store, &new_job(repo, Target::Commit(commit('a'))));

        assert_eq!(
            find_review(&store, repo, &Target::Commit(commit('a'))).unwrap().unwrap().id,
            id
        );
        assert_eq!(find_review(&store, repo, &Target::Commit(commit('b'))).unwrap(), None);
    }

    #[test]
    fn a_jobs_cost_is_its_time_from_creation_to_end_and_the_calls_of_its_latest_run() {
        let (mut store, repo) = setup();
        let id =
            id_of(enqueue(&mut store, &new_job(repo, Target::Commit(commit('a'))), T0).unwrap());
        claim_next(&mut store, at(10)).unwrap();
        store
            .write(|tx| {
                for seed in [1, 2] {
                    tx.execute(
                        "INSERT INTO model_calls (job_id, stage, chunk, seed, cached, outcome, at)
                         VALUES (?1, 'correctness', 1, ?2, 0, 'answered', ?3)",
                        params![id.0, seed, at(100).as_millis()],
                    )?;
                }
                Ok(())
            })
            .unwrap();
        complete(&mut store, id, at(250)).unwrap();

        assert_eq!(
            cost(&store, id).unwrap(),
            Some(JobCost { took: Duration::from_millis(250), calls: 2 })
        );
        assert_eq!(cost(&store, JobId(id.0 + 1)).unwrap(), None);
    }
}
