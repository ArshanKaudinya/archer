//! End-to-end checks of `archer reviewer`.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::process::{Command, Output};

use serde_json::{Value, json};
use tempfile::TempDir;

/// Archer directories of its own, and a `bin` folder ahead of the system's on `PATH`.
struct Sandbox {
    root: TempDir,
}

impl Sandbox {
    fn new() -> Self {
        let root = TempDir::new().unwrap();
        fs::create_dir(root.path().join("bin")).unwrap();
        Self { root }
    }

    fn install(&self, program: &str) {
        let path = self.root.path().join("bin").join(program);
        fs::write(&path, "#!/bin/sh\nexit 1\n").unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
    }

    fn config(&self) -> PathBuf {
        self.root.path().join("c/archer/config.toml")
    }

    fn reviewer(&self, args: &[&str]) -> Output {
        let root = self.root.path();
        Command::new(env!("CARGO_BIN_EXE_archer"))
            .arg("reviewer")
            .args(args)
            .current_dir(root)
            .env_clear()
            .env("PATH", format!("{}:/usr/bin:/bin", root.join("bin").display()))
            .env("HOME", root.join("home"))
            .env("XDG_CONFIG_HOME", root.join("c"))
            .env("XDG_DATA_HOME", root.join("d"))
            .env("XDG_STATE_HOME", root.join("s"))
            .env("XDG_CACHE_HOME", root.join("cache"))
            .env("GIT_CEILING_DIRECTORIES", root)
            .output()
            .unwrap()
    }

    fn json(&self, args: &[&str]) -> Value {
        let output = self.reviewer(&[args, &["--json"]].concat());
        assert!(output.status.success(), "{output:?}");
        serde_json::from_slice(&output.stdout).unwrap()
    }
}

#[test]
fn it_shows_who_reviews_and_writes_nothing() {
    let sandbox = Sandbox::new();

    let shown = sandbox.reviewer(&[]);

    assert_eq!(
        String::from_utf8(shown.stdout).unwrap(),
        "The local model qwen2.5-coder:14b reviews your commits.\n"
    );
    assert!(!sandbox.config().exists());
}

#[test]
fn a_provider_is_chosen_once_and_undone() {
    let sandbox = Sandbox::new();
    sandbox.install("claude");
    let report = |provider: Value, model: &str, changed: bool| json!({ "v": 1, "provider": provider, "model": model, "changed": changed });

    let chosen = sandbox.json(&["claude"]);
    let again = sandbox.json(&["claude"]);
    let undone = sandbox.json(&["local"]);

    assert_eq!(chosen, report(json!("claude"), "claude-sonnet-5-6", true));
    assert_eq!(again, report(json!("claude"), "claude-sonnet-5-6", false));
    assert_eq!(undone, report(Value::Null, "qwen2.5-coder:14b", true));
}

#[test]
fn choosing_says_what_the_provider_is_sent() {
    let sandbox = Sandbox::new();
    sandbox.install("claude");

    let chosen = String::from_utf8(sandbox.reviewer(&["claude"]).stdout).unwrap();

    assert!(chosen.contains("It is sent each change"), "{chosen}");
    assert!(chosen.contains("can read the project's committed files"), "{chosen}");
}

#[test]
fn a_provider_whose_program_is_missing_is_not_chosen() {
    let sandbox = Sandbox::new();

    let refused = sandbox.reviewer(&["claude"]);

    assert!(!refused.status.success());
    let error = String::from_utf8(refused.stderr).unwrap();
    assert!(error.contains("`claude` was not found"), "{error}");
    assert!(!sandbox.config().exists());
}
