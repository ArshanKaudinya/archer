//! Turning one event into changes to the job queue.

use std::path::{Path, PathBuf};

use rusqlite::ErrorCode;

use super::repository;
use crate::agent::Agent;
use crate::escape;
use crate::event::{Event, EventKind, ReviewTarget};
use crate::git::{CommitId, GitError, Repo};
use crate::queue::{self, Enqueued, JobId, NewJob, Priority, QueueError, RepoId, Request, Target};
use crate::request_check;
use crate::store::{Store, StoreError};
use crate::time::Timestamp;

/// The queue changes one event made.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Accepted {
    /// The repository the event came from.
    pub(super) repo: RepoId,
    /// The jobs the event added, or merged into the existing job for the same target.
    pub(crate) queued: Vec<(JobId, Enqueued)>,
    /// The queued jobs the event made pointless: those of rewritten commits, and the
    /// worktree's snapshots once a turn ends with nothing uncommitted. A snapshot that
    /// supersedes an older queued snapshot cancels it inside the queue, unlisted here.
    pub(crate) cancelled: Vec<JobId>,
}

/// Why an event made no change to the queue.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub(crate) enum AcceptError {
    /// The event can never be accepted, so retrying it is useless; the engine drops it and
    /// reports why.
    #[error("the event was rejected: {detail}")]
    Rejected {
        /// What was wrong, escaped and on one line.
        detail: String,
    },
    /// A temporary failure such as a busy database; the event stays in the spool and is
    /// retried.
    #[error("the event could not be accepted yet and will be retried: {detail}")]
    Transient {
        /// What failed, escaped and on one line.
        detail: String,
    },
    /// The database is damaged or belongs to another version of Archer, and no event can be
    /// accepted until the user acts; the event stays in the spool, and the engine stops.
    #[error("no event can be accepted: {detail}")]
    Fatal {
        /// What failed, escaped and on one line.
        detail: String,
    },
}

/// Makes exactly the queue changes `event` calls for. A transcript it reports first goes to
/// the session's other jobs, because the agent's hook reports only the last commit of a
/// command. The jobs record the canonical top level of the event's worktree, and commits are
/// checked to exist before they are queued. Commits of a worktree that is gone are queued for
/// the one known repository that has them.
///
/// # Errors
///
/// [`AcceptError::Rejected`] when the event names something that is not there or git fails
/// on its repository, [`AcceptError::Transient`] when the database failed in a way a retry
/// may pass, and
/// [`AcceptError::Fatal`] when only the user can make the database usable again.
pub(crate) fn accept(
    store: &mut Store,
    event: &Event,
    uncommitted: Uncommitted,
    now: Timestamp,
) -> Result<Accepted, AcceptError> {
    Ok(apply(store, event, uncommitted, now)?)
}

/// What happens to the changes a turn leaves uncommitted when it ends.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Uncommitted {
    Reviewed,
    /// They are reviewed once, when they are committed, or when you ask.
    LeftToTheirCommit,
}

/// Queues the request check of the turn whose end `event`, from `repo`, reports, and returns
/// whether it did: only a turn of Claude Code's has one, since no other agent's transcript can
/// be read, and only when its session and transcript are known.
///
/// # Errors
///
/// As [`accept`].
pub(super) fn queue_request_check(
    store: &mut Store,
    repo: RepoId,
    event: &Event,
) -> Result<bool, AcceptError> {
    let (EventKind::TurnEnd, Some(Agent::Claude), Some(session), Some(transcript)) =
        (event.kind(), event.agent(), event.session(), event.transcript())
    else {
        return Ok(false);
    };
    request_check::enqueue(store, repo, event.worktree(), session, transcript, event.at())
        .map_err(Failure::from)?;
    Ok(true)
}

impl From<Failure> for AcceptError {
    fn from(failure: Failure) -> AcceptError {
        let detail = escape::error_line(&failure);
        match class(&failure) {
            Class::Transient => AcceptError::Transient { detail },
            Class::Rejected => AcceptError::Rejected { detail },
            Class::Fatal => AcceptError::Fatal { detail },
        }
    }
}

fn apply(
    store: &mut Store,
    event: &Event,
    uncommitted: Uncommitted,
    now: Timestamp,
) -> Result<Accepted, Failure> {
    let (repo, worktree) = repository_of(store, event)?;
    let repo_id = queue::register_repo(store, repo.common_dir(), now)?;
    if let (Some(agent), Some(session), Some(transcript)) =
        (event.agent(), event.session(), event.transcript())
    {
        queue::share_transcript(store, agent, session, transcript, now)?;
    }
    let job = |target, priority, requested| NewJob {
        repo: repo_id,
        worktree: worktree.clone(),
        target,
        priority,
        agent: event.agent(),
        session: event.session().map(str::to_owned),
        transcript: event.transcript().map(Path::to_path_buf),
        requested,
    };
    let commit_priority =
        if event.agent().is_some() { Priority::AgentCommit } else { Priority::UserCommit };
    let nothing = Accepted { repo: repo_id, queued: Vec::new(), cancelled: Vec::new() };

    let new_job = match event.kind() {
        EventKind::Commit(id) => {
            job(Target::Commit(repo.resolve_commit(id.as_str())?), commit_priority, Request::Event)
        }
        EventKind::Review { target, force } => {
            let target = match target {
                ReviewTarget::Commit(id) => Target::Commit(repo.resolve_commit(id.as_str())?),
                ReviewTarget::Range { base, head } => Target::Range {
                    base: repo.resolve_commit(base.as_str())?,
                    head: repo.resolve_commit(head.as_str())?,
                },
                ReviewTarget::Worktree => match repo.uncommitted_changes()? {
                    Some(snapshot) => Target::Snapshot(snapshot),
                    None => return Ok(nothing),
                },
            };
            job(target, Priority::UserCommit, Request::Review { force: *force })
        }
        EventKind::TurnEnd => match (repo.uncommitted_changes()?, uncommitted) {
            (None, _) => {
                let cancelled = queue::cancel_queued_snapshots(store, repo_id, &worktree, now)?;
                return Ok(Accepted { cancelled, ..nothing });
            }
            (Some(_), Uncommitted::LeftToTheirCommit) => return Ok(nothing),
            (Some(snapshot), Uncommitted::Reviewed) => {
                job(Target::Snapshot(snapshot), Priority::Uncommitted, Request::Event)
            }
        },
        EventKind::Rewrite(rewrites) => {
            repo.check_commits_exist(&commits_named_by(event))?;
            let replaced = queue::replace_queued_commits(store, repo_id, &worktree, rewrites, now)?;
            return Ok(Accepted {
                queued: replaced.queued,
                cancelled: replaced.cancelled,
                ..nothing
            });
        }
    };

    let enqueued = queue::enqueue(store, &new_job, now)?;
    let (Enqueued::New(id)
    | Enqueued::Requeued(id)
    | Enqueued::Merged(id)
    | Enqueued::Unchanged(id)
    | Enqueued::AlreadyDone(id)) = enqueued;
    Ok(Accepted { queued: vec![(id, enqueued)], ..nothing })
}

/// The repository `event` came from, and the worktree its jobs record: the one the event
/// names, even when it is gone, so that they still say where the work was done.
fn repository_of(store: &Store, event: &Event) -> Result<(Repo, PathBuf), Failure> {
    let gone = match Repo::discover(event.worktree()) {
        Err(error) if repository::is_gone(&error) => error,
        found => {
            let repo = found?;
            let worktree = repo.worktree().to_owned();
            return Ok((repo, worktree));
        }
    };
    let commits = commits_named_by(event);
    if commits.is_empty() {
        return Err(gone.into());
    }
    let repo = repository::holding(store, &commits).map_err(QueueError::Store)?.ok_or(gone)?;
    Ok((repo, event.worktree().to_owned()))
}

/// The commits `event` asks to review, which its repository must have.
fn commits_named_by(event: &Event) -> Vec<CommitId> {
    match event.kind() {
        EventKind::Commit(id) | EventKind::Review { target: ReviewTarget::Commit(id), .. } => {
            vec![id.clone()]
        }
        EventKind::Review { target: ReviewTarget::Range { base, head }, .. } => {
            vec![base.clone(), head.clone()]
        }
        EventKind::Rewrite(rewrites) => rewrites.iter().map(|(_, new)| new.clone()).collect(),
        EventKind::TurnEnd | EventKind::Review { target: ReviewTarget::Worktree, .. } => Vec::new(),
    }
}

#[derive(Debug, thiserror::Error)]
enum Failure {
    #[error(transparent)]
    Git(#[from] GitError),
    #[error(transparent)]
    Queue(#[from] QueueError),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Class {
    Transient,
    Rejected,
    Fatal,
}

/// Whether the same event may be accepted later. Only a database that is busy, short of
/// resources or failing I/O may pass, and it fails every event alike. A database only the
/// user can repair fails every event, so it is fatal. Everything else, git failing in any
/// way included, is about this event's repository: a drain stops at a transient event, so
/// calling it transient would hold up every later event, from every repository.
/// No arm is a catch-all, so a new error variant does not compile until it is classified.
fn class(failure: &Failure) -> Class {
    match failure {
        Failure::Queue(QueueError::Store(StoreError::Busy { .. } | StoreError::Unreadable { .. })) => {
            Class::Transient
        }

        Failure::Queue(QueueError::Store(
            StoreError::Open { source, .. }
            | StoreError::Query { source, .. }
            | StoreError::Migrate { source, .. }
            | StoreError::Sqlite(source),
        )) => {
            if may_pass(source) {
                Class::Transient
            } else {
                Class::Rejected
            }
        }

        Failure::Git(
            // Which git is usable depends on the repository's folders, and `PATH` is read once.
            GitError::GitNotFound
            // A file operation, such as a temporary index in a git folder that cannot be
            // written, or git at its time limit, fails on this repository only.
            | GitError::Io { .. }
            | GitError::TimedOut { .. }
            // Git ran and failed, and fails the same way on the same repository and input.
            | GitError::CommandFailed { .. }
            // The worktree or the commit is not there, or git will not use it.
            | GitError::NotARepository { .. }
            | GitError::UnknownRevision { .. }
            // Accepting compares no histories, and a range between unrelated ones stays so.
            | GitError::NoMergeBase { .. }
            // Git answers the same way about the same objects.
            | GitError::UnexpectedOutput { .. }
            // Only renaming the repository fixes it.
            | GitError::NonUtf8Path { .. },
        )
        | Failure::Queue(
            QueueError::NonUtf8Path { .. }
            // Enqueueing and cancelling never finish a running job or read a job back, so
            // these would be a bug that a retry repeats.
            | QueueError::NotRunning { .. }
            | QueueError::UnknownJob { .. }
            | QueueError::InvalidRow { .. },
        ) => Class::Rejected,

        // Only the user can repair, move or upgrade the database.
        Failure::Queue(QueueError::Store(
            StoreError::NotADatabase { .. }
            | StoreError::Corrupt { .. }
            | StoreError::WalUnavailable { .. }
            | StoreError::SchemaTooNew { .. }
            | StoreError::SchemaTooOld { .. },
        )) => Class::Fatal,
    }
}

fn may_pass(error: &rusqlite::Error) -> bool {
    matches!(
        error.sqlite_error_code(),
        Some(
            ErrorCode::DatabaseBusy
                | ErrorCode::DatabaseLocked
                | ErrorCode::SystemIoFailure
                | ErrorCode::DiskFull
                | ErrorCode::ReadOnly
                | ErrorCode::OutOfMemory
        )
    )
}

#[cfg(test)]
mod tests {
    use std::fmt::Write as _;
    use std::fs;
    use std::path::{Path, PathBuf};
    use std::process::Command;

    use tempfile::TempDir;

    use super::*;
    use crate::agent::Agent;
    use crate::event::MAX_REWRITES;
    use crate::git::{CommitId, Snapshot};
    use crate::queue::{Job, JobState};

    const T0: Timestamp = Timestamp::from_millis(1_765_532_400_000);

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

    fn new_repo() -> TempDir {
        let dir = TempDir::new().unwrap();
        run_git(dir.path(), &["init", "-q", "-b", "main"]);
        dir
    }

    fn commit_file(dir: &Path, name: &str, contents: &str) -> CommitId {
        fs::write(dir.join(name), contents).unwrap();
        run_git(dir, &["add", "-A"]);
        run_git(dir, &["commit", "-q", "-m", &format!("Change {name}")]);
        run_git(dir, &["rev-parse", "HEAD"]).parse().unwrap()
    }

    fn repo_with_two_commits() -> (TempDir, CommitId, CommitId) {
        let dir = new_repo();
        let first = commit_file(dir.path(), "calc.py", "total = 1\n");
        let second = commit_file(dir.path(), "calc.py", "total = 2\n");
        (dir, first, second)
    }

    fn event(dir: &Path, kind: EventKind) -> Event {
        Event::new(dir.to_owned(), kind, T0).unwrap()
    }

    fn canonical(dir: &Path) -> PathBuf {
        fs::canonicalize(dir).unwrap()
    }

    fn missing_commit() -> CommitId {
        "1".repeat(40).parse().unwrap()
    }

    /// `count` empty commits on `main`, oldest first, made by one git process.
    fn empty_commits(dir: &Path, count: usize) -> Vec<CommitId> {
        let mut stream = String::new();
        for i in 0..count {
            writeln!(
                stream,
                "commit refs/heads/main\ncommitter Ada <ada@example.com> {i} +0000\ndata 0\n"
            )
            .unwrap();
        }
        let input = dir.join(".git/fast-import-input");
        fs::write(&input, stream).unwrap();
        let status = Command::new("git")
            .args(["fast-import", "--quiet"])
            .current_dir(dir)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .stdin(fs::File::open(&input).unwrap())
            .status()
            .unwrap();
        assert!(status.success());
        run_git(dir, &["rev-list", "--reverse", "main"])
            .lines()
            .map(|id| id.parse().unwrap())
            .collect()
    }

    fn accept_ok(store: &mut Store, event: &Event) -> Accepted {
        accept(store, event, Uncommitted::Reviewed, T0).unwrap()
    }

    fn the_one_job(store: &Store, accepted: &Accepted) -> Job {
        let [(id, _)] = accepted.queued[..] else {
            panic!("expected one queued job, got {accepted:?}");
        };
        assert!(accepted.cancelled.is_empty(), "{accepted:?}");
        queue::get(store, id).unwrap().unwrap()
    }

    fn assert_nothing_queued(store: &Store) {
        assert_eq!(queue::counts(store).unwrap().queued, 0);
    }

    fn assert_rejected(result: Result<Accepted, AcceptError>, mentions: &str) {
        match result {
            Err(AcceptError::Rejected { detail }) => {
                assert!(detail.contains(mentions), "{detail}");
                assert!(!detail.contains(char::is_control), "{detail:?}");
            }
            other => panic!("expected Rejected, got {other:?}"),
        }
    }

    fn queue_commit(store: &mut Store, dir: &Path, commit: &CommitId) -> JobId {
        let accepted = accept_ok(store, &event(dir, EventKind::Commit(commit.clone())));
        the_one_job(store, &accepted).id
    }

    fn amend(dir: &Path) -> CommitId {
        run_git(dir, &["commit", "-q", "--amend", "-m", "Amended"]);
        run_git(dir, &["rev-parse", "HEAD"]).parse().unwrap()
    }

    fn snapshot_of(job: &Job) -> &Snapshot {
        let Target::Snapshot(snapshot) = &job.target else {
            panic!("expected a snapshot, got {:?}", job.target);
        };
        snapshot
    }

    #[test]
    fn a_commit_from_an_agent_is_queued_first_with_its_agent_session_and_transcript() {
        let (dir, _, head) = repo_with_two_commits();
        let mut store = Store::open_in_memory().unwrap();
        let commit = event(dir.path(), EventKind::Commit(head.clone()))
            .with_agent(Agent::Claude)
            .with_session("s1".to_owned())
            .unwrap()
            .with_transcript(PathBuf::from("/home/ana/.claude/s1.jsonl"))
            .unwrap();

        let accepted = accept_ok(&mut store, &commit);

        let job = the_one_job(&store, &accepted);
        assert!(matches!(accepted.queued[0].1, Enqueued::New(_)), "{accepted:?}");
        assert_eq!(job.repo, accepted.repo);
        assert_eq!(job.worktree, canonical(dir.path()));
        assert_eq!(job.target, Target::Commit(head));
        assert_eq!(job.priority, Priority::AgentCommit);
        assert_eq!((job.agent, job.session.as_deref()), (Some(Agent::Claude), Some("s1")));
        assert_eq!(job.transcript, Some(PathBuf::from("/home/ana/.claude/s1.jsonl")));
        assert_eq!(job.state, JobState::Queued);
    }

    #[test]
    fn a_commit_without_an_agent_is_queued_as_your_commit() {
        let (dir, _, head) = repo_with_two_commits();
        let mut store = Store::open_in_memory().unwrap();

        let accepted = accept_ok(&mut store, &event(dir.path(), EventKind::Commit(head.clone())));

        let job = the_one_job(&store, &accepted);
        assert_eq!(job.target, Target::Commit(head));
        assert_eq!(job.priority, Priority::UserCommit);
        assert_eq!((job.agent, job.session), (None, None));
    }

    #[test]
    fn an_unknown_commit_is_rejected_and_nothing_is_enqueued() {
        let (dir, first, _) = repo_with_two_commits();
        let mut store = Store::open_in_memory().unwrap();
        let missing = missing_commit();
        let range = ReviewTarget::Range { base: first, head: missing.clone() };

        assert_rejected(
            accept(
                &mut store,
                &event(dir.path(), EventKind::Commit(missing.clone())),
                Uncommitted::Reviewed,
                T0,
            ),
            missing.as_str(),
        );
        assert_rejected(
            accept(
                &mut store,
                &event(dir.path(), EventKind::Review { target: range, force: false }),
                Uncommitted::Reviewed,
                T0,
            ),
            missing.as_str(),
        );
        assert_nothing_queued(&store);
    }

    #[test]
    fn a_path_that_is_not_a_repository_is_rejected() {
        let dir = TempDir::new().unwrap();
        let mut store = Store::open_in_memory().unwrap();

        for path in [dir.path().to_owned(), dir.path().join("missing")] {
            assert_rejected(
                accept(&mut store, &event(&path, EventKind::TurnEnd), Uncommitted::Reviewed, T0),
                "not a directory inside a git worktree",
            );
        }
        assert_nothing_queued(&store);
    }

    #[test]
    fn a_review_of_a_range_is_queued_as_your_commit() {
        let (dir, first, second) = repo_with_two_commits();
        let mut store = Store::open_in_memory().unwrap();
        let range = ReviewTarget::Range { base: first.clone(), head: second.clone() };

        let accepted = accept_ok(
            &mut store,
            &event(dir.path(), EventKind::Review { target: range, force: false }),
        );

        let job = the_one_job(&store, &accepted);
        assert_eq!(job.target, Target::Range { base: first, head: second });
        assert_eq!(job.priority, Priority::UserCommit);
    }

    #[test]
    fn a_review_of_the_worktree_snapshots_it_against_head() {
        let (dir, _, head) = repo_with_two_commits();
        fs::write(dir.path().join("calc.py"), "total = 3\n").unwrap();
        let mut store = Store::open_in_memory().unwrap();

        let accepted = accept_ok(
            &mut store,
            &event(dir.path(), EventKind::Review { target: ReviewTarget::Worktree, force: false }),
        );

        let job = the_one_job(&store, &accepted);
        assert_eq!(snapshot_of(&job).base, Some(head));
        assert_eq!(job.priority, Priority::UserCommit);
    }

    #[test]
    fn force_is_passed_through_to_the_queue() {
        let (dir, _, head) = repo_with_two_commits();
        let mut store = Store::open_in_memory().unwrap();
        let review = |force| {
            event(
                dir.path(),
                EventKind::Review { target: ReviewTarget::Commit(head.clone()), force },
            )
        };
        let first = accept_ok(&mut store, &review(false));
        let id = the_one_job(&store, &first).id;
        queue::claim_next(&mut store, T0).unwrap().unwrap();
        queue::complete(&mut store, id, T0).unwrap();

        let unforced = accept_ok(&mut store, &review(false));
        let forced = accept_ok(&mut store, &review(true));

        assert_eq!(unforced.queued, [(id, Enqueued::AlreadyDone(id))]);
        assert_eq!(forced.queued, [(id, Enqueued::Requeued(id))]);
        assert_eq!(queue::get(&store, id).unwrap().unwrap().state, JobState::Queued);
    }

    #[test]
    fn a_turn_end_without_changes_queues_nothing() {
        let (dir, _, _) = repo_with_two_commits();
        let mut store = Store::open_in_memory().unwrap();

        let accepted = accept_ok(&mut store, &event(dir.path(), EventKind::TurnEnd));

        assert_eq!((accepted.queued, accepted.cancelled), (Vec::new(), Vec::new()));
        assert_nothing_queued(&store);
    }

    #[test]
    fn a_turn_end_with_the_transcript_ends_the_wait_of_the_sessions_commits() {
        let (dir, _, head) = repo_with_two_commits();
        let mut store = Store::open_in_memory().unwrap();
        let from_session = |kind| {
            event(dir.path(), kind).with_agent(Agent::Claude).with_session("s1".to_owned()).unwrap()
        };
        let accepted = accept_ok(&mut store, &from_session(EventKind::Commit(head)));
        let waiting = the_one_job(&store, &accepted).id;
        assert_eq!(queue::claim_next(&mut store, T0).unwrap(), None);

        let transcript = PathBuf::from("/home/ana/.claude/s1.jsonl");
        let turn_end = from_session(EventKind::TurnEnd).with_transcript(transcript.clone());
        accept_ok(&mut store, &turn_end.unwrap());

        let claimed = queue::claim_next(&mut store, T0).unwrap().unwrap();
        assert_eq!((claimed.id, claimed.transcript), (waiting, Some(transcript)));
    }

    #[test]
    fn a_turn_end_after_the_changes_were_committed_cancels_their_queued_snapshot() {
        let (dir, _, _) = repo_with_two_commits();
        fs::write(dir.path().join("calc.py"), "total = 3\n").unwrap();
        let mut store = Store::open_in_memory().unwrap();
        let first_turn = accept_ok(&mut store, &event(dir.path(), EventKind::TurnEnd));
        let snapshot_job = the_one_job(&store, &first_turn).id;
        run_git(dir.path(), &["commit", "-q", "-am", "Commit the edit"]);

        let accepted = accept_ok(&mut store, &event(dir.path(), EventKind::TurnEnd));

        assert_eq!(accepted.queued, []);
        assert_eq!(accepted.cancelled, [snapshot_job]);
        assert_eq!(queue::get(&store, snapshot_job).unwrap().unwrap().state, JobState::Cancelled);
    }

    #[test]
    fn a_review_of_a_worktree_without_changes_queues_nothing() {
        let (dir, _, _) = repo_with_two_commits();
        let mut store = Store::open_in_memory().unwrap();
        let review = EventKind::Review { target: ReviewTarget::Worktree, force: true };

        let accepted = accept_ok(&mut store, &event(dir.path(), review));

        assert_eq!((accepted.queued, accepted.cancelled), (Vec::new(), Vec::new()));
        assert_nothing_queued(&store);
    }

    #[test]
    fn a_turn_end_after_an_edit_queues_one_snapshot_as_uncommitted() {
        let (dir, _, head) = repo_with_two_commits();
        fs::write(dir.path().join("calc.py"), "total = 3\n").unwrap();
        let mut store = Store::open_in_memory().unwrap();
        let turn_end = event(dir.path(), EventKind::TurnEnd).with_agent(Agent::Codex);

        let accepted = accept_ok(&mut store, &turn_end);

        let job = the_one_job(&store, &accepted);
        assert_eq!(snapshot_of(&job).base, Some(head));
        assert_eq!(job.priority, Priority::Uncommitted);
        assert_eq!(job.agent, Some(Agent::Codex));
    }

    #[test]
    fn a_turn_end_with_only_a_new_untracked_file_queues_one_snapshot() {
        let (dir, _, _) = repo_with_two_commits();
        fs::write(dir.path().join("new.py"), "x = 1\n").unwrap();
        let mut store = Store::open_in_memory().unwrap();

        let accepted = accept_ok(&mut store, &event(dir.path(), EventKind::TurnEnd));

        let job = the_one_job(&store, &accepted);
        assert_eq!(job.priority, Priority::Uncommitted);
    }

    #[test]
    fn a_turn_end_whose_changes_are_left_to_their_commit_keeps_the_review_you_asked_for() {
        let (dir, _, _) = repo_with_two_commits();
        let new = dir.path().join("new.py");
        fs::write(&new, "x = 1\n").unwrap();
        let mut store = Store::open_in_memory().unwrap();
        let mut accept_leaving = |kind| {
            let event = event(dir.path(), kind);
            accept(&mut store, &event, Uncommitted::LeftToTheirCommit, T0).unwrap()
        };
        let review = EventKind::Review { target: ReviewTarget::Worktree, force: false };
        let [(asked_for, Enqueued::New(_))] = accept_leaving(review).queued[..] else {
            panic!("the review was not queued")
        };

        let still_uncommitted = accept_leaving(EventKind::TurnEnd);
        fs::remove_file(new).unwrap();
        let nothing_left = accept_leaving(EventKind::TurnEnd);

        assert_eq!((still_uncommitted.queued, still_uncommitted.cancelled), (vec![], vec![]));
        assert_eq!((nothing_left.queued, nothing_left.cancelled), (vec![], vec![asked_for]));
    }

    #[test]
    fn a_turn_end_on_an_unborn_head_with_no_files_queues_nothing() {
        let dir = new_repo();
        let mut store = Store::open_in_memory().unwrap();

        let accepted = accept_ok(&mut store, &event(dir.path(), EventKind::TurnEnd));

        assert_eq!((accepted.queued, accepted.cancelled), (Vec::new(), Vec::new()));
        assert_nothing_queued(&store);
    }

    #[test]
    fn a_turn_end_on_an_unborn_head_with_one_file_queues_one_snapshot() {
        let dir = new_repo();
        fs::write(dir.path().join("first.py"), "x = 1\n").unwrap();
        let mut store = Store::open_in_memory().unwrap();

        let accepted = accept_ok(&mut store, &event(dir.path(), EventKind::TurnEnd));

        let job = the_one_job(&store, &accepted);
        assert_eq!(snapshot_of(&job).base, None);
    }

    #[test]
    fn a_rewrite_by_an_agent_queues_the_new_commit_as_whose_the_old_one_was() {
        let (dir, _, old) = repo_with_two_commits();
        let mut store = Store::open_in_memory().unwrap();
        let old_job = queue_commit(&mut store, dir.path(), &old);
        let new = amend(dir.path());
        let rewrite = event(dir.path(), EventKind::Rewrite(vec![(old, new.clone())]))
            .with_agent(Agent::Claude);

        let accepted = accept_ok(&mut store, &rewrite);

        assert_eq!(accepted.cancelled, [old_job]);
        let [(new_id, Enqueued::New(_))] = accepted.queued[..] else {
            panic!("expected one new job, got {accepted:?}");
        };
        let new_job = queue::get(&store, new_id).unwrap().unwrap();
        assert_eq!(new_job.target, Target::Commit(new));
        assert_eq!((new_job.priority, new_job.agent), (Priority::UserCommit, None));
        assert_eq!(new_job.worktree, canonical(dir.path()));
        assert_eq!(queue::get(&store, old_job).unwrap().unwrap().state, JobState::Cancelled);
    }

    #[test]
    fn a_rewrite_of_a_commit_already_reviewed_queues_nothing() {
        let (dir, _, old) = repo_with_two_commits();
        let mut store = Store::open_in_memory().unwrap();
        let old_job = queue_commit(&mut store, dir.path(), &old);
        queue::claim_next(&mut store, T0).unwrap().unwrap();
        queue::complete(&mut store, old_job, T0).unwrap();
        let new = amend(dir.path());

        let accepted =
            accept_ok(&mut store, &event(dir.path(), EventKind::Rewrite(vec![(old, new)])));

        assert_eq!((accepted.queued, accepted.cancelled), (Vec::new(), Vec::new()));
        assert_eq!(queue::get(&store, old_job).unwrap().unwrap().state, JobState::Done);
        assert_nothing_queued(&store);
    }

    #[test]
    fn a_rewrite_leaves_a_running_old_commit_to_finish_and_queues_nothing() {
        let (dir, _, old) = repo_with_two_commits();
        let mut store = Store::open_in_memory().unwrap();
        let old_job = queue_commit(&mut store, dir.path(), &old);
        queue::claim_next(&mut store, T0).unwrap().unwrap();
        let new = amend(dir.path());

        let accepted =
            accept_ok(&mut store, &event(dir.path(), EventKind::Rewrite(vec![(old, new)])));

        assert_eq!((accepted.queued, accepted.cancelled), (Vec::new(), Vec::new()));
        assert_eq!(queue::get(&store, old_job).unwrap().unwrap().state, JobState::Running);
        assert_nothing_queued(&store);
    }

    #[test]
    fn a_rewrite_of_the_most_pairs_one_event_carries_replaces_them_all() {
        let dir = new_repo();
        let commits = empty_commits(dir.path(), 2 * MAX_REWRITES);
        let (olds, news) = commits.split_at(MAX_REWRITES);
        let mut store = Store::open_in_memory().unwrap();
        let common_dir = Repo::discover(dir.path()).unwrap().common_dir().to_owned();
        let repo = queue::register_repo(&mut store, &common_dir, T0).unwrap();
        let old_jobs: Vec<JobId> = olds
            .iter()
            .map(|old| {
                let job = NewJob {
                    repo,
                    worktree: canonical(dir.path()),
                    target: Target::Commit(old.clone()),
                    priority: Priority::UserCommit,
                    agent: None,
                    session: None,
                    transcript: None,
                    requested: Request::Event,
                };
                let (Enqueued::New(id)
                | Enqueued::Requeued(id)
                | Enqueued::Merged(id)
                | Enqueued::Unchanged(id)
                | Enqueued::AlreadyDone(id)) = queue::enqueue(&mut store, &job, T0).unwrap();
                id
            })
            .collect();
        let pairs: Vec<(CommitId, CommitId)> =
            olds.iter().cloned().zip(news.iter().cloned()).collect();

        let accepted = accept_ok(&mut store, &event(dir.path(), EventKind::Rewrite(pairs)));

        assert_eq!(accepted.cancelled, old_jobs);
        assert_eq!(accepted.queued.len(), MAX_REWRITES);
        for ((id, enqueued), new) in accepted.queued.iter().zip(news) {
            assert!(matches!(enqueued, Enqueued::New(_)), "{enqueued:?}");
            assert_eq!(
                queue::get(&store, *id).unwrap().unwrap().target,
                Target::Commit(new.clone())
            );
        }
        assert_eq!(queue::counts(&store).unwrap().queued, u32::try_from(MAX_REWRITES).unwrap());
    }

    #[test]
    fn a_split_commit_queues_each_of_its_new_commits() {
        let dir = new_repo();
        let commits = empty_commits(dir.path(), 3);
        let [old, x, y] = &commits[..] else { panic!("expected 3 commits, got {commits:?}") };
        let mut store = Store::open_in_memory().unwrap();
        let old_job = queue_commit(&mut store, dir.path(), old);
        let split = vec![(old.clone(), x.clone()), (old.clone(), y.clone())];

        let accepted = accept_ok(&mut store, &event(dir.path(), EventKind::Rewrite(split)));

        assert_eq!(accepted.cancelled, [old_job]);
        let targets: Vec<Target> = accepted
            .queued
            .iter()
            .map(|(id, _)| queue::get(&store, *id).unwrap().unwrap().target)
            .collect();
        assert_eq!(targets, [Target::Commit(x.clone()), Target::Commit(y.clone())]);
    }

    #[test]
    fn a_rewrite_to_a_missing_commit_is_rejected_and_changes_nothing() {
        let (dir, first, old) = repo_with_two_commits();
        let mut store = Store::open_in_memory().unwrap();
        let old_job = queue_commit(&mut store, dir.path(), &old);
        let missing = missing_commit();
        let rewrite = vec![(old.clone(), first), (old, missing.clone())];

        assert_rejected(
            accept(
                &mut store,
                &event(dir.path(), EventKind::Rewrite(rewrite)),
                Uncommitted::Reviewed,
                T0,
            ),
            missing.as_str(),
        );
        assert_eq!(queue::get(&store, old_job).unwrap().unwrap().state, JobState::Queued);
        assert_eq!(queue::counts(&store).unwrap().queued, 1);
    }

    #[test]
    fn an_event_from_a_subdirectory_records_the_top_level_of_the_worktree() {
        let (dir, _, head) = repo_with_two_commits();
        let nested = dir.path().join("src/deep");
        fs::create_dir_all(&nested).unwrap();
        let mut store = Store::open_in_memory().unwrap();

        let accepted = accept_ok(&mut store, &event(&nested, EventKind::Commit(head)));

        assert_eq!(the_one_job(&store, &accepted).worktree, canonical(dir.path()));
    }

    fn sqlite(code: std::ffi::c_int) -> rusqlite::Error {
        rusqlite::Error::SqliteFailure(rusqlite::ffi::Error::new(code), None)
    }

    #[test]
    fn only_database_failures_that_may_pass_are_transient_and_git_failures_are_rejected() {
        use std::os::unix::process::ExitStatusExt;
        use std::process::ExitStatus;

        let path = PathBuf::from("/src/shop");
        let query = |code| StoreError::Query { path: path.clone(), source: sqlite(code) };
        let transient = [
            Failure::Queue(QueueError::Store(StoreError::Busy {
                path: path.clone(),
                source: sqlite(rusqlite::ffi::SQLITE_BUSY),
            })),
            Failure::Queue(QueueError::Store(query(rusqlite::ffi::SQLITE_LOCKED))),
            Failure::Queue(QueueError::Store(query(rusqlite::ffi::SQLITE_IOERR))),
            Failure::Queue(QueueError::Store(query(rusqlite::ffi::SQLITE_FULL))),
            Failure::Queue(QueueError::Store(query(rusqlite::ffi::SQLITE_READONLY))),
            Failure::Queue(QueueError::Store(query(rusqlite::ffi::SQLITE_NOMEM))),
            Failure::Queue(QueueError::Store(StoreError::Sqlite(sqlite(
                rusqlite::ffi::SQLITE_BUSY,
            )))),
        ];
        let rejected = [
            Failure::Git(GitError::GitNotFound),
            Failure::Git(GitError::Io {
                action: "create a temporary index",
                path: path.clone(),
                source: std::io::Error::from(std::io::ErrorKind::PermissionDenied),
            }),
            Failure::Git(GitError::TimedOut {
                command: "git add -A".to_owned(),
                limit: std::time::Duration::from_secs(60),
            }),
            Failure::Git(GitError::CommandFailed {
                command: "git rev-parse".to_owned(),
                status: ExitStatus::from_raw(128 << 8),
                stderr: "fatal: unsafe repository".to_owned(),
            }),
            Failure::Git(GitError::UnknownRevision { rev: "1".repeat(40) }),
            Failure::Git(GitError::NonUtf8Path { path: path.clone() }),
            Failure::Queue(QueueError::NonUtf8Path { path: path.clone() }),
            Failure::Queue(QueueError::Store(query(rusqlite::ffi::SQLITE_CONSTRAINT))),
        ];
        let fatal = [
            Failure::Queue(QueueError::Store(StoreError::Corrupt {
                path: path.clone(),
                source: sqlite(rusqlite::ffi::SQLITE_CORRUPT),
            })),
            Failure::Queue(QueueError::Store(StoreError::NotADatabase { path: path.clone() })),
            Failure::Queue(QueueError::Store(StoreError::WalUnavailable {
                path: path.clone(),
                journal_mode: "delete".to_owned(),
            })),
            Failure::Queue(QueueError::Store(StoreError::SchemaTooNew {
                path: path.clone(),
                found: 99,
                supported: 1,
            })),
        ];

        for failure in &transient {
            assert_eq!(class(failure), Class::Transient, "{failure:?}");
        }
        for failure in &rejected {
            assert_eq!(class(failure), Class::Rejected, "{failure:?}");
        }
        for failure in &fatal {
            assert_eq!(class(failure), Class::Fatal, "{failure:?}");
        }
    }
}
