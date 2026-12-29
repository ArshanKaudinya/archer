//! Joining queued commits into one range, so that reviews keep up with an agent that
//! commits faster than a review finishes.

use std::collections::HashMap;

use super::repository;
use crate::git::CommitId;
use crate::queue::{self, Job, JobId, QueueError, Target};
use crate::store::Store;
use crate::time::Timestamp;

/// A range joins at most this many commits, so that it stays one change of a size a
/// reviewer takes in at once, and its findings arrive while the agent still remembers it.
const MAX_COMMITS_PER_RANGE: usize = 10;

/// A range job that replaced commit jobs.
#[derive(Debug, PartialEq, Eq)]
pub(super) struct Joined {
    /// The range's job, running.
    pub(crate) range: Job,
    /// How many commit jobs it replaced, the claimed one included.
    pub(crate) commits: usize,
}

/// When `claimed` is a running commit job and other commits of its worktree, agent and
/// session wait in the queue, replaces those on its single-parent chain, and it, with one
/// running range job. Returns `None`, changing nothing, when there is nothing to
/// join or git cannot say how the commits are related: the claimed job then runs alone.
///
/// # Errors
///
/// Fails if the database fails.
pub(super) fn join_queued_commits(
    store: &mut Store,
    claimed: &Job,
    now: Timestamp,
) -> Result<Option<Joined>, QueueError> {
    let Target::Commit(commit) = &claimed.target else {
        return Ok(None);
    };
    let waiting = queue::joinable_commits(store, claimed, now)?;
    if waiting.is_empty() {
        return Ok(None);
    }
    let mut commits: Vec<CommitId> = waiting.iter().map(|(_, commit)| commit.clone()).collect();
    commits.push(commit.clone());
    let Ok(repo) = repository::open(store, claimed) else {
        return Ok(None);
    };
    let Ok(parents) = repo.parents(&commits) else {
        return Ok(None);
    };
    let Some(chain) = single_parent_chain(commit, &parents, MAX_COMMITS_PER_RANGE) else {
        return Ok(None);
    };
    let joined: Vec<JobId> = waiting
        .iter()
        .filter(|(_, waiting)| chain.commits.contains(waiting))
        .map(|(id, _)| *id)
        .collect();
    let Some(head) = chain.commits.last().cloned() else {
        return Ok(None);
    };
    let range = queue::join_into_range(store, claimed, &joined, chain.base, head, now)?;
    Ok(range.map(|range| Joined { range, commits: chain.commits.len() }))
}

/// Commits that follow one another, each the only parent of the next.
#[derive(Debug, PartialEq, Eq)]
struct Chain {
    /// The only parent of the oldest commit.
    base: CommitId,
    /// Oldest first.
    commits: Vec<CommitId>,
}

/// The chain through `claimed` of at most `max` of the commits in `parents`, in which each
/// commit is the only parent of the next and the next is its only child among `parents`,
/// extended towards older commits first. `None` when it would hold fewer than two commits.
/// A merge commit, or a root commit with no parent to be the base, belongs to no chain, and
/// a commit with two children among `parents` ends it, because a range follows only one
/// branch. So the chains do not depend on which of their commits is claimed.
fn single_parent_chain(
    claimed: &CommitId,
    parents: &HashMap<CommitId, Vec<CommitId>>,
    max: usize,
) -> Option<Chain> {
    let only_parent = |commit: &CommitId| match parents.get(commit).map(Vec::as_slice) {
        Some([parent]) => Some(parent),
        _ => None,
    };
    let mut children: HashMap<&CommitId, Vec<&CommitId>> = HashMap::new();
    for commit in parents.keys() {
        if let Some(parent) = only_parent(commit) {
            children.entry(parent).or_default().push(commit);
        }
    }
    let only_child = |commit: &CommitId| match children.get(commit).map(Vec::as_slice) {
        Some([child]) => Some(*child),
        _ => None,
    };
    let linked_parent = |commit: &CommitId| {
        only_parent(commit)
            .filter(|parent| only_parent(parent).is_some() && only_child(parent) == Some(commit))
    };
    only_parent(claimed)?;
    let mut older = Vec::new();
    let mut oldest = claimed;
    while older.len() + 1 < max {
        let Some(parent) = linked_parent(oldest) else { break };
        older.push(parent);
        oldest = parent;
    }
    let mut commits: Vec<CommitId> = older.into_iter().rev().cloned().collect();
    commits.push(claimed.clone());
    let mut newest = claimed;
    while commits.len() < max {
        let Some(child) = only_child(newest) else { break };
        commits.push(child.clone());
        newest = child;
    }
    if commits.len() < 2 {
        return None;
    }
    let base = only_parent(oldest)?.clone();
    Some(Chain { base, commits })
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::{Path, PathBuf};
    use std::process::Command;
    use std::time::Duration;

    use tempfile::TempDir;

    use super::*;
    use crate::agent::Agent;
    use crate::queue::{Enqueued, JobState, NewJob, Priority, RepoId, Request};

    const T0: Timestamp = Timestamp::from_millis(1_765_532_461_000);

    fn id(c: char) -> CommitId {
        c.to_string().repeat(40).parse().unwrap()
    }

    /// `(commit, parents)` pairs as git would report them.
    fn graph(edges: &[(char, &str)]) -> HashMap<CommitId, Vec<CommitId>> {
        edges
            .iter()
            .map(|&(commit, parents)| (id(commit), parents.chars().map(id).collect()))
            .collect()
    }

    fn chain_of(claimed: char, edges: &[(char, &str)], max: usize) -> Option<(char, String)> {
        let chain = single_parent_chain(&id(claimed), &graph(edges), max)?;
        let first = |commit: &CommitId| commit.as_str().chars().next().unwrap();
        Some((first(&chain.base), chain.commits.iter().map(first).collect()))
    }

    #[test]
    fn a_chain_runs_from_the_base_through_each_child_in_turn() {
        let edges = [('b', "a"), ('c', "b"), ('d', "c")];

        assert_eq!(chain_of('b', &edges, 10), Some(('a', "bcd".to_owned())));
        assert_eq!(chain_of('d', &edges, 10), Some(('a', "bcd".to_owned())), "older ones too");
        assert_eq!(chain_of('b', &[('b', "a")], 10), None, "one commit is no range");
    }

    #[test]
    fn a_gap_a_merge_a_root_or_a_fork_ends_the_chain() {
        assert_eq!(chain_of('b', &[('b', "a"), ('c', "b"), ('e', "d")], 10).unwrap().1, "bc");
        assert_eq!(chain_of('b', &[('b', "a"), ('c', "b"), ('d', "c9")], 10).unwrap().1, "bc");
        assert_eq!(chain_of('d', &[('b', "a"), ('c', "b9"), ('d', "c")], 10), None);
        assert_eq!(
            chain_of('b', &[('a', ""), ('b', "a"), ('c', "b")], 10).unwrap(),
            ('a', "bc".to_owned())
        );
        assert_eq!(chain_of('a', &[('a', ""), ('b', "a")], 10), None);
        assert_eq!(chain_of('b', &[('b', "a"), ('c', "b"), ('d', "b")], 10), None);
        assert_eq!(
            chain_of('a', &[('a', "0"), ('b', "a"), ('c', "b"), ('d', "b")], 10).unwrap().1,
            "ab"
        );
    }

    #[test]
    fn a_fork_ends_the_chain_whichever_commit_is_claimed() {
        let fork_at_a = [('a', "0"), ('b', "a"), ('c', "a")];
        for claimed in ['a', 'b', 'c'] {
            assert_eq!(chain_of(claimed, &fork_at_a, 10), None, "claimed {claimed}");
        }
        let fork_at_b = [('a', "0"), ('b', "a"), ('c', "b"), ('d', "b")];
        for claimed in ['a', 'b'] {
            assert_eq!(chain_of(claimed, &fork_at_b, 10), Some(('0', "ab".to_owned())));
        }
        for claimed in ['c', 'd'] {
            assert_eq!(chain_of(claimed, &fork_at_b, 10), None, "claimed {claimed}");
        }
    }

    #[test]
    fn a_chain_holds_at_most_the_cap_older_commits_first() {
        let edges = [('b', "a"), ('c', "b"), ('d', "c"), ('e', "d")];

        assert_eq!(chain_of('b', &edges, 3), Some(('a', "bcd".to_owned())));
        assert_eq!(chain_of('d', &edges, 3), Some(('a', "bcd".to_owned())));
        assert_eq!(chain_of('e', &edges, 2), Some(('c', "de".to_owned())));
    }

    fn git(dir: &Path, args: &[&str]) -> String {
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

    /// A repository with a first commit, the base, and a queue whose repository it is.
    struct Setting {
        _dir: TempDir,
        worktree: PathBuf,
        base: CommitId,
        store: Store,
        repo: RepoId,
    }

    impl Setting {
        fn new() -> Self {
            let dir = TempDir::new().unwrap();
            let worktree = fs::canonicalize(dir.path()).unwrap();
            git(&worktree, &["init", "-q", "-b", "main"]);
            let mut setting = Self {
                _dir: dir,
                base: id('0'),
                store: Store::open_in_memory().unwrap(),
                repo: RepoId(0),
                worktree,
            };
            setting.base = setting.commit("Base");
            setting.repo =
                queue::register_repo(&mut setting.store, &setting.worktree.join(".git"), T0)
                    .unwrap();
            setting
        }

        fn commit(&self, message: &str) -> CommitId {
            git(&self.worktree, &["commit", "-q", "--allow-empty", "-m", message]);
            git(&self.worktree, &["rev-parse", "HEAD"]).parse().unwrap()
        }

        fn job(&self, commit: &CommitId) -> NewJob {
            NewJob {
                repo: self.repo,
                worktree: self.worktree.clone(),
                target: Target::Commit(commit.clone()),
                priority: Priority::AgentCommit,
                agent: Some(Agent::Claude),
                session: Some("s1".to_owned()),
                transcript: Some(PathBuf::from("/home/ana/.claude/s1.jsonl")),
                requested: Request::Event,
            }
        }

        fn enqueue(&mut self, job: &NewJob) -> JobId {
            let (Enqueued::New(id)
            | Enqueued::Requeued(id)
            | Enqueued::Merged(id)
            | Enqueued::Unchanged(id)
            | Enqueued::AlreadyDone(id)) = queue::enqueue(&mut self.store, job, T0).unwrap();
            id
        }

        /// Claims the next job, as the worker does, and joins what it can into it.
        fn claim_and_join(&mut self) -> (Job, Option<Joined>) {
            let claimed = queue::claim_next(&mut self.store, T0).unwrap().unwrap();
            let joined = join_queued_commits(&mut self.store, &claimed, T0).unwrap();
            (claimed, joined)
        }

        fn state(&self, job: JobId) -> JobState {
            queue::get(&self.store, job).unwrap().unwrap().state
        }
    }

    #[test]
    fn three_queued_commits_on_one_chain_become_one_range_when_the_first_is_claimed() {
        let mut setting = Setting::new();
        let commits: Vec<CommitId> =
            ["One", "Two", "Three"].into_iter().map(|message| setting.commit(message)).collect();
        let jobs: Vec<JobId> =
            commits.iter().map(|commit| setting.enqueue(&setting.job(commit))).collect();

        let (claimed, joined) = setting.claim_and_join();

        assert_eq!(claimed.id, jobs[0]);
        let joined = joined.unwrap();
        assert_eq!(joined.commits, 3);
        assert_eq!(
            joined.range.target,
            Target::Range { base: setting.base.clone(), head: commits[2].clone() }
        );
        assert_eq!(joined.range.state, JobState::Running);
        let reason = format!(
            "reviewed as part of the range {}..{}",
            &setting.base.as_str()[..7],
            &commits[2].as_str()[..7]
        );
        for job in jobs {
            let cancelled = queue::get(&setting.store, job).unwrap().unwrap();
            assert_eq!(cancelled.state, JobState::Cancelled);
            assert_eq!(cancelled.error.as_deref(), Some(reason.as_str()));
        }
    }

    #[test]
    fn commits_of_another_session_or_worktree_or_retrying_are_not_joined() {
        let mut setting = Setting::new();
        let first = setting.commit("One");
        let others: Vec<CommitId> =
            ["Two", "Three", "Four"].into_iter().map(|message| setting.commit(message)).collect();
        setting.enqueue(&setting.job(&first));
        let other_session =
            setting.enqueue(&NewJob { session: Some("s2".to_owned()), ..setting.job(&others[0]) });
        let other_worktree = setting.enqueue(&NewJob {
            worktree: PathBuf::from("/src/shop-feature"),
            ..setting.job(&others[1])
        });
        let retrying = setting.enqueue(&setting.job(&others[2]));
        setting
            .store
            .write(|tx| {
                tx.execute(
                    "UPDATE jobs SET next_attempt_at = ?2 WHERE id = ?1",
                    rusqlite::params![retrying.0, T0.as_millis() + 5_000],
                )?;
                Ok(())
            })
            .unwrap();

        let (claimed, joined) = setting.claim_and_join();

        assert_eq!(joined, None);
        assert_eq!(setting.state(claimed.id), JobState::Running);
        for job in [other_session, other_worktree, retrying] {
            assert_eq!(setting.state(job), JobState::Queued);
        }
    }

    #[test]
    fn the_commits_of_a_range_the_model_server_keeps_failing_are_each_reviewed_alone() {
        let mut setting = Setting::new();
        for message in ["One", "Two", "Three", "Four"] {
            let commit = setting.commit(message);
            setting.enqueue(&setting.job(&commit));
        }
        let mut now = T0;
        let mut runs = 0;
        let mut failed = Vec::new();

        while let Some(claimed) = queue::claim_next(&mut setting.store, now).unwrap() {
            let joined = join_queued_commits(&mut setting.store, &claimed, now).unwrap();
            let job = joined.map_or(claimed, |joined| joined.range);
            runs += 1;
            if queue::retry_model_failure(&mut setting.store, job.id, "HTTP status 500", now)
                .unwrap()
                .is_none()
            {
                failed.push(job.target);
            }
            now = now.saturating_add(Duration::from_secs(3600));
        }

        let ranges = failed.iter().filter(|target| matches!(target, Target::Range { .. })).count();
        assert_eq!((ranges, failed.len(), runs), (1, 5, 40), "{failed:?}");
    }

    #[test]
    fn a_merge_commit_or_a_commit_after_a_gap_is_not_joined() {
        let mut setting = Setting::new();
        let one = setting.commit("One");
        git(&setting.worktree, &["checkout", "-q", "-b", "topic"]);
        setting.commit("Topic");
        git(&setting.worktree, &["checkout", "-q", "main"]);
        let two = setting.commit("Two");
        git(&setting.worktree, &["merge", "-q", "--no-ff", "-m", "Merge topic", "topic"]);
        let merge: CommitId = git(&setting.worktree, &["rev-parse", "HEAD"]).parse().unwrap();
        setting.commit("Not queued");
        let after_gap = setting.commit("After the gap");
        for commit in [&one, &two, &merge, &after_gap] {
            setting.enqueue(&setting.job(commit));
        }

        let (_, joined) = setting.claim_and_join();

        let joined = joined.unwrap();
        assert_eq!(joined.range.target, Target::Range { base: setting.base.clone(), head: two });
        assert_eq!(joined.commits, 2);
        let rest = queue::joinable_commits(&setting.store, &joined.range, T0).unwrap();
        let left: Vec<CommitId> = rest.into_iter().map(|(_, commit)| commit).collect();
        assert_eq!(left, [merge, after_gap]);
    }

    #[test]
    fn at_most_the_cap_of_commits_are_joined() {
        let mut setting = Setting::new();
        let commits: Vec<CommitId> =
            (0..=MAX_COMMITS_PER_RANGE).map(|n| setting.commit(&format!("Commit {n}"))).collect();
        for commit in &commits {
            setting.enqueue(&setting.job(commit));
        }

        let (_, joined) = setting.claim_and_join();

        let joined = joined.unwrap();
        assert_eq!(joined.commits, MAX_COMMITS_PER_RANGE);
        assert_eq!(
            joined.range.target,
            Target::Range {
                base: setting.base.clone(),
                head: commits[MAX_COMMITS_PER_RANGE - 1].clone()
            }
        );
        let rest = queue::joinable_commits(&setting.store, &joined.range, T0).unwrap();
        assert_eq!(rest, [(rest[0].0, commits[MAX_COMMITS_PER_RANGE].clone())]);
    }

    #[test]
    fn a_range_or_snapshot_job_is_never_joined() {
        let mut setting = Setting::new();
        let one = setting.commit("One");
        let two = setting.commit("Two");
        setting.enqueue(&NewJob {
            target: Target::Range { base: setting.base.clone(), head: one.clone() },
            ..setting.job(&one)
        });
        setting.enqueue(&setting.job(&two));

        let (claimed, joined) = setting.claim_and_join();

        assert!(matches!(claimed.target, Target::Range { .. }));
        assert_eq!(joined, None);
    }
}
