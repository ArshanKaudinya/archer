//! End-to-end checks of `archer init` and `archer uninstall`, with real git hooks.

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicUsize, Ordering};

use archer_core::event::{Event, EventKind};

/// A git repository, and a home and state directory for everything it runs, removed when
/// dropped.
struct Sandbox {
    root: PathBuf,
}

impl Sandbox {
    fn new() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let name =
            format!("archer-i{}-{}", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed));
        let root = std::env::temp_dir().join(name);
        let _ = fs::remove_dir_all(&root);
        for dir in ["repo", "home", "s"] {
            fs::create_dir_all(root.join(dir)).unwrap();
        }
        let sandbox = Self { root: fs::canonicalize(root).unwrap() };
        sandbox.git(&["init", "-q", "-b", "main"]);
        sandbox
    }

    fn repo(&self) -> PathBuf {
        self.root.join("repo")
    }

    fn hooks(&self) -> PathBuf {
        self.repo().join(".git/hooks")
    }

    fn manifest(&self) -> Option<String> {
        fs::read_to_string(self.repo().join(".git/archer/manifest.json")).ok()
    }

    /// Runs `command` with this sandbox's home and state, as git runs hooks.
    fn isolated<'a>(&self, command: &'a mut Command) -> &'a mut Command {
        command
            .current_dir(self.repo())
            .env("HOME", self.root.join("home"))
            .env("XDG_STATE_HOME", self.root.join("s"))
            .env("GIT_CEILING_DIRECTORIES", &self.root)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env_remove("XDG_CONFIG_HOME")
            .env_remove("XDG_DATA_HOME")
            .env_remove("GIT_DIR")
            .env_remove("GIT_WORK_TREE")
    }

    fn git(&self, args: &[&str]) -> String {
        let output = self
            .isolated(&mut Command::new("git"))
            .args(args)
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

    fn archer(&self, args: &[&str]) -> Output {
        self.isolated(&mut Command::new(env!("CARGO_BIN_EXE_archer"))).args(args).output().unwrap()
    }

    /// Runs `archer` with `args`, which must succeed, and returns what it printed.
    fn archer_ok(&self, args: &[&str]) -> String {
        let output = self.archer(args);
        assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
        assert_eq!(String::from_utf8_lossy(&output.stderr), "");
        String::from_utf8(output.stdout).unwrap()
    }

    fn spooled(&self) -> Vec<Event> {
        let text = fs::read_to_string(self.root.join("s/archer/spool.jsonl")).unwrap_or_default();
        text.lines()
            .filter(|line| !line.is_empty())
            .map(|line| Event::from_line(line).unwrap())
            .collect()
    }
}

impl Drop for Sandbox {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn mode(path: &Path) -> u32 {
    fs::metadata(path).unwrap().permissions().mode() & 0o777
}

#[test]
fn init_installs_both_hooks_and_a_commit_is_recorded_through_them() {
    let sandbox = Sandbox::new();

    let stdout = sandbox.archer_ok(&["init"]);

    assert_eq!(
        stdout,
        "Installed the post-commit hook.\n\
         Installed the post-rewrite hook.\n\
         Next: run `archer` in a terminal and commit as usual.\n"
    );
    assert_eq!(mode(&sandbox.hooks().join("post-commit")), 0o755);
    assert_eq!(mode(&sandbox.hooks().join("post-rewrite")), 0o755);
    sandbox.git(&["commit", "-q", "--allow-empty", "-m", "First"]);
    let head = sandbox.git(&["rev-parse", "HEAD"]);
    let events = sandbox.spooled();
    assert_eq!(events.len(), 1, "{events:?}");
    assert_eq!(events[0].repo(), sandbox.repo());
    assert!(matches!(events[0].kind(), EventKind::Commit(id) if id.as_str() == head));
}

#[test]
fn an_existing_hook_is_named_as_still_running() {
    let sandbox = Sandbox::new();
    let hook = sandbox.hooks().join("post-rewrite");
    fs::write(&hook, "#!/bin/sh\n").unwrap();
    fs::set_permissions(&hook, fs::Permissions::from_mode(0o755)).unwrap();

    let stdout = sandbox.archer_ok(&["init"]);

    assert!(
        stdout.contains(
            "Installed the post-rewrite hook (your existing hook still runs after it).\n"
        ),
        "{stdout}"
    );
}

#[test]
fn a_second_init_says_already_installed_and_changes_nothing() {
    let sandbox = Sandbox::new();
    sandbox.archer_ok(&["init"]);
    let manifest = sandbox.manifest();

    let stdout = sandbox.archer_ok(&["init"]);

    assert_eq!(
        stdout,
        "The post-commit hook is already installed.\n\
         The post-rewrite hook is already installed.\n"
    );
    assert_eq!(sandbox.manifest(), manifest);
}

#[test]
fn json_prints_the_report() {
    let sandbox = Sandbox::new();

    let stdout = sandbox.archer_ok(&["init", "--json"]);

    let report: serde_json::Value = serde_json::from_str(&stdout).unwrap();
    assert_eq!(report["v"], 1);
    assert_eq!(report["changes"][0]["kind"], "wrote");
    assert_eq!(report["changes"][0]["hook"], "post-commit");
    assert_eq!(report["notices"], serde_json::json!([]));
}

#[test]
fn uninstall_removes_the_hooks_and_then_has_nothing_to_remove() {
    let sandbox = Sandbox::new();
    sandbox.archer_ok(&["init"]);

    let first = sandbox.archer_ok(&["uninstall"]);
    let second = sandbox.archer_ok(&["uninstall"]);

    assert_eq!(first, "Removed the post-rewrite hook.\nRemoved the post-commit hook.\n");
    assert_eq!(second, "Nothing to remove.\n");
    assert!(!sandbox.hooks().join("post-commit").exists());
    assert_eq!(sandbox.manifest(), None);
}

#[test]
fn an_edited_hook_is_kept_and_reported() {
    let sandbox = Sandbox::new();
    sandbox.archer_ok(&["init"]);
    let hook = sandbox.hooks().join("post-commit");
    let edited = format!("{}echo mine\n", fs::read_to_string(&hook).unwrap());
    fs::write(&hook, &edited).unwrap();

    let stdout = sandbox.archer_ok(&["uninstall"]);

    assert_eq!(
        stdout,
        format!(
            "Removed the post-rewrite hook.\nKept {}: it changed after `archer init`. Delete \
             it yourself if you do not need it.\n",
            hook.display()
        )
    );
    assert_eq!(fs::read_to_string(hook).unwrap(), edited);
}

#[test]
fn a_tracked_hooks_directory_gets_the_line_to_add_and_no_changes() {
    let sandbox = Sandbox::new();
    let husky = sandbox.repo().join(".husky");
    fs::create_dir(&husky).unwrap();
    fs::write(husky.join("pre-commit"), "#!/bin/sh\n").unwrap();
    sandbox.git(&["add", ".husky"]);
    sandbox.git(&["commit", "-q", "-m", "Add husky"]);
    sandbox.git(&["config", "core.hooksPath", ".husky"]);

    let stdout = sandbox.archer_ok(&["init"]);

    assert!(
        stdout.contains(&format!(
            "{} is in a directory git tracks, so Archer left it alone. Add this line to it \
             through your hook manager:\n    \
             if command -v archer >/dev/null 2>&1; then archer notify commit; fi\n",
            husky.join("post-commit").display()
        )),
        "{stdout}"
    );
    assert!(!stdout.contains("Next:"), "{stdout}");
    assert!(!husky.join("post-commit").exists());
    assert_eq!(sandbox.manifest(), None);
}

#[test]
fn a_taken_chained_path_fails_and_explains() {
    let sandbox = Sandbox::new();
    let hook = sandbox.hooks().join("post-commit");
    fs::write(&hook, "#!/bin/sh\n").unwrap();
    fs::set_permissions(&hook, fs::Permissions::from_mode(0o755)).unwrap();
    fs::write(sandbox.hooks().join("post-commit.archer-chained"), "#!/bin/sh\n").unwrap();

    let output = sandbox.archer(&["init"]);

    assert_eq!(output.status.code(), Some(1));
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert!(stderr.contains("post-commit.archer-chained already exists"), "{stderr}");
    assert!(!sandbox.hooks().join("post-rewrite").exists());
    assert_eq!(sandbox.manifest(), None);
}

#[test]
fn a_hooks_directory_shared_with_other_repositories_is_refused_with_the_lines_to_add() {
    let sandbox = Sandbox::new();
    let shared = sandbox.root.join("home/ghooks");
    fs::create_dir(&shared).unwrap();
    sandbox.git(&["config", "core.hooksPath", shared.to_str().unwrap()]);

    let output = sandbox.archer(&["init"]);

    assert_eq!(output.status.code(), Some(1));
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert!(
        stderr.contains(&format!("the hooks directory {} is outside", shared.display())),
        "{stderr}"
    );
    assert!(stderr.contains("then archer notify rewrite \"$1\"; fi"), "{stderr}");
    assert_eq!(fs::read_dir(&shared).unwrap().count(), 0);
    assert_eq!(sandbox.manifest(), None);
}
