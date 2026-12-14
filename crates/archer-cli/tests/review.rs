//! End-to-end checks of `archer review`.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::fs::{self, DirBuilder};
use std::os::unix::fs::DirBuilderExt;
use std::os::unix::net::UnixListener;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicUsize, Ordering};

use archer_core::event::{Event, EventKind, ReviewTarget};
use archer_core::queue::{self, NewJob, Priority, Request, Target};
use archer_core::store::Store;
use archer_core::time::Timestamp;

/// What `archer review` prints when no engine answered its wake-up.
fn saved(target: &str) -> String {
    format!(
        "Saved the request. Archer will review {target} when it is running; start it with \
         `archer` if it isn't.\n"
    )
}

/// A git repository, a home and a state directory of its own, removed when dropped.
struct Sandbox {
    root: PathBuf,
}

impl Sandbox {
    fn new() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let name =
            format!("archer-r{}-{}", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed));
        let root = std::env::temp_dir().join(name);
        let _ = fs::remove_dir_all(&root);
        for dir in ["repo", "home", "d", "s"] {
            fs::create_dir_all(root.join(dir)).unwrap();
        }
        let sandbox = Self { root: fs::canonicalize(root).unwrap() };
        sandbox.git(&["init", "-q", "-b", "main"]);
        sandbox
    }

    fn repo(&self) -> PathBuf {
        self.root.join("repo")
    }

    fn commit(&self, message: &str) -> String {
        fs::write(self.repo().join("file.txt"), message).unwrap();
        self.git(&["add", "-A"]);
        self.git(&["commit", "-q", "-m", message]);
        self.git(&["rev-parse", "HEAD"])
    }

    fn git(&self, args: &[&str]) -> String {
        let output = Command::new("git")
            .args(args)
            .current_dir(self.repo())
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

    fn review(&self, args: &[&str]) -> Output {
        Command::new(env!("CARGO_BIN_EXE_archer"))
            .arg("review")
            .args(args)
            .current_dir(self.repo())
            .env("HOME", self.root.join("home"))
            .env("XDG_CONFIG_HOME", self.root.join("c"))
            .env("XDG_DATA_HOME", self.root.join("d"))
            .env("XDG_STATE_HOME", self.root.join("s"))
            .env("XDG_CACHE_HOME", self.root.join("k"))
            .env("GIT_CEILING_DIRECTORIES", &self.root)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env_remove("GIT_DIR")
            .env_remove("GIT_WORK_TREE")
            .output()
            .unwrap()
    }

    /// Records in Archer's database that `target` was reviewed, as the engine would.
    fn mark_reviewed(&self, target: Target) {
        let data = self.root.join("d/archer");
        fs::create_dir_all(&data).unwrap();
        let mut store = Store::open(&data.join("archer.db")).unwrap();
        let now = Timestamp::now();
        let git_dir = fs::canonicalize(self.repo().join(".git")).unwrap();
        let repo = queue::register_repo(&mut store, &git_dir, now).unwrap();
        let job = NewJob {
            repo,
            worktree: self.repo(),
            target,
            priority: Priority::UserCommit,
            agent: None,
            session: None,
            transcript: None,
            requested: Request::Event,
        };
        queue::enqueue(&mut store, &job, now).unwrap();
        let running = queue::claim_next(&mut store, now).unwrap().unwrap();
        queue::complete(&mut store, running.id, now).unwrap();
    }

    fn spooled(&self) -> Vec<Event> {
        let spool = self.root.join("s/archer/spool.jsonl");
        let text = fs::read_to_string(spool).unwrap_or_default();
        text.lines()
            .filter(|line| !line.is_empty())
            .map(|line| Event::from_line(line).unwrap())
            .collect()
    }
}

/// Listens on the socket the engine would use until dropped. A running engine takes each
/// connection as a wake-up; this one never accepts, which a client cannot tell apart.
fn fake_engine(state_home: &Path) -> UnixListener {
    let dir = state_home.join("archer");
    DirBuilder::new().recursive(true).mode(0o700).create(&dir).unwrap();
    let socket = dir.join("archer.sock");
    assert!(socket.as_os_str().len() < 104, "socket path too long: {}", socket.display());
    UnixListener::bind(&socket).unwrap()
}

impl Drop for Sandbox {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn stdout(output: &Output) -> String {
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    String::from_utf8(output.stdout.clone()).unwrap()
}

fn spooled_target(sandbox: &Sandbox) -> (ReviewTarget, bool) {
    let events = sandbox.spooled();
    assert_eq!(events.len(), 1, "{events:?}");
    assert_eq!(events[0].worktree(), sandbox.repo());
    let EventKind::Review { target, force } = events[0].kind() else {
        panic!("not a review: {:?}", events[0]);
    };
    (target.clone(), *force)
}

#[test]
fn a_review_of_head_is_spooled_for_that_commit() {
    let sandbox = Sandbox::new();
    let head = sandbox.commit("First");

    let output = sandbox.review(&["HEAD"]);

    assert_eq!(stdout(&output), saved(&head[..7]));
    let (target, force) = spooled_target(&sandbox);
    assert!(matches!(&target, ReviewTarget::Commit(id) if id.as_str() == head), "{target:?}");
    assert!(!force);
    assert!(!sandbox.root.join("d/archer/archer.db").exists(), "review created the database");
}

#[test]
fn a_range_is_spooled_with_both_ends_resolved() {
    let sandbox = Sandbox::new();
    let first = sandbox.commit("First");
    sandbox.commit("Second");
    let third = sandbox.commit("Third");

    let output = sandbox.review(&["main~2..", "--force"]);

    assert_eq!(stdout(&output), saved(&format!("{}..{}", &first[..7], &third[..7])));
    let (target, force) = spooled_target(&sandbox);
    assert!(
        matches!(&target, ReviewTarget::Range { base, head }
            if base.as_str() == first && head.as_str() == third),
        "{target:?}"
    );
    assert!(force);
}

#[test]
fn uncommitted_changes_are_spooled_as_a_worktree_review() {
    let sandbox = Sandbox::new();
    sandbox.commit("First");
    fs::write(sandbox.repo().join("new.txt"), "new").unwrap();

    let output = sandbox.review(&[]);

    assert_eq!(stdout(&output), saved("your uncommitted changes"));
    assert_eq!(spooled_target(&sandbox).0, ReviewTarget::Worktree);
}

#[test]
fn a_clean_worktree_has_nothing_to_review_and_sends_nothing() {
    let sandbox = Sandbox::new();
    sandbox.commit("First");

    let output = sandbox.review(&[]);

    assert_eq!(stdout(&output), "Nothing to review: no uncommitted changes.\n");
    assert_eq!(sandbox.spooled(), []);
}

#[test]
fn a_bad_revision_exits_1_naming_it_and_sends_nothing() {
    let sandbox = Sandbox::new();
    sandbox.commit("First");

    let output = sandbox.review(&["HEAD..no-such-branch"]);

    assert_eq!(output.status.code(), Some(1));
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert!(stderr.starts_with("archer: `no-such-branch` does not name a commit"), "{stderr}");
    assert_eq!(sandbox.spooled(), []);
}

#[test]
fn an_empty_range_is_refused() {
    let sandbox = Sandbox::new();
    sandbox.commit("First");

    let output = sandbox.review(&["HEAD..main"]);

    assert_eq!(output.status.code(), Some(1));
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert!(stderr.contains("`HEAD..main` is an empty range"), "{stderr}");
}

#[test]
fn outside_a_repository_exits_1() {
    let sandbox = Sandbox::new();
    fs::remove_dir_all(sandbox.repo().join(".git")).unwrap();

    let output = sandbox.review(&["HEAD"]);

    assert_eq!(output.status.code(), Some(1));
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert!(stderr.contains("is not a directory inside a git worktree"), "{stderr}");
}

#[test]
fn json_output_names_the_target_and_where_it_went() {
    let sandbox = Sandbox::new();
    let first = sandbox.commit("First");
    let second = sandbox.commit("Second");

    let commit: serde_json::Value =
        serde_json::from_str(&stdout(&sandbox.review(&["--json", "HEAD"]))).unwrap();
    let range: serde_json::Value =
        serde_json::from_str(&stdout(&sandbox.review(&["--json", "HEAD~1..HEAD"]))).unwrap();
    let nothing: serde_json::Value =
        serde_json::from_str(&stdout(&sandbox.review(&["--json"]))).unwrap();

    assert_eq!(
        commit,
        serde_json::json!({ "v": 1, "target": { "commit": second }, "engine": "no_answer" })
    );
    assert_eq!(
        range,
        serde_json::json!({
            "v": 1,
            "target": { "range": { "base": first, "head": second } },
            "engine": "no_answer"
        })
    );
    assert_eq!(
        nothing,
        serde_json::json!({ "v": 1, "target": { "worktree": null }, "nothing_to_review": true })
    );
}

#[test]
fn json_output_spells_the_target_as_the_spooled_event_does() {
    let sandbox = Sandbox::new();
    sandbox.commit("First");
    sandbox.commit("Second");
    fs::write(sandbox.repo().join("file.txt"), "uncommitted").unwrap();

    let printed: Vec<serde_json::Value> =
        [&["--json", "HEAD"][..], &["--json", "HEAD~1..HEAD"], &["--json"]]
            .into_iter()
            .map(|args| serde_json::from_str(&stdout(&sandbox.review(args))).unwrap())
            .collect();

    let spool = fs::read_to_string(sandbox.root.join("s/archer/spool.jsonl")).unwrap();
    let spooled: Vec<serde_json::Value> = spool
        .lines()
        .filter(|line| !line.is_empty())
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(spooled.len(), 3, "{spool}");
    for (printed, spooled) in printed.iter().zip(&spooled) {
        assert_eq!(printed["target"], spooled["target"]);
    }
    assert_eq!(printed[2]["target"], serde_json::json!({ "worktree": null }));
}

#[test]
fn json_errors_are_printed_as_json() {
    let sandbox = Sandbox::new();
    sandbox.commit("First");

    let output = sandbox.review(&["--json", "no-such-branch"]);

    assert_eq!(output.status.code(), Some(1));
    let error: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert!(error["error"]["message"].as_str().unwrap().contains("no-such-branch"), "{error}");
}

#[test]
fn a_review_that_wakes_a_running_engine_is_reported_as_sent() {
    let sandbox = Sandbox::new();
    let head = sandbox.commit("First");
    let _engine = fake_engine(&sandbox.root.join("s"));

    let output = sandbox.review(&["HEAD"]);

    assert_eq!(stdout(&output), format!("Sent {} to Archer for review.\n", &head[..7]));
    let (target, force) = spooled_target(&sandbox);
    assert!(matches!(&target, ReviewTarget::Commit(id) if id.as_str() == head), "{target:?}");
    assert!(!force);
    let as_json = sandbox.review(&["--json", "HEAD"]);
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&stdout(&as_json)).unwrap(),
        serde_json::json!({ "v": 1, "target": { "commit": head }, "engine": "woken" })
    );
}

#[test]
fn a_commit_already_reviewed_is_not_sent_again_unless_forced() {
    let sandbox = Sandbox::new();
    let first = sandbox.commit("First");
    let second = sandbox.commit("Second");
    sandbox.mark_reviewed(Target::Commit(first.parse().unwrap()));

    let text = sandbox.review(&["HEAD~1"]);
    let as_json = sandbox.review(&["--json", &first]);

    assert_eq!(
        stdout(&text),
        format!("{} was already reviewed. Add --force to review it again.\n", &first[..7])
    );
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&stdout(&as_json)).unwrap(),
        serde_json::json!({ "v": 1, "target": { "commit": first }, "already_reviewed": true })
    );
    assert_eq!(sandbox.spooled(), []);

    assert_eq!(stdout(&sandbox.review(&["HEAD"])), saved(&second[..7]));
    assert_eq!(stdout(&sandbox.review(&["--force", "HEAD~1"])), saved(&first[..7]));
    let spooled: Vec<String> = sandbox
        .spooled()
        .iter()
        .map(|event| match event.kind() {
            EventKind::Review { target: ReviewTarget::Commit(id), .. } => id.as_str().to_owned(),
            other => panic!("not a review of a commit: {other:?}"),
        })
        .collect();
    assert_eq!(spooled, [second, first]);
}

#[test]
fn a_range_already_reviewed_is_not_sent_again() {
    let sandbox = Sandbox::new();
    let first = sandbox.commit("First");
    let second = sandbox.commit("Second");
    sandbox.mark_reviewed(Target::Range {
        base: first.parse().unwrap(),
        head: second.parse().unwrap(),
    });

    let output = sandbox.review(&["HEAD~1..HEAD"]);

    assert_eq!(
        stdout(&output),
        format!(
            "{}..{} was already reviewed. Add --force to review it again.\n",
            &first[..7],
            &second[..7]
        )
    );
    assert_eq!(sandbox.spooled(), []);
}
