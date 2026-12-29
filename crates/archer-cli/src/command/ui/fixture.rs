//! Findings of one review of `/src/shop`, stored in a database of their own, for the tests of
//! the screen, its drawing and the changes it records.

use std::path::Path;

use archer_core::actionable::{self, Scope};
use archer_core::finding::{
    self, Category, Finding, FindingId, MinConfidence, NewFinding, Origin, Pass, Severity, Stored,
    Threshold,
};
use archer_core::queue::{self, Enqueued, JobId, NewJob, Priority, RepoId, Request, Target};
use archer_core::store::Store;
use archer_core::time::Timestamp;
use tempfile::TempDir;

const COMMIT: &str = "9fceb02d0ae598e95dc970b74767f19372d61af8";
pub(crate) const WORKTREE: &str = "/src/shop";

pub(crate) struct Fixture {
    dir: TempDir,
    pub(crate) repo: RepoId,
    pub(crate) ids: Vec<FindingId>,
}

impl Fixture {
    /// One finding per `(severity, path, title)`, at line 88, in that order.
    pub(crate) fn with(findings: &[(Severity, &str, &str)]) -> Fixture {
        let dir = TempDir::new().unwrap();
        let mut store = Store::open(&dir.path().join("archer.db")).unwrap();
        let now = Timestamp::now();
        let repo =
            queue::register_repo(&mut store, &Path::new(WORKTREE).join(".git"), now).unwrap();
        let job = enqueue(&mut store, repo, COMMIT);
        let origin = Origin {
            job,
            commit: Some(COMMIT.parse().unwrap()),
            model: "qwen2.5-coder:14b".to_owned(),
            prompt_version: 1,
        };
        let threshold = Threshold {
            min_severity: Severity::Low,
            min_confidence: MinConfidence::try_from(0.5).unwrap(),
        };
        let ids = findings
            .iter()
            .map(|&(severity, path, title)| {
                let new = NewFinding {
                    path: path.to_owned(),
                    line_start: 88,
                    line_end: 88,
                    pass: Pass::Correctness,
                    category: Category::Logic,
                    severity,
                    confidence: 0.8,
                    title: title.to_owned(),
                    body: format!("Why {title}."),
                    evidence: format!("evidence of {title}"),
                };
                match finding::store(&mut store, &origin, &new, &[], threshold, now).unwrap() {
                    Stored::Inserted(id) => id,
                    other => panic!("expected a new finding, got {other:?}"),
                }
            })
            .collect();
        Fixture { dir, repo, ids }
    }

    /// A job queued for `commit`, which holds no finding.
    pub(crate) fn job(&self, commit: &str) -> JobId {
        enqueue(&mut self.store(), self.repo, commit)
    }

    /// Another repository, which has no finding.
    pub(crate) fn register(&self, git_dir: &str) -> RepoId {
        queue::register_repo(&mut self.store(), Path::new(git_dir), Timestamp::now()).unwrap()
    }

    pub(crate) fn store(&self) -> Store {
        Store::open(&self.dir.path().join("archer.db")).unwrap()
    }

    /// The findings to act on, as `archer ui` reads them.
    pub(crate) fn findings(&self) -> Vec<Finding> {
        actionable::findings(&self.store(), Scope::Repository(self.repo), Timestamp::now()).unwrap()
    }
}

fn enqueue(store: &mut Store, repo: RepoId, commit: &str) -> JobId {
    let job = NewJob {
        repo,
        worktree: WORKTREE.into(),
        target: Target::Commit(commit.parse().unwrap()),
        priority: Priority::UserCommit,
        agent: None,
        session: None,
        transcript: None,
        requested: Request::Event,
    };
    let (Enqueued::New(job)
    | Enqueued::Requeued(job)
    | Enqueued::Merged(job)
    | Enqueued::Unchanged(job)
    | Enqueued::AlreadyDone(job)) = queue::enqueue(store, &job, Timestamp::now()).unwrap();
    job
}
