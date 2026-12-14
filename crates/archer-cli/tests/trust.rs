//! End-to-end checks of `archer trust`.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicUsize, Ordering};

use archer_core::git::Repo;
use archer_core::queue;
use archer_core::store::Store;
use archer_core::time::Timestamp;
use archer_core::trust;
use serde_json::{Value, json};

const GRANTED: &str = "Archer will run this repository's own tools (eslint, tsc, clippy) when it \
                       builds review context. They run code from the repository. Undo with \
                       `archer trust --revoke`.\n";

/// A git repository and Archer directories of its own, removed when dropped.
struct Sandbox {
    root: PathBuf,
}

impl Sandbox {
    fn new() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let name =
            format!("archer-t{}-{}", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed));
        let root = std::env::temp_dir().join(name);
        let _ = fs::remove_dir_all(&root);
        for dir in ["repo", "home", "c", "d", "s"] {
            fs::create_dir_all(root.join(dir)).unwrap();
        }
        let sandbox = Self { root: fs::canonicalize(root).unwrap() };
        sandbox.git(&["init", "-q", "-b", "main"]);
        sandbox
    }

    fn repo(&self) -> PathBuf {
        self.root.join("repo")
    }

    fn git_dir(&self) -> String {
        self.repo().join(".git").to_str().unwrap().to_owned()
    }

    fn database(&self) -> PathBuf {
        self.root.join("d/archer/archer.db")
    }

    fn git(&self, args: &[&str]) {
        let output = Command::new("git")
            .args(args)
            .current_dir(self.repo())
            .env("GIT_CEILING_DIRECTORIES", &self.root)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_AUTHOR_NAME", "Ada Author")
            .env("GIT_AUTHOR_EMAIL", "ada@example.com")
            .env("GIT_COMMITTER_NAME", "Ada Author")
            .env("GIT_COMMITTER_EMAIL", "ada@example.com")
            .env_remove("GIT_DIR")
            .env_remove("GIT_WORK_TREE")
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }

    fn archer_in(&self, dir: &Path, args: &[&str]) -> Output {
        Command::new(env!("CARGO_BIN_EXE_archer"))
            .args(args)
            .current_dir(dir)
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

    fn trust(&self, args: &[&str]) -> String {
        let args: Vec<&str> = std::iter::once("trust").chain(args.iter().copied()).collect();
        stdout(&self.archer_in(&self.repo(), &args))
    }

    fn trust_json(&self, args: &[&str]) -> Value {
        let args: Vec<&str> = ["trust", "--json"].into_iter().chain(args.iter().copied()).collect();
        serde_json::from_str(&stdout(&self.archer_in(&self.repo(), &args))).unwrap()
    }

    /// Records the repository as trusted since `at`, as an earlier `archer trust` would.
    fn trust_since(&self, at: Timestamp) {
        fs::create_dir_all(self.database().parent().unwrap()).unwrap();
        let mut store = Store::open(&self.database()).unwrap();
        let repo = Repo::discover(&self.repo()).unwrap();
        let id = queue::register_repo(&mut store, repo.common_dir(), at).unwrap();
        trust::grant(&mut store, id, &repo, at).unwrap();
    }
}

impl Drop for Sandbox {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn stdout(output: &Output) -> String {
    assert_eq!(output.status.code(), Some(0), "{}", String::from_utf8_lossy(&output.stderr));
    assert_eq!(String::from_utf8_lossy(&output.stderr), "");
    String::from_utf8(output.stdout.clone()).unwrap()
}

#[test]
fn trust_says_what_it_allows_and_a_second_trust_says_since_when() {
    let sandbox = Sandbox::new();

    let first = sandbox.trust(&[]);
    let second = sandbox.trust(&[]);

    assert_eq!(first, GRANTED);
    let since = second
        .strip_prefix("This repository is already trusted, since ")
        .and_then(|rest| rest.strip_suffix(".\n"))
        .unwrap_or_else(|| panic!("{second}"));
    assert!(since.len() == 10 && since.chars().all(|c| c.is_ascii_digit() || c == '-'), "{second}");
}

#[test]
fn an_earlier_trust_is_dated_in_utc() {
    let sandbox = Sandbox::new();
    sandbox.trust_since(Timestamp::from_millis(1_765_532_400_000));

    assert_eq!(sandbox.trust(&[]), "This repository is already trusted, since 2025-12-12.\n");
}

#[test]
fn trust_as_json_twice_keeps_the_first_time() {
    let sandbox = Sandbox::new();
    let before = Timestamp::now().as_millis();

    let first = sandbox.trust_json(&[]);
    let second = sandbox.trust_json(&[]);

    let since = first["since"].as_i64().unwrap();
    assert!(since >= before, "{first}");
    let git_dir = sandbox.git_dir();
    assert_eq!(
        first,
        json!({ "v": 1, "git_dir": git_dir, "trusted": true, "since": since, "changed": true })
    );
    assert_eq!(
        second,
        json!({ "v": 1, "git_dir": git_dir, "trusted": true, "since": since, "changed": false })
    );
}

#[test]
fn revoke_takes_trust_back_and_a_second_revoke_says_it_was_not_trusted() {
    let sandbox = Sandbox::new();
    sandbox.trust(&[]);

    let first = sandbox.trust(&["--revoke"]);
    let second = sandbox.trust(&["--revoke"]);

    assert_eq!(first, "Archer will no longer run this repository's own tools.\n");
    assert_eq!(second, "This repository was not trusted.\n");
    assert_eq!(sandbox.trust(&[]), GRANTED);
}

#[test]
fn revoke_as_json_twice_changes_only_once() {
    let sandbox = Sandbox::new();
    sandbox.trust(&[]);

    let first = sandbox.trust_json(&["--revoke"]);
    let second = sandbox.trust_json(&["--revoke"]);

    let git_dir = sandbox.git_dir();
    assert_eq!(
        first,
        json!({ "v": 1, "git_dir": git_dir, "trusted": false, "since": null, "changed": true })
    );
    assert_eq!(
        second,
        json!({ "v": 1, "git_dir": git_dir, "trusted": false, "since": null, "changed": false })
    );
}

#[test]
fn revoke_with_no_database_creates_none() {
    let sandbox = Sandbox::new();

    assert_eq!(sandbox.trust(&["--revoke"]), "This repository was not trusted.\n");
    assert_eq!(fs::read_dir(sandbox.root.join("d")).unwrap().count(), 0);
}

#[test]
fn every_worktree_and_subdirectory_of_a_repository_shares_its_trust() {
    let sandbox = Sandbox::new();
    sandbox.git(&["commit", "-q", "--allow-empty", "-m", "First"]);
    sandbox.git(&["worktree", "add", "-q", "../linked"]);
    let subdirectory = sandbox.repo().join("src");
    fs::create_dir(&subdirectory).unwrap();

    assert_eq!(stdout(&sandbox.archer_in(&subdirectory, &["trust"])), GRANTED);
    let from_linked = stdout(&sandbox.archer_in(&sandbox.root.join("linked"), &["trust"]));

    assert!(from_linked.starts_with("This repository is already trusted, since "), "{from_linked}");
}

#[test]
fn trust_as_json_names_the_same_git_directory_from_every_worktree() {
    let sandbox = Sandbox::new();
    sandbox.git(&["commit", "-q", "--allow-empty", "-m", "First"]);
    sandbox.git(&["worktree", "add", "-q", "../linked"]);

    let from_main = sandbox.trust_json(&[]);
    let from_linked: Value = serde_json::from_str(&stdout(
        &sandbox.archer_in(&sandbox.root.join("linked"), &["trust", "--json"]),
    ))
    .unwrap();

    assert_eq!(from_main["git_dir"], sandbox.git_dir());
    assert_eq!(from_linked["git_dir"], sandbox.git_dir());
    assert_eq!(from_linked["changed"], false);
}

#[test]
fn trust_outside_a_repository_fails_and_says_why() {
    let sandbox = Sandbox::new();
    let outside = sandbox.root.join("home");

    let text = sandbox.archer_in(&outside, &["trust"]);
    let json = sandbox.archer_in(&outside, &["trust", "--json"]);

    assert_eq!(text.status.code(), Some(1));
    let stderr = String::from_utf8(text.stderr).unwrap();
    assert!(
        stderr.starts_with("archer: ")
            && stderr.contains("is not a directory inside a git worktree"),
        "{stderr}"
    );
    assert_eq!(json.status.code(), Some(1));
    let error: Value = serde_json::from_slice(&json.stdout).unwrap();
    assert_eq!(error["v"], 1);
    assert!(
        error["error"]["message"].as_str().unwrap().contains("is not a directory inside"),
        "{error}"
    );
    assert_eq!(fs::read_dir(sandbox.root.join("d")).unwrap().count(), 0);
}

#[test]
fn trust_in_a_folder_that_borrows_another_repositorys_git_directory_fails_and_says_why() {
    let sandbox = Sandbox::new();
    sandbox.git(&["commit", "-q", "--allow-empty", "-m", "First"]);
    sandbox.trust(&[]);
    let borrower = sandbox.root.join("borrower");
    fs::create_dir(&borrower).unwrap();
    let gitdir = format!("gitdir: {}\n", sandbox.repo().join(".git").display());
    fs::write(borrower.join(".git"), gitdir).unwrap();

    let output = sandbox.archer_in(&borrower, &["trust"]);

    assert_eq!(output.status.code(), Some(1));
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert!(stderr.contains("is not a worktree of the repository"), "{stderr}");
    let from_repo = sandbox.trust(&[]);
    assert!(from_repo.starts_with("This repository is already trusted, since "), "{from_repo}");
}
