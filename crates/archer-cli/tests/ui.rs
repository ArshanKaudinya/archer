//! End-to-end checks of `archer ui` where it has no terminal: it prints what
//! `archer findings` prints, so it can be piped and scripted.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::ffi::OsStr;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use archer_core::finding::{
    self, Actor, Category, MinConfidence, NewFinding, Origin, Pass, Severity, Stored, Threshold,
    Verdict,
};
use archer_core::queue::{self, Enqueued, NewJob, Priority, Request, Target};
use archer_core::store::Store;
use archer_core::time::Timestamp;
use tempfile::TempDir;

const COMMIT: &str = "9fceb02d0ae598e95dc970b74767f19372d61af8";

/// A home, XDG directories and git repositories of its own for one test, removed when
/// dropped.
struct Sandbox {
    root: PathBuf,
    _dir: TempDir,
}

impl Sandbox {
    fn new(name: &str) -> Sandbox {
        let dir = tempfile::Builder::new().prefix(&format!("archer-ui-{name}-")).tempdir().unwrap();
        let root = fs::canonicalize(dir.path()).unwrap();
        fs::create_dir(root.join("home")).unwrap();
        Sandbox { root, _dir: dir }
    }

    fn git_repo(&self, name: &str) -> PathBuf {
        let dir = self.root.join(name);
        fs::create_dir_all(&dir).unwrap();
        let status = self.command("git", &dir).args(["init", "--quiet"]).status().unwrap();
        assert!(status.success(), "git init failed in {}", dir.display());
        dir
    }

    fn plain_dir(&self, name: &str) -> PathBuf {
        let dir = self.root.join(name);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// `program`, run in `dir`, seeing only this sandbox's home, XDG directories and
    /// repositories.
    fn command(&self, program: impl AsRef<OsStr>, dir: &Path) -> Command {
        let mut command = Command::new(program);
        command
            .current_dir(dir)
            .env("HOME", self.root.join("home"))
            .env("XDG_CONFIG_HOME", self.root.join("config"))
            .env("XDG_DATA_HOME", self.root.join("data"))
            .env("XDG_STATE_HOME", self.root.join("state"))
            .env("XDG_CACHE_HOME", self.root.join("cache"))
            .env("GIT_CEILING_DIRECTORIES", &self.root)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env_remove("GIT_DIR")
            .env_remove("GIT_WORK_TREE")
            .env_remove("GIT_COMMON_DIR")
            .env_remove("GIT_INDEX_FILE");
        command
    }

    /// `archer` run in `dir` with `args`, its stdin and stdout not a terminal.
    fn archer(&self, dir: &Path, args: &[&str]) -> Output {
        self.command(env!("CARGO_BIN_EXE_archer"), dir).args(args).output().unwrap()
    }

    fn store(&self) -> Store {
        let data = self.root.join("data").join("archer");
        fs::create_dir_all(&data).unwrap();
        Store::open(&data.join("archer.db")).unwrap()
    }
}

/// Stores one finding per `(severity, path, title)` as found by one review of `worktree`.
fn seed(store: &mut Store, worktree: &Path, findings: &[(Severity, &str, &str)]) {
    let now = Timestamp::now();
    let git_dir = fs::canonicalize(worktree.join(".git")).unwrap();
    let repo = queue::register_repo(store, &git_dir, now).unwrap();
    let job = NewJob {
        repo,
        worktree: worktree.to_path_buf(),
        target: Target::Commit(COMMIT.parse().unwrap()),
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
    | Enqueued::AlreadyDone(job)) = queue::enqueue(store, &job, now).unwrap();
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
    for &(severity, path, title) in findings {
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
        match finding::store(store, &origin, &new, &[], threshold, now).unwrap() {
            Stored::Inserted(_) => {}
            other => panic!("expected a new finding, got {other:?}"),
        }
    }
}

fn stdout(output: &Output) -> String {
    String::from_utf8(output.stdout.clone()).unwrap()
}

#[test]
fn without_a_terminal_it_prints_the_lines_archer_findings_prints() {
    let sandbox = Sandbox::new("lines");
    let repo = sandbox.git_repo("shop");
    let mut store = sandbox.store();
    seed(
        &mut store,
        &repo,
        &[
            (Severity::Low, "README.md", "Install step names the wrong binary"),
            (Severity::Critical, "auth/token.rs", "Token compared \u{1b}[2J in non-constant time"),
            (Severity::High, "payments/refund.py", "Refund can exceed the captured amount"),
        ],
    );
    let rejected = finding::list(&store, &finding::Filter::default()).unwrap()[2].id;
    finding::resolve(
        &mut store,
        rejected,
        Verdict::Rejected,
        "fine",
        Actor::User,
        None,
        Timestamp::now(),
    )
    .unwrap();

    let ui = sandbox.archer(&repo, &["ui"]);
    let findings = sandbox.archer(&repo, &["findings"]);

    assert!(ui.status.success(), "{ui:?}");
    assert_eq!(
        stdout(&ui),
        "#2  crit  auth/token.rs:88       Token compared \\u{001B}[2J in non-constant time\n\
         #3  high  payments/refund.py:88  Refund can exceed the captured amount\n"
    );
    assert_eq!(stdout(&ui), stdout(&findings));
}

#[test]
fn with_json_it_prints_archer_findings_json() {
    let sandbox = Sandbox::new("json");
    let repo = sandbox.git_repo("shop");
    seed(&mut sandbox.store(), &repo, &[(Severity::High, "src/lib.rs", "Off by one")]);

    let ui = sandbox.archer(&repo, &["ui", "--json"]);
    let findings = sandbox.archer(&repo, &["findings", "--json"]);

    assert!(ui.status.success(), "{ui:?}");
    let document: serde_json::Value = serde_json::from_slice(&ui.stdout).unwrap();
    assert_eq!(document["findings"][0]["title"], "Off by one");
    assert_eq!(ui.stdout, findings.stdout);
}

#[test]
fn without_a_database_it_says_there_are_no_reviews_and_creates_none() {
    let sandbox = Sandbox::new("empty");
    let repo = sandbox.git_repo("shop");

    let ui = sandbox.archer(&repo, &["ui"]);

    assert!(ui.status.success(), "{ui:?}");
    assert_eq!(
        stdout(&ui),
        "No reviews of this repository yet.\nRun `archer init` here so commits are reviewed.\n"
    );
    assert!(!sandbox.root.join("data").exists());
}

#[test]
fn outside_a_repository_it_fails_and_says_to_cd_into_one() {
    let sandbox = Sandbox::new("outside");
    let dir = sandbox.plain_dir("notes");

    let ui = sandbox.archer(&dir, &["ui"]);

    assert_eq!(ui.status.code(), Some(1));
    assert_eq!(
        String::from_utf8(ui.stderr).unwrap(),
        "archer: this directory is not in a git repository; cd into one to see its findings\n"
    );
}
