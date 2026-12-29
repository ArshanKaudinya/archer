//! End-to-end checks of `archer gaps`, run against a database seeded as the engine writes it.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::fs;
use std::path::PathBuf;
use std::process::{Command, Output};

use archer_core::queue;
use archer_core::store::Store;
use archer_core::time::Timestamp;
use serde_json::{Value, json};
use tempfile::TempDir;

const BASE: &str = "4abc2bbd0ae598e95dc970b74767f19372d61af8";
const HEAD: &str = "3c697c4d0ae598e95dc970b74767f19372d61af8";

/// A home and a git repository of its own for one test.
struct Sandbox {
    dir: TempDir,
}

impl Sandbox {
    fn new() -> Sandbox {
        let sandbox = Sandbox { dir: TempDir::new().unwrap() };
        for folder in ["repo", "config/archer", "data/archer"] {
            fs::create_dir_all(sandbox.path(folder)).unwrap();
        }
        let repo = sandbox.path("repo");
        let made = Command::new("git").args(["init", "-q"]).current_dir(repo).status().unwrap();
        assert!(made.success());
        sandbox
    }

    fn path(&self, name: &str) -> PathBuf {
        fs::canonicalize(self.dir.path()).unwrap().join(name)
    }

    fn archer(&self, args: &[&str]) -> Output {
        Command::new(env!("CARGO_BIN_EXE_archer"))
            .args(args)
            .current_dir(self.path("repo"))
            .env("HOME", self.path("home"))
            .env("XDG_CONFIG_HOME", self.path("config"))
            .env("XDG_DATA_HOME", self.path("data"))
            .env("XDG_STATE_HOME", self.path("state"))
            .env("XDG_CACHE_HOME", self.path("cache"))
            .output()
            .unwrap()
    }

    fn text(&self, args: &[&str]) -> String {
        let output = self.archer(args);
        assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
        String::from_utf8(output.stdout).unwrap()
    }

    fn json(&self, args: &[&str]) -> Value {
        serde_json::from_str(&self.text(args)).unwrap()
    }

    fn turn_on(&self) {
        let text = "[request_check]\nenabled = true\n";
        fs::write(self.path("config/archer/config.toml"), text).unwrap();
    }

    /// Stores a check of this repository, done with one gap, or failed for `error`.
    fn seed(&self, asked: &str, error: Option<&str>) {
        let database = self.path("data/archer/archer.db");
        let mut store = Store::open(&database).unwrap();
        let git_dir = self.path("repo/.git");
        queue::register_repo(&mut store, &git_dir, Timestamp::from_millis(0)).unwrap();
        drop(store);
        let db = rusqlite::Connection::open(&database).unwrap();
        db.execute(
            "INSERT INTO request_checks (repo_id, worktree, session, transcript, turn_ended_at,
                 turn_started_at, base_commit, head_commit, state, error, finished_at)
             VALUES (1, '/x', ?1, '/t', 2, 1, ?2, ?3, ?4, ?5, 1767323045000)",
            (asked, BASE, HEAD, if error.is_some() { "failed" } else { "done" }, error),
        )
        .unwrap();
        if error.is_none() {
            db.execute(
                "INSERT INTO request_gaps (check_id, asked, got, consequence)
                 VALUES (last_insert_rowid(), ?1, 'Nothing\u{1b}[2J logs.', 'No trace.')",
                [asked],
            )
            .unwrap();
        }
    }
}

const OFF: &str = "The request check is off.";

#[test]
fn before_you_turn_it_on_it_says_how_and_creates_nothing() {
    let sandbox = Sandbox::new();

    let text = sandbox.text(&["gaps"]);

    assert!(text.starts_with("No gaps.\n"), "{text}");
    assert!(text.contains(OFF) && text.contains("sends your requests and commits"), "{text}");
    assert!(!sandbox.path("data/archer/archer.db").exists());
    assert_eq!(
        sandbox.json(&["gaps", "--json"]),
        json!({ "v": 1, "enabled": false, "last_check": null, "gaps": [] })
    );

    sandbox.turn_on();
    assert_eq!(sandbox.text(&["gaps"]), "No gaps.\nNo turn has been checked here yet.\n");
}

#[test]
fn a_gap_is_listed_with_your_words_until_you_dismiss_it() {
    let sandbox = Sandbox::new();
    sandbox.turn_on();
    sandbox.seed("log each refund", None);

    assert_eq!(
        sandbox.text(&["gaps"]),
        "#1  You asked: \"log each refund\"\n    What you got: Nothing\\u{001B}[2J logs.\n    \
         What goes wrong: No trace.\n    In commits 4abc2bb..3c697c4, found 2026-01-02\n\n\
         A hosted model found these, so check them. `archer gaps dismiss <number>` removes one.\n\
         Last checked: 2026-01-02 03:04:05Z.\n"
    );
    let listed = sandbox.json(&["gaps", "--json"]);
    assert_eq!(listed["gaps"][0]["asked"], "log each refund");
    assert_eq!(listed["gaps"][0]["head_commit"], HEAD);

    assert_eq!(sandbox.text(&["gaps", "dismiss", "#1"]), "Dismissed #1.\n");
    assert_eq!(sandbox.text(&["gaps", "dismiss", "1"]), "#1 was already dismissed.\n");
    assert_eq!(
        sandbox.json(&["gaps", "dismiss", "1", "--json"]),
        json!({ "v": 1, "id": 1, "changed": false })
    );
    assert!(sandbox.text(&["gaps"]).starts_with("No gaps.\n"));
}

#[test]
fn a_check_that_failed_says_why() {
    let sandbox = Sandbox::new();
    sandbox.turn_on();
    sandbox.seed("x", Some("`claude` failed (exit status: 1): Not logged in"));

    assert_eq!(
        sandbox.text(&["gaps"]),
        "No gaps.\nThe last turn could not be checked (2026-01-02 03:04:05Z): `claude` failed \
         (exit status: 1): Not logged in\n"
    );
}

#[test]
fn dismissing_a_gap_that_does_not_exist_fails() {
    let sandbox = Sandbox::new();

    let missing = sandbox.archer(&["gaps", "dismiss", "9"]);
    let malformed = sandbox.archer(&["gaps", "dismiss", "x"]);

    assert_eq!(missing.status.code(), Some(1));
    assert_eq!(String::from_utf8_lossy(&missing.stderr), "archer: there is no gap #9\n");
    assert_eq!(malformed.status.code(), Some(2));
}
