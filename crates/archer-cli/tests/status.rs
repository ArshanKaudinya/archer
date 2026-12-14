//! End-to-end checks of `archer status`.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::fs;
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicUsize, Ordering};

use archer_core::finding::{
    self, Category, MinConfidence, NewFinding, Origin, Pass, Severity, Stored, Threshold,
};
use archer_core::git::Repo;
use archer_core::queue::{self, NewJob, Priority, Request, Target};
use archer_core::store::Store;
use archer_core::time::Timestamp;
use archer_core::trust;

const SHA_A: &str = "9fceb02d0ae598e95dc970b74767f19372d61af8";
const SHA_B: &str = "1b2e1d63ff1b2e1d63ff1b2e1d63ff1b2e1d63ff";

/// A git repository and Archer directories of its own, removed when dropped.
struct Sandbox {
    root: PathBuf,
    model_url: String,
}

impl Sandbox {
    fn new() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let name =
            format!("archer-s{}-{}", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed));
        let root = std::env::temp_dir().join(name);
        let _ = fs::remove_dir_all(&root);
        for dir in ["repo", "home", "c", "d", "s"] {
            fs::create_dir_all(root.join(dir)).unwrap();
        }
        let sandbox = Self { root: fs::canonicalize(root).unwrap(), model_url: closed_port_url() };
        sandbox.git(&["init", "-q", "-b", "main"]);
        sandbox
    }

    fn git(&self, args: &[&str]) {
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
        assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    }

    fn repo(&self) -> PathBuf {
        self.root.join("repo")
    }

    fn database(&self) -> PathBuf {
        self.root.join("d/archer/archer.db")
    }

    fn status_in(&self, dir: &Path, json: bool) -> Output {
        let mut command = Command::new(env!("CARGO_BIN_EXE_archer"));
        command.arg("status");
        if json {
            command.arg("--json");
        }
        command
            .current_dir(dir)
            .env("HOME", self.root.join("home"))
            .env("XDG_CONFIG_HOME", self.root.join("c"))
            .env("XDG_DATA_HOME", self.root.join("d"))
            .env("XDG_STATE_HOME", self.root.join("s"))
            .env("XDG_CACHE_HOME", self.root.join("k"))
            .env("ARCHER_MODEL_URL", &self.model_url)
            .env_remove("ARCHER_MODEL")
            .env("GIT_CEILING_DIRECTORIES", &self.root)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env_remove("GIT_DIR")
            .env_remove("GIT_WORK_TREE")
            .output()
            .unwrap()
    }

    fn status(&self) -> String {
        stdout(&self.status_in(&self.repo(), false))
    }

    fn status_json(&self) -> serde_json::Value {
        serde_json::from_str(&stdout(&self.status_in(&self.repo(), true))).unwrap()
    }

    /// A database holding one failed job, one open finding and one snoozed finding from
    /// this sandbox's repo.
    fn seed_database(&self, error: &str) {
        fs::create_dir_all(self.database().parent().unwrap()).unwrap();
        let mut store = Store::open(&self.database()).unwrap();
        let now = Timestamp::now();
        let git_dir = fs::canonicalize(self.repo().join(".git")).unwrap();
        let repo = queue::register_repo(&mut store, &git_dir, now).unwrap();
        let job = |sha: &str| NewJob {
            repo,
            worktree: self.repo(),
            target: Target::Commit(sha.parse().unwrap()),
            priority: Priority::UserCommit,
            agent: None,
            session: None,
            transcript: None,
            requested: Request::Event,
        };

        queue::enqueue(&mut store, &job(SHA_A), now).unwrap();
        let failed = queue::claim_next(&mut store, now).unwrap().unwrap();
        queue::fail(&mut store, failed.id, error, now).unwrap();

        queue::enqueue(&mut store, &job(SHA_B), now).unwrap();
        let reviewed = queue::claim_next(&mut store, now).unwrap().unwrap();
        let origin = Origin {
            job: reviewed.id,
            commit: Some(SHA_B.parse().unwrap()),
            model: "qwen2.5-coder:14b@sha256:abc".to_owned(),
            prompt_version: 1,
        };
        let new = NewFinding {
            path: "src/lib.rs".to_owned(),
            line_start: 3,
            line_end: 4,
            pass: Pass::Correctness,
            category: Category::Logic,
            severity: Severity::High,
            confidence: 0.9,
            title: "Off by one".to_owned(),
            body: "The loop skips the last item.".to_owned(),
            evidence: "for i in 0..len - 1".to_owned(),
        };
        let min_confidence = MinConfidence::try_from(0.5).unwrap();
        let every = Threshold { min_severity: Severity::Low, min_confidence };
        finding::store(&mut store, &origin, &new, &[], every, now).unwrap();
        let hidden = NewFinding { evidence: "let last = items[len]".to_owned(), ..new };
        let Stored::Inserted(hidden) =
            finding::store(&mut store, &origin, &hidden, &[], every, now).unwrap()
        else {
            panic!("the second finding was not inserted");
        };
        let in_an_hour = Timestamp::from_millis(now.as_millis() + 3_600_000);
        finding::snooze(&mut store, hidden, in_an_hour, now).unwrap();
        queue::complete(&mut store, reviewed.id, now).unwrap();
    }
}

impl Drop for Sandbox {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

/// The URL of a local port nothing listens on.
fn closed_port_url() -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    drop(listener);
    format!("http://127.0.0.1:{port}")
}

fn stdout(output: &Output) -> String {
    assert_eq!(output.status.code(), Some(0), "{}", String::from_utf8_lossy(&output.stderr));
    String::from_utf8(output.stdout.clone()).unwrap()
}

#[test]
fn with_nothing_set_up_it_says_what_to_start_and_creates_nothing() {
    let sandbox = Sandbox::new();

    let text = sandbox.status();

    assert_eq!(
        text,
        format!(
            "engine    not running · start it with `archer`\n\
             model     qwen2.5-coder:14b at {} · not reachable · start Ollama with `ollama serve`\n\
             queue     empty\n\
             findings  none yet\n\
             trust     not trusted · see `archer trust`\n",
            sandbox.model_url
        )
    );
    for dir in ["c", "d", "s", "home"] {
        let entries = fs::read_dir(sandbox.root.join(dir)).unwrap().count();
        assert_eq!(entries, 0, "status created something in {dir}");
    }
}

#[test]
fn with_nothing_set_up_json_parses_and_says_the_same() {
    let sandbox = Sandbox::new();

    let json = sandbox.status_json();

    assert_eq!(json["v"], 1);
    assert_eq!(json["engine"], serde_json::json!({ "running": false }));
    assert_eq!(json["model"]["name"], "qwen2.5-coder:14b");
    assert_eq!(json["model"]["url"], sandbox.model_url.as_str());
    assert_eq!(json["model"]["ready"], false);
    assert!(json["model"]["detail"].as_str().unwrap().contains("cannot connect"), "{json}");
    assert_eq!(json["queue"], serde_json::json!({ "queued": 0, "running": 0, "failed": 0 }));
    assert_eq!(json["findings"], serde_json::json!({ "to_act_on": 0 }));
    assert_eq!(json["trust"], serde_json::json!({ "trusted": false, "since": null }));
}

#[test]
fn it_counts_jobs_and_findings_and_shows_the_last_failure_on_one_line() {
    let sandbox = Sandbox::new();
    sandbox.seed_database("git failed:\nfatal: \u{1b}[31mbad object");

    let text = sandbox.status();

    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(lines[0], "engine        not running · start it with `archer`");
    assert_eq!(lines[2], "queue         0 running, 0 queued, 1 failed");
    assert_eq!(lines[3], r"last failure  9fceb02: git failed:\nfatal: \u{001B}[31mbad object");
    assert_eq!(lines[4], "findings      1 to act on in this repository");
    assert_eq!(lines[5], "trust         not trusted · see `archer trust`");
    assert_eq!(lines.len(), 6, "{text}");
}

#[test]
fn json_with_a_database_carries_counts_the_last_failure_and_findings() {
    let sandbox = Sandbox::new();
    sandbox.seed_database("gone");

    let json = sandbox.status_json();

    assert_eq!(
        json["queue"],
        serde_json::json!({
            "queued": 0,
            "running": 0,
            "failed": 1,
            "last_failure": { "target": SHA_A, "error": "gone" },
        })
    );
    assert_eq!(json["findings"], serde_json::json!({ "to_act_on": 1 }));
}

#[test]
fn outside_a_repository_findings_are_not_counted() {
    let sandbox = Sandbox::new();
    sandbox.seed_database("gone");
    let outside = sandbox.root.join("home");

    let text = stdout(&sandbox.status_in(&outside, false));
    let json: serde_json::Value =
        serde_json::from_str(&stdout(&sandbox.status_in(&outside, true))).unwrap();

    assert_eq!(text.lines().last(), Some("findings      not in a repository"));
    assert_eq!(json["findings"], serde_json::Value::Null);
    assert_eq!(json["trust"], serde_json::Value::Null);
}

#[test]
fn a_trusted_repository_says_since_when() {
    let sandbox = Sandbox::new();
    fs::create_dir_all(sandbox.database().parent().unwrap()).unwrap();
    let mut store = Store::open(&sandbox.database()).unwrap();
    let monday = Timestamp::from_millis(1_765_532_400_000);
    let repo = Repo::discover(&sandbox.repo()).unwrap();
    let id = queue::register_repo(&mut store, repo.common_dir(), monday).unwrap();
    trust::grant(&mut store, id, &repo, monday).unwrap();

    let text = sandbox.status();
    let json = sandbox.status_json();

    assert_eq!(text.lines().last(), Some("trust     trusted since 2025-12-12"));
    assert_eq!(
        json["trust"],
        serde_json::json!({ "trusted": true, "since": 1_765_532_400_000_i64 })
    );
}

#[test]
fn a_repository_made_again_at_a_trusted_path_says_to_trust_it_again() {
    let sandbox = Sandbox::new();
    sandbox.git(&["commit", "-q", "--allow-empty", "-m", "Trusted"]);
    fs::create_dir_all(sandbox.database().parent().unwrap()).unwrap();
    let mut store = Store::open(&sandbox.database()).unwrap();
    let monday = Timestamp::from_millis(1_765_532_400_000);
    let repo = Repo::discover(&sandbox.repo()).unwrap();
    let id = queue::register_repo(&mut store, repo.common_dir(), monday).unwrap();
    trust::grant(&mut store, id, &repo, monday).unwrap();
    fs::remove_dir_all(sandbox.repo()).unwrap();
    fs::create_dir(sandbox.repo()).unwrap();
    sandbox.git(&["init", "-q", "-b", "main"]);

    let text = sandbox.status();
    let json = sandbox.status_json();

    assert_eq!(
        text.lines().last(),
        Some(
            "trust     not trusted · trusted before, but this is a different repository at the \
             same path; run `archer trust` again"
        )
    );
    assert_eq!(json["trust"], serde_json::json!({ "trusted": false, "since": null }));
}

#[test]
fn a_config_warning_goes_to_stderr_as_text_and_leaves_stdout_to_the_status() {
    let sandbox = Sandbox::new();
    let config = sandbox.repo().join(".archer/config.toml");
    fs::create_dir_all(config.parent().unwrap()).unwrap();
    fs::write(&config, "[model]\nurl = \"http://elsewhere\"\n").unwrap();

    let output = sandbox.status_in(&sandbox.repo(), false);

    assert_eq!(
        String::from_utf8(output.stderr.clone()).unwrap(),
        format!(
            "warning: ignored `model.url` in {}: it chooses a model or where your code is sent, \
             so it is read only from your global config\n",
            config.display()
        )
    );
    assert!(stdout(&output).starts_with("engine    not running"), "{}", stdout(&output));
}

#[test]
fn json_puts_a_config_warning_on_stderr_as_a_config_warning_line() {
    let sandbox = Sandbox::new();
    let config = sandbox.repo().join(".archer/config.toml");
    fs::create_dir_all(config.parent().unwrap()).unwrap();
    fs::write(&config, "[model]\nurl = \"http://elsewhere\"\n").unwrap();

    let output = sandbox.status_in(&sandbox.repo(), true);

    let warning: serde_json::Value = serde_json::from_slice(&output.stderr).unwrap();
    assert_eq!(
        warning,
        serde_json::json!({
            "v": 1,
            "kind": "config_warning",
            "detail": format!(
                "ignored `model.url` in {}: it chooses a model or where your code is sent, so \
                 it is read only from your global config",
                config.display()
            ),
        })
    );
    let status: serde_json::Value = serde_json::from_str(&stdout(&output)).unwrap();
    assert_eq!(status["v"], 1);
    assert_eq!(status["engine"], serde_json::json!({ "running": false }));
}
