//! The findings to act on now: those nobody has given a verdict on yet. They are the open
//! and delivered ones, and the snoozed ones whose snooze has ended, which the engine opens
//! again on its next tick. An accepted finding is left out: its verdict is given, and the
//! fix it calls for is tracked by the finding becoming `fixed`.
//!
//! `archer findings`, `archer status`, the language server and the MCP server all choose
//! findings by default here, so that they agree.

use std::path::Path;

use rusqlite::params;

use crate::finding::{self, Filter, Finding, FindingError, State};
use crate::queue::RepoId;
use crate::store::{Store, StoreError};
use crate::time::Timestamp;

/// The states a finding to act on can be in. A snoozed one counts only once its snooze has
/// ended, which the store cannot filter on.
const STATES: [State; 3] = [State::Open, State::Delivered, State::Snoozed];

/// Whose findings to look at.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Scope<'a> {
    /// Every repository's.
    AllRepositories,
    /// One repository's, whichever worktree their review came from.
    Repository(RepoId),
    /// One repository's whose review came from the worktree at `root`.
    Worktree {
        /// The repository.
        repo: RepoId,
        /// The worktree's root, as reviews record it.
        root: &'a Path,
    },
}

/// The findings in `scope` to act on at `now`, as [`finding::list`] orders them: most
/// severe first, then most confident, then oldest.
///
/// # Errors
///
/// Fails if the database fails or a finding's row is malformed.
pub fn findings(
    store: &Store,
    scope: Scope<'_>,
    now: Timestamp,
) -> Result<Vec<Finding>, FindingError> {
    let mut found = in_scope(store, scope, &STATES)?;
    found.retain(|finding| !is_snooze_running(finding, now));
    Ok(found)
}

/// How many findings [`findings`] returns for the repository `repo`, counted without reading
/// them, because a shell prompt asks before every command.
///
/// # Errors
///
/// Fails if the database fails.
pub fn count(store: &Store, repo: RepoId, now: Timestamp) -> Result<usize, StoreError> {
    let sql = format!(
        "SELECT count(*) FROM findings
         WHERE repo_id = ?1 AND state IN ({})
           AND (state != '{}' OR snoozed_until IS NULL OR snoozed_until <= ?2)",
        finding::sql_list(&STATES),
        State::Snoozed
    );
    let count: i64 = store.read(|conn| {
        Ok(conn.query_row(&sql, params![repo.0, now.as_millis()], |row| row.get(0))?)
    })?;
    Ok(usize::try_from(count).unwrap_or(0))
}

/// How many findings of the repository `repo` are accepted as real bugs and not fixed yet,
/// which [`findings`] and [`count`] leave out.
///
/// # Errors
///
/// Fails if the database fails.
pub fn count_accepted(store: &Store, repo: RepoId) -> Result<usize, StoreError> {
    let count: i64 = store.read(|conn| {
        Ok(conn.query_row(
            "SELECT count(*) FROM findings WHERE repo_id = ?1 AND state = ?2",
            params![repo.0, State::Accepted.as_str()],
            |row| row.get(0),
        )?)
    })?;
    Ok(usize::try_from(count).unwrap_or(0))
}

/// How many reviews in `scope` are queued or running, and so may still add to [`findings`].
///
/// # Errors
///
/// Fails if the database fails.
pub fn reviews_to_come(store: &Store, scope: Scope<'_>) -> Result<usize, StoreError> {
    let (repo, worktree) = match scope {
        Scope::AllRepositories => (None, None),
        Scope::Repository(repo) => (Some(repo.0), None),
        Scope::Worktree { repo, root } => (Some(repo.0), Some(root.to_string_lossy())),
    };
    let count: i64 = store.read(|conn| {
        Ok(conn.query_row(
            "SELECT count(*) FROM jobs
             WHERE state IN ('queued', 'running') AND (?1 IS NULL OR repo_id = ?1)
               AND (?2 IS NULL OR worktree = ?2)",
            params![repo, worktree],
            |row| row.get(0),
        )?)
    })?;
    Ok(usize::try_from(count).unwrap_or(0))
}

/// When the first snooze in `scope` that is still running at `now` ends, which is when
/// [`findings`] next changes without a write to the database.
///
/// # Errors
///
/// Fails if the database fails or a finding's row is malformed.
pub fn next_snooze_end(
    store: &Store,
    scope: Scope<'_>,
    now: Timestamp,
) -> Result<Option<Timestamp>, FindingError> {
    Ok(in_scope(store, scope, &[State::Snoozed])?
        .iter()
        .filter(|finding| is_snooze_running(finding, now))
        .filter_map(|finding| finding.snoozed_until)
        .min())
}

/// Whether `finding` is snoozed and its snooze has not ended at `now`.
#[must_use]
pub fn is_snooze_running(finding: &Finding, now: Timestamp) -> bool {
    finding.state == State::Snoozed && finding.snoozed_until.is_some_and(|until| until > now)
}

fn in_scope(
    store: &Store,
    scope: Scope<'_>,
    states: &[State],
) -> Result<Vec<Finding>, FindingError> {
    let repo = match scope {
        Scope::AllRepositories => None,
        Scope::Repository(repo) | Scope::Worktree { repo, .. } => Some(repo),
    };
    let mut found = finding::list(store, &Filter { repo, states: states.to_vec(), limit: None })?;
    if let Scope::Worktree { root, .. } = scope {
        found.retain(|finding| finding.worktree == root);
    }
    Ok(found)
}

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};

    use rusqlite::params;

    use super::*;
    use crate::finding::{
        Category, FindingId, MinConfidence, NewFinding, Origin, Pass, Severity, Stored, Threshold,
    };
    use crate::git::CommitId;
    use crate::queue::{self, Enqueued, Job, NewJob, Priority, Request, Target};

    const T0: Timestamp = Timestamp::from_millis(1_765_532_461_000);
    const SHOP: &str = "/home/ana/src/shop";
    const SHOP_FEATURE: &str = "/home/ana/src/shop-feature";
    const BLOG: &str = "/home/ana/src/blog";

    fn at(seconds: i64) -> Timestamp {
        Timestamp::from_millis(T0.as_millis() + seconds * 1000)
    }

    fn register(store: &mut Store, worktree: &str) -> RepoId {
        queue::register_repo(store, &Path::new(worktree).join(".git"), T0).unwrap()
    }

    fn job(store: &mut Store, repo: RepoId, worktree: &str, target: char) -> Job {
        let new = NewJob {
            repo,
            worktree: PathBuf::from(worktree),
            target: Target::Commit(target.to_string().repeat(40).parse::<CommitId>().unwrap()),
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
        | Enqueued::AlreadyDone(id)) = queue::enqueue(store, &new, T0).unwrap();
        queue::get(store, id).unwrap().unwrap()
    }

    fn add(store: &mut Store, job: &Job, title: &str) -> FindingId {
        let origin =
            Origin { job: job.id, commit: None, model: "model".to_owned(), prompt_version: 1 };
        let new = NewFinding {
            path: "src/lib.rs".to_owned(),
            line_start: 1,
            line_end: 1,
            pass: Pass::Correctness,
            category: Category::Logic,
            severity: Severity::High,
            confidence: 0.9,
            title: title.to_owned(),
            body: format!("Why {title}."),
            evidence: format!("evidence of {title}"),
        };
        let threshold = Threshold {
            min_severity: Severity::Low,
            min_confidence: MinConfidence::try_from(0.5).unwrap(),
        };
        match finding::store(store, &origin, &new, &[], threshold, T0).unwrap() {
            Stored::Inserted(id) => id,
            other => panic!("expected a new finding, got {other:?}"),
        }
    }

    /// Puts finding `id` in `state` directly, as no single transition reaches every state.
    fn set_state(store: &mut Store, id: FindingId, state: State, snoozed_until: Option<Timestamp>) {
        store
            .write(|tx| {
                tx.execute(
                    "UPDATE findings SET state = ?2, snoozed_until = ?3 WHERE id = ?1",
                    params![id.0, state.as_str(), snoozed_until.map(Timestamp::as_millis)],
                )?;
                Ok(())
            })
            .unwrap();
    }

    fn titles(findings: &[Finding]) -> Vec<&str> {
        findings.iter().map(|found| found.title.as_str()).collect()
    }

    #[test]
    fn open_and_delivered_findings_are_to_act_on_and_verdicts_are_not() {
        let mut store = Store::open_in_memory().unwrap();
        let repo = register(&mut store, SHOP);
        let job = job(&mut store, repo, SHOP, 'a');
        for state in State::ALL {
            let id = add(&mut store, &job, state.as_str());
            set_state(&mut store, id, state, None);
        }

        let found = findings(&store, Scope::Repository(repo), at(0)).unwrap();

        // A snooze with no end is not running, so it counts as ended.
        assert_eq!(titles(&found), ["open", "delivered", "snoozed"]);
        assert_eq!(count_accepted(&store, repo).unwrap(), 1);
    }

    #[test]
    fn reviews_to_come_are_those_queued_or_running_in_the_scope() {
        let mut store = Store::open_in_memory().unwrap();
        let shop = register(&mut store, SHOP);
        let blog = register(&mut store, BLOG);
        let first = job(&mut store, shop, SHOP, 'a');
        job(&mut store, shop, SHOP_FEATURE, 'b');
        job(&mut store, blog, BLOG, 'c');
        let to_come = |store: &Store, scope| reviews_to_come(store, scope).unwrap();
        let here = Scope::Worktree { repo: shop, root: Path::new(SHOP) };
        assert_eq!(to_come(&store, Scope::AllRepositories), 3);
        assert_eq!(to_come(&store, Scope::Repository(shop)), 2);
        assert_eq!(to_come(&store, here), 1);

        let running = queue::claim_next(&mut store, T0).unwrap().unwrap();
        assert_eq!(running.id, first.id);
        assert_eq!(to_come(&store, here), 1, "while it runs");

        queue::complete(&mut store, first.id, T0).unwrap();
        assert_eq!(to_come(&store, here), 0);
    }

    #[test]
    fn a_snoozed_finding_is_to_act_on_from_the_moment_its_snooze_ends() {
        let mut store = Store::open_in_memory().unwrap();
        let repo = register(&mut store, SHOP);
        let job = job(&mut store, repo, SHOP, 'a');
        let id = add(&mut store, &job, "snoozed");
        set_state(&mut store, id, State::Snoozed, Some(at(60)));

        let before = findings(&store, Scope::Repository(repo), at(59)).unwrap();
        let when = findings(&store, Scope::Repository(repo), at(60)).unwrap();
        let after = findings(&store, Scope::Repository(repo), at(61)).unwrap();

        assert_eq!(titles(&before), Vec::<&str>::new());
        assert_eq!(titles(&when), ["snoozed"]);
        assert_eq!(titles(&after), ["snoozed"]);
    }

    #[test]
    fn open_delivered_and_resolved_findings_do_not_change_when_a_snooze_ends() {
        let mut store = Store::open_in_memory().unwrap();
        let repo = register(&mut store, SHOP);
        let job = job(&mut store, repo, SHOP, 'a');
        for state in [State::Open, State::Delivered, State::Accepted, State::Rejected] {
            let id = add(&mut store, &job, state.as_str());
            set_state(&mut store, id, state, None);
        }
        let snoozed = add(&mut store, &job, "snoozed");
        set_state(&mut store, snoozed, State::Snoozed, Some(at(60)));

        let before = findings(&store, Scope::Repository(repo), at(0)).unwrap();
        let after = findings(&store, Scope::Repository(repo), at(120)).unwrap();

        assert_eq!(titles(&before), ["open", "delivered"]);
        assert_eq!(titles(&after), ["open", "delivered", "snoozed"]);
    }

    #[test]
    fn the_count_is_of_the_findings_to_act_on_in_the_repository_at_that_time() {
        let mut store = Store::open_in_memory().unwrap();
        let repo = register(&mut store, SHOP);
        let shop = job(&mut store, repo, SHOP, 'a');
        for state in State::ALL {
            let id = add(&mut store, &shop, state.as_str());
            set_state(&mut store, id, state, None);
        }
        let running = add(&mut store, &shop, "snooze that ends");
        set_state(&mut store, running, State::Snoozed, Some(at(60)));
        let other_repo = register(&mut store, BLOG);
        let blog = job(&mut store, other_repo, BLOG, 'b');
        add(&mut store, &blog, "blog");

        for (now, expected) in [(at(59), 3), (at(60), 4), (at(61), 4)] {
            assert_eq!(count(&store, repo, now).unwrap(), expected);
            assert_eq!(findings(&store, Scope::Repository(repo), now).unwrap().len(), expected);
        }
    }

    #[test]
    fn a_worktree_sees_only_its_own_reviews_and_a_repository_sees_every_worktree() {
        let mut store = Store::open_in_memory().unwrap();
        let shop = register(&mut store, SHOP);
        let blog = register(&mut store, BLOG);
        let main = job(&mut store, shop, SHOP, 'a');
        let feature = job(&mut store, shop, SHOP_FEATURE, 'b');
        let elsewhere = job(&mut store, blog, BLOG, 'c');
        add(&mut store, &main, "main");
        add(&mut store, &feature, "feature");
        add(&mut store, &elsewhere, "blog");

        let worktree = Scope::Worktree { repo: shop, root: Path::new(SHOP_FEATURE) };
        let in_worktree = findings(&store, worktree, at(0)).unwrap();
        let in_repository = findings(&store, Scope::Repository(shop), at(0)).unwrap();
        let everywhere = findings(&store, Scope::AllRepositories, at(0)).unwrap();

        assert_eq!(titles(&in_worktree), ["feature"]);
        assert_eq!(titles(&in_repository), ["main", "feature"]);
        assert_eq!(titles(&everywhere), ["main", "feature", "blog"]);
    }

    #[test]
    fn the_next_snooze_end_is_the_earliest_running_one_in_scope() {
        let mut store = Store::open_in_memory().unwrap();
        let repo = register(&mut store, SHOP);
        let main = job(&mut store, repo, SHOP, 'a');
        let feature = job(&mut store, repo, SHOP_FEATURE, 'b');
        let ended = add(&mut store, &main, "ended");
        set_state(&mut store, ended, State::Snoozed, Some(at(10)));
        let later = add(&mut store, &main, "later");
        set_state(&mut store, later, State::Snoozed, Some(at(300)));
        let sooner = add(&mut store, &main, "sooner");
        set_state(&mut store, sooner, State::Snoozed, Some(at(120)));
        let other_worktree = add(&mut store, &feature, "other worktree");
        set_state(&mut store, other_worktree, State::Snoozed, Some(at(60)));

        let worktree = Scope::Worktree { repo, root: Path::new(SHOP) };

        assert_eq!(next_snooze_end(&store, worktree, at(30)).unwrap(), Some(at(120)));
        assert_eq!(next_snooze_end(&store, Scope::Repository(repo), at(30)).unwrap(), Some(at(60)));
        assert_eq!(next_snooze_end(&store, worktree, at(300)).unwrap(), None);
    }
}
