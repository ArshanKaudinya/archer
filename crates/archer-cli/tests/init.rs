//! End-to-end checks of `archer init` and `archer uninstall`, with real git hooks and
//! Claude Code settings.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::ffi::OsString;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicUsize, Ordering};

use archer_core::event::{Event, EventKind};

/// A `claude` that keeps one MCP server per directory, prints it for `mcp get` the way
/// Claude Code does, and logs every run, so that no test runs the real one.
const FAKE_CLAUDE: &str = r#"#!/bin/sh
dir=$(pwd -P)
printf '%s|%s\n' "$dir" "$*" >> 'ROOT/claude.log'
entry='ROOT/claude-state'/$(printf %s "$dir" | tr / _)
case "$1 $2" in
"mcp get")
    [ -f "$entry" ] || { echo "No MCP server found with name: $3" >&2; exit 1; }
    cat "$entry" ;;
"mcp add")
    shift 6
    command=$1
    shift
    printf 'archer:\n  Scope: Local config\n  Type: stdio\n  Command: %s\n  Args: %s\n' "$command" "$*" > "$entry" ;;
"mcp remove")
    rm "$entry" ;;
esac
"#;

/// A git repository, and a home and state directory for everything it runs, removed when
/// dropped. Its `bin` folder, first on `PATH`, holds `archer` and a fake `claude`.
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
        for dir in ["repo", "home", "s", "bin", "claude-state"] {
            fs::create_dir_all(root.join(dir)).unwrap();
        }
        std::os::unix::fs::symlink(env!("CARGO_BIN_EXE_archer"), root.join("bin/archer")).unwrap();
        let sandbox = Self { root: fs::canonicalize(root).unwrap() };
        let claude = sandbox.root.join("bin/claude");
        fs::write(&claude, FAKE_CLAUDE.replace("ROOT", &sandbox.root.display().to_string()))
            .unwrap();
        fs::set_permissions(&claude, fs::Permissions::from_mode(0o755)).unwrap();
        sandbox.git(&["init", "-q", "-b", "main"]);
        sandbox
    }

    /// What the fake `claude` was run with, one `<directory>|<arguments>` line a run.
    fn claude_log(&self) -> String {
        fs::read_to_string(self.root.join("claude.log")).unwrap_or_default()
    }

    /// Where the fake `claude` keeps the server `archer` of the repository.
    fn claude_entry(&self) -> PathBuf {
        self.root.join("claude-state").join(self.repo().to_str().unwrap().replace('/', "_"))
    }

    fn instructions(&self) -> PathBuf {
        self.repo().join("CLAUDE.local.md")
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

    fn settings(&self) -> PathBuf {
        self.repo().join(".claude/settings.local.json")
    }

    fn exclude(&self) -> PathBuf {
        self.repo().join(".git/info/exclude")
    }

    /// `PATH` with this sandbox's `archer` first, as after installing Archer.
    fn search_path(&self) -> OsString {
        let inherited = std::env::var_os("PATH").unwrap_or_default();
        let dirs = std::iter::once(self.root.join("bin")).chain(std::env::split_paths(&inherited));
        std::env::join_paths(dirs).unwrap()
    }

    /// Runs `command` with this sandbox's home and state, as git runs hooks.
    fn isolated<'a>(&self, command: &'a mut Command) -> &'a mut Command {
        command
            .current_dir(self.repo())
            .env("PATH", self.search_path())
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

    /// Runs `archer` with only `dir` on `PATH`.
    fn archer_with_path(&self, args: &[&str], dir: &Path) -> Output {
        self.isolated(&mut Command::new(env!("CARGO_BIN_EXE_archer")))
            .env("PATH", dir)
            .args(args)
            .output()
            .unwrap()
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

/// The `archer` `init` registers: the path the tests run it by, which is where it finds
/// itself.
fn archer_exe() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_archer"))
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
        format!(
            "Installed the post-commit hook.\n\
             Installed the post-rewrite hook.\n\
             Added /.claude/settings.local.json to .git/info/exclude.\n\
             Added Archer's hooks to .claude/settings.local.json.\n\
             Registered Archer's MCP server with Claude Code.\n\
             Archer did not add its instructions for Claude Code to {}, because it could not \
             ask you. Run `archer init --instructions` to add them.\n\
             Next: run `archer` in a terminal and commit as usual.\n",
            sandbox.instructions().display()
        )
    );
    assert_eq!(mode(&sandbox.hooks().join("post-commit")), 0o755);
    assert_eq!(mode(&sandbox.hooks().join("post-rewrite")), 0o755);
    sandbox.git(&["commit", "-q", "--allow-empty", "-m", "First"]);
    let head = sandbox.git(&["rev-parse", "HEAD"]);
    let events = sandbox.spooled();
    assert_eq!(events.len(), 1, "{events:?}");
    assert_eq!(events[0].worktree(), sandbox.repo());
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
        format!(
            "The post-commit hook is already installed.\n\
             The post-rewrite hook is already installed.\n\
             Archer's Claude Code hooks are already in {}.\n\
             Archer's MCP server is already registered with Claude Code.\n\
             Archer did not add its instructions for Claude Code to {}, because it could not \
             ask you. Run `archer init --instructions` to add them.\n",
            sandbox.settings().display(),
            sandbox.instructions().display()
        )
    );
    assert_eq!(sandbox.manifest(), manifest);
}

#[test]
fn json_prints_the_report() {
    let sandbox = Sandbox::new();

    let stdout = sandbox.archer_ok(&["init", "--json"]);

    assert!(stdout.starts_with(r#"{"v":1,"changes":"#), "{stdout}");
    let report: serde_json::Value = serde_json::from_str(&stdout).unwrap();
    assert_eq!(report["v"], 1);
    assert_eq!(report["changes"][0]["kind"], "wrote");
    assert_eq!(report["changes"][0]["hook"], "post-commit");
    assert_eq!(
        report["changes"][4],
        serde_json::json!({
            "kind": "mcp_server",
            "worktree": "main",
            "command": archer_exe().display().to_string()
        })
    );
    assert_eq!(
        report["notices"],
        serde_json::json!([{
            "kind": "instructions_not_asked",
            "path": sandbox.instructions().display().to_string()
        }])
    );
    assert_eq!(report["untrusted_tools"], serde_json::json!([]));
}

#[test]
fn uninstall_removes_the_hooks_and_then_has_nothing_to_remove() {
    let sandbox = Sandbox::new();
    sandbox.archer_ok(&["init"]);

    let first = sandbox.archer_ok(&["uninstall"]);
    let second = sandbox.archer_ok(&["uninstall"]);

    assert_eq!(
        first,
        "Removed Archer's MCP server from Claude Code.\n\
         Deleted .claude/settings.local.json and the .claude folder, which `archer init` had \
         created.\n\
         Removed /.claude/settings.local.json from .git/info/exclude.\n\
         Removed the post-rewrite hook.\n\
         Removed the post-commit hook.\n"
    );
    assert_eq!(second, "Nothing to remove.\n");
    assert!(!sandbox.hooks().join("post-commit").exists());
    assert_eq!(sandbox.manifest(), None);
}

#[test]
fn uninstall_says_it_deleted_the_settings_file_and_folder_archer_created() {
    let sandbox = Sandbox::new();
    sandbox.archer_ok(&["init"]);

    let stdout = sandbox.archer_ok(&["uninstall"]);

    assert_eq!(
        stdout,
        "Removed Archer's MCP server from Claude Code.\n\
         Deleted .claude/settings.local.json and the .claude folder, which `archer init` had \
         created.\n\
         Removed /.claude/settings.local.json from .git/info/exclude.\n\
         Removed the post-rewrite hook.\n\
         Removed the post-commit hook.\n"
    );
    assert!(!sandbox.repo().join(".claude").exists());
}

#[test]
fn uninstall_says_it_deleted_the_settings_file_archer_created_in_the_users_claude_folder() {
    let sandbox = Sandbox::new();
    fs::create_dir(sandbox.repo().join(".claude")).unwrap();
    sandbox.archer_ok(&["init"]);

    let stdout = sandbox.archer_ok(&["uninstall"]);

    assert_eq!(
        stdout,
        "Removed Archer's MCP server from Claude Code.\n\
         Deleted .claude/settings.local.json, which `archer init` had created.\n\
         Removed /.claude/settings.local.json from .git/info/exclude.\n\
         Removed the post-rewrite hook.\n\
         Removed the post-commit hook.\n"
    );
    assert!(!sandbox.settings().exists());
    assert!(sandbox.repo().join(".claude").is_dir());
}

#[test]
fn uninstall_says_it_removed_archers_hooks_from_the_users_own_settings() {
    let sandbox = Sandbox::new();
    fs::create_dir(sandbox.repo().join(".claude")).unwrap();
    fs::write(sandbox.settings(), "{\"model\": \"opus\"}\n").unwrap();
    sandbox.archer_ok(&["init"]);

    let stdout = sandbox.archer_ok(&["uninstall"]);

    assert_eq!(
        stdout,
        "Removed Archer's MCP server from Claude Code.\n\
         Removed Archer's hooks from .claude/settings.local.json.\n\
         Removed the post-rewrite hook.\n\
         Removed the post-commit hook.\n"
    );
    assert_eq!(fs::read_to_string(sandbox.settings()).unwrap(), "{\"model\": \"opus\"}\n");
}

#[test]
fn uninstall_says_it_deleted_the_exclude_file_archer_created() {
    let sandbox = Sandbox::new();
    fs::remove_file(sandbox.exclude()).unwrap();
    sandbox.archer_ok(&["init"]);

    let stdout = sandbox.archer_ok(&["uninstall"]);

    assert_eq!(
        stdout,
        "Removed Archer's MCP server from Claude Code.\n\
         Deleted .claude/settings.local.json and the .claude folder, which `archer init` had \
         created.\n\
         Deleted .git/info/exclude, which `archer init` had created.\n\
         Removed the post-rewrite hook.\n\
         Removed the post-commit hook.\n"
    );
    assert!(!sandbox.exclude().exists());
    assert!(sandbox.repo().join(".git/info").is_dir());
}

#[test]
fn uninstall_says_it_deleted_the_exclude_file_and_info_folder_archer_created() {
    let sandbox = Sandbox::new();
    fs::remove_dir_all(sandbox.repo().join(".git/info")).unwrap();
    sandbox.archer_ok(&["init"]);

    let stdout = sandbox.archer_ok(&["uninstall"]);

    assert_eq!(
        stdout,
        "Removed Archer's MCP server from Claude Code.\n\
         Deleted .claude/settings.local.json and the .claude folder, which `archer init` had \
         created.\n\
         Deleted .git/info/exclude and the info folder, which `archer init` had created.\n\
         Removed the post-rewrite hook.\n\
         Removed the post-commit hook.\n"
    );
    assert!(!sandbox.repo().join(".git/info").exists());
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
            "Removed Archer's MCP server from Claude Code.\n\
         Deleted .claude/settings.local.json and the .claude folder, which `archer init` \
             had created.\n\
             Removed /.claude/settings.local.json from .git/info/exclude.\n\
             Removed the post-rewrite hook.\nKept {}: it changed after `archer init`. Delete \
             it yourself if you do not need it.\n",
            hook.display()
        )
    );
    assert_eq!(fs::read_to_string(hook).unwrap(), edited);
}

#[test]
fn a_tracked_hooks_directory_gets_the_line_to_add_and_only_claudes_hooks() {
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
    assert!(stdout.contains("Added Archer's hooks to .claude/settings.local.json.\n"), "{stdout}");
    assert!(!stdout.contains("Next:"), "{stdout}");
    assert!(!husky.join("post-commit").exists());
    assert!(!sandbox.manifest().unwrap().contains("\"hook\""));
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

/// The first JSON block of the Claude Code section of docs/agents.md.
fn agents_md_settings() -> String {
    let agents_md =
        fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/../../docs/agents.md")).unwrap();
    let section = &agents_md[agents_md.find("\n## Claude Code\n").unwrap()..];
    let block = &section[section.find("\n```json\n").unwrap() + "\n```json\n".len()..];
    block[..block.find("```\n").unwrap()].to_owned()
}

#[test]
fn init_installs_the_claude_code_settings_agents_md_shows_and_keeps_them_out_of_git() {
    let sandbox = Sandbox::new();

    sandbox.archer_ok(&["init"]);

    assert_eq!(fs::read_to_string(sandbox.settings()).unwrap(), agents_md_settings());
    assert_eq!(sandbox.git(&["status", "--porcelain", "--untracked-files=all"]), "");
}

#[test]
fn every_installed_command_is_one_archer_hook_handles() {
    let sandbox = Sandbox::new();
    sandbox.archer_ok(&["init"]);
    let installed: serde_json::Value =
        serde_json::from_slice(&fs::read(sandbox.settings()).unwrap()).unwrap();

    for groups in installed["hooks"].as_object().unwrap().values() {
        let command = groups[0]["hooks"][0]["command"].as_str().unwrap();
        let words: Vec<&str> = command.split(' ').collect();
        assert_eq!(words[0], "archer");
        let output = sandbox.archer(&words[1..]);
        assert_eq!(output.status.code(), Some(0), "{command}");
        let log = fs::read_to_string(sandbox.root.join("s/archer/archer.log")).unwrap_or_default();
        assert!(!log.contains("not a Claude Code hook"), "{command}: {log}");
    }
}

#[test]
fn a_second_init_changes_no_byte_of_the_settings_or_exclude_file() {
    let sandbox = Sandbox::new();
    sandbox.archer_ok(&["init"]);
    let settings = fs::read(sandbox.settings()).unwrap();
    let exclude = fs::read(sandbox.exclude()).unwrap();

    let report: serde_json::Value =
        serde_json::from_str(&sandbox.archer_ok(&["init", "--json"])).unwrap();

    assert_eq!(report["changes"], serde_json::json!([]));
    assert_eq!(report["notices"][2]["kind"], "claude_hooks_installed");
    assert_eq!(fs::read(sandbox.settings()).unwrap(), settings);
    assert_eq!(fs::read(sandbox.exclude()).unwrap(), exclude);
}

#[test]
fn uninstall_gives_back_the_users_settings_byte_for_byte() {
    let sandbox = Sandbox::new();
    fs::create_dir(sandbox.repo().join(".claude")).unwrap();
    let original = "{\n    \"permissions\": {\"allow\": [\"Bash(ls:*)\"]},\n    \"hooks\": {\"Stop\": [{\"hooks\": [{\"type\": \"command\", \"command\": \"say done\"}]}]}\n}\n";
    fs::write(sandbox.settings(), original).unwrap();
    let exclude = fs::read(sandbox.exclude()).unwrap();

    sandbox.archer_ok(&["init"]);
    assert_ne!(fs::read_to_string(sandbox.settings()).unwrap(), original);
    sandbox.archer_ok(&["uninstall"]);

    assert_eq!(fs::read_to_string(sandbox.settings()).unwrap(), original);
    assert_eq!(fs::read(sandbox.exclude()).unwrap(), exclude);
}

#[test]
fn uninstall_removes_the_settings_file_and_directory_archer_created() {
    let sandbox = Sandbox::new();
    let exclude = fs::read(sandbox.exclude()).unwrap();
    sandbox.archer_ok(&["init"]);

    let stdout = sandbox.archer_ok(&["uninstall", "--json"]);

    assert!(stdout.starts_with(r#"{"v":1,"changes":"#), "{stdout}");
    let report: serde_json::Value = serde_json::from_str(&stdout).unwrap();
    assert_eq!(
        report["changes"],
        serde_json::json!([
            {"kind": "mcp_server", "worktree": "main"},
            {"kind": "claude_hooks", "worktree": "main", "deleted": "file_and_directory"},
            {"kind": "excluded", "line": "/.claude/settings.local.json", "deleted": "nothing"},
            {"kind": "wrote", "hook": "post-rewrite"},
            {"kind": "wrote", "hook": "post-commit"},
        ])
    );
    assert!(!sandbox.repo().join(".claude").exists());
    assert_eq!(fs::read(sandbox.exclude()).unwrap(), exclude);
    assert_eq!(sandbox.manifest(), None);
}

#[test]
fn invalid_settings_stop_init_before_anything_changes() {
    let sandbox = Sandbox::new();
    fs::create_dir(sandbox.repo().join(".claude")).unwrap();
    fs::write(sandbox.settings(), "{\"hooks\": [],}").unwrap();

    let output = sandbox.archer(&["init"]);

    assert_eq!(output.status.code(), Some(1));
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert!(stderr.contains(&sandbox.settings().display().to_string()), "{stderr}");
    assert!(stderr.contains("it is not valid JSON"), "{stderr}");
    assert_eq!(fs::read_to_string(sandbox.settings()).unwrap(), "{\"hooks\": [],}");
    assert!(!sandbox.hooks().join("post-commit").exists());
    assert_eq!(sandbox.manifest(), None);
}

#[test]
fn init_without_archer_on_path_installs_and_says_claude_code_will_not_find_it() {
    let sandbox = Sandbox::new();
    let git = std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default())
        .find(|dir| dir.join("git").is_file())
        .unwrap();
    if git.join("archer").exists() || git.join("claude").exists() {
        // An `archer` installed beside git is on every PATH git is on, and a real `claude`
        // there must not run.
        return;
    }

    let output = sandbox.archer_with_path(&["init"], &git);

    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert!(stdout.contains("Added Archer's hooks to .claude/settings.local.json.\n"), "{stdout}");
    assert!(
        stdout.contains(
            "There is no `archer` on your PATH, so Claude Code cannot run Archer's hooks"
        ),
        "{stdout}"
    );
    assert!(sandbox.settings().is_file());
}

#[test]
fn json_without_archer_on_path_adds_the_notice_to_the_report() {
    let sandbox = Sandbox::new();
    let git = std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default())
        .find(|dir| dir.join("git").is_file())
        .unwrap();
    if git.join("archer").exists() || git.join("claude").exists() {
        // An `archer` installed beside git is on every PATH git is on, and a real `claude`
        // there must not run.
        return;
    }

    let output = sandbox.archer_with_path(&["init", "--json"], &git);

    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    let report: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    let keys: Vec<&String> = report.as_object().unwrap().keys().collect();
    assert_eq!(keys, ["v", "changes", "notices", "untrusted_tools"]);
    let kinds: Vec<&str> = report["notices"]
        .as_array()
        .unwrap()
        .iter()
        .map(|notice| notice["kind"].as_str().unwrap())
        .collect();
    assert_eq!(kinds, ["claude_not_found", "instructions_not_asked", "archer_not_on_path"]);
    assert_eq!(report["untrusted_tools"], serde_json::json!([]));
}

/// The last line `init` printed in `sandbox`.
fn last_init_line(sandbox: &Sandbox) -> String {
    sandbox.archer_ok(&["init"]).lines().last().unwrap().to_owned()
}

#[test]
fn init_names_each_tool_it_would_run_once_trusted() {
    let cases = [
        ("eslint.config.js", "export default [];\n", "eslint"),
        (".eslintrc.json", "{}\n", "eslint"),
        ("package.json", "{\"name\": \"shop\", \"eslintConfig\": {}}\n", "eslint"),
        ("tsconfig.json", "{}\n", "tsc"),
        ("Cargo.toml", "[package]\nname = \"shop\"\n", "clippy"),
    ];
    for (file, content, tool) in cases {
        let sandbox = Sandbox::new();
        fs::write(sandbox.repo().join(file), content).unwrap();

        assert_eq!(
            last_init_line(&sandbox),
            format!(
                "This repository uses {tool}. Run `archer trust` to let Archer run it; it runs \
                 code from the repository."
            ),
            "{file}"
        );
    }
}

#[test]
fn init_names_every_tool_found_in_one_hint() {
    let sandbox = Sandbox::new();
    for file in ["eslint.config.mjs", "tsconfig.json", "Cargo.toml"] {
        fs::write(sandbox.repo().join(file), "").unwrap();
    }

    assert_eq!(
        last_init_line(&sandbox),
        "This repository uses eslint, tsc and clippy. Run `archer trust` to let Archer run \
         them; they run code from the repository."
    );
    let report: serde_json::Value =
        serde_json::from_str(&sandbox.archer_ok(&["init", "--json"])).unwrap();
    assert_eq!(report["untrusted_tools"], serde_json::json!(["eslint", "tsc", "clippy"]));
}

#[test]
fn init_gives_no_hint_in_a_trusted_repository() {
    let sandbox = Sandbox::new();
    fs::write(sandbox.repo().join("Cargo.toml"), "").unwrap();
    sandbox.archer_ok(&["trust"]);

    let stdout = sandbox.archer_ok(&["init"]);
    let report: serde_json::Value =
        serde_json::from_str(&sandbox.archer_ok(&["init", "--json"])).unwrap();

    assert!(!stdout.contains("archer trust"), "{stdout}");
    assert_eq!(report["untrusted_tools"], serde_json::json!([]));
}

#[test]
fn init_gives_no_hint_without_the_tools_configuration() {
    let sandbox = Sandbox::new();
    fs::write(sandbox.repo().join("package.json"), "{\"name\": \"shop\"}\n").unwrap();
    fs::create_dir(sandbox.repo().join("tsconfig.json")).unwrap();

    let stdout = sandbox.archer_ok(&["init"]);

    assert!(!stdout.contains("archer trust"), "{stdout}");
}

#[test]
fn init_does_not_follow_a_linked_package_json() {
    let sandbox = Sandbox::new();
    fs::write(sandbox.root.join("elsewhere.json"), "{\"eslintConfig\": {}}\n").unwrap();
    std::os::unix::fs::symlink(
        sandbox.root.join("elsewhere.json"),
        sandbox.repo().join("package.json"),
    )
    .unwrap();

    let stdout = sandbox.archer_ok(&["init"]);

    assert!(!stdout.contains("archer trust"), "{stdout}");
}

#[test]
fn init_registers_archers_mcp_server_with_claude_code_in_the_worktree() {
    let sandbox = Sandbox::new();

    sandbox.archer_ok(&["init"]);

    let repo = sandbox.repo().display().to_string();
    assert_eq!(
        sandbox.claude_log(),
        format!(
            "{repo}|mcp get archer\n\
             {repo}|mcp add --scope local archer -- {} mcp --agent claude\n",
            archer_exe().display()
        )
    );
}

#[test]
fn init_with_instructions_writes_claude_local_md_without_asking_and_keeps_it_out_of_git() {
    let sandbox = Sandbox::new();

    let stdout = sandbox.archer_ok(&["init", "--instructions"]);

    assert!(
        stdout.contains(
            "Registered Archer's MCP server with Claude Code.\n\
             Added /CLAUDE.local.md to .git/info/exclude.\n\
             Added Archer's instructions for Claude Code to CLAUDE.local.md.\n"
        ),
        "{stdout}"
    );
    let instructions = fs::read_to_string(sandbox.instructions()).unwrap();
    assert!(instructions.starts_with("<!-- archer:begin -->\n"), "{instructions}");
    assert!(instructions.contains("`list_findings`"), "{instructions}");
    assert!(instructions.contains("`resolve_finding`"), "{instructions}");
    assert!(instructions.ends_with("<!-- archer:end -->\n"), "{instructions}");
    let exclude = fs::read_to_string(sandbox.exclude()).unwrap();
    assert!(exclude.lines().any(|line| line == "/CLAUDE.local.md"), "{exclude}");
    assert_eq!(sandbox.git(&["status", "--porcelain", "--untracked-files=all"]), "");
}

#[test]
fn init_with_no_instructions_leaves_them_out_without_a_word() {
    let sandbox = Sandbox::new();

    let stdout = sandbox.archer_ok(&["init", "--no-instructions"]);

    assert!(!stdout.contains("instructions"), "{stdout}");
    assert!(!sandbox.instructions().exists());
}

#[test]
fn a_second_init_with_current_instructions_neither_changes_nor_asks_about_them() {
    let sandbox = Sandbox::new();
    sandbox.archer_ok(&["init", "--instructions"]);
    let instructions = fs::read(sandbox.instructions()).unwrap();

    let stdout = sandbox.archer_ok(&["init"]);

    assert!(
        stdout.ends_with(&format!(
            "Archer's instructions for Claude Code are already in {}.\n",
            sandbox.instructions().display()
        )),
        "{stdout}"
    );
    assert_eq!(fs::read(sandbox.instructions()).unwrap(), instructions);
}

#[test]
fn json_reports_the_instructions_as_a_change() {
    let sandbox = Sandbox::new();

    let stdout = sandbox.archer_ok(&["init", "--json", "--instructions"]);

    let report: serde_json::Value = serde_json::from_str(&stdout).unwrap();
    let changes = report["changes"].as_array().unwrap();
    assert_eq!(
        changes[changes.len() - 2..],
        [
            serde_json::json!({"kind": "excluded", "line": "/CLAUDE.local.md", "created": "nothing"}),
            serde_json::json!({"kind": "claude_instructions", "worktree": "main", "created": "file"}),
        ]
    );
    assert_eq!(report["notices"], serde_json::json!([]));
}

#[test]
fn instructions_and_no_instructions_together_are_a_usage_error() {
    let sandbox = Sandbox::new();

    let output = sandbox.archer(&["init", "--instructions", "--no-instructions"]);

    assert_eq!(output.status.code(), Some(2));
    assert!(!sandbox.hooks().join("post-commit").exists());
}

#[test]
fn uninstall_removes_the_mcp_server_and_the_instructions_archer_added() {
    let sandbox = Sandbox::new();
    sandbox.archer_ok(&["init", "--instructions"]);

    let stdout = sandbox.archer_ok(&["uninstall"]);

    assert!(
        stdout.starts_with(
            "Deleted CLAUDE.local.md, which `archer init` had created.\n\
             Removed /CLAUDE.local.md from .git/info/exclude.\n\
             Removed Archer's MCP server from Claude Code.\n"
        ),
        "{stdout}"
    );
    assert!(!sandbox.instructions().exists());
    assert!(!sandbox.claude_entry().exists());
    assert!(
        sandbox
            .claude_log()
            .ends_with(&format!("{}|mcp remove --scope local archer\n", sandbox.repo().display()))
    );
    assert_eq!(sandbox.manifest(), None);
}

#[test]
fn uninstall_with_forget_mcp_drops_the_server_record_without_running_claude() {
    let sandbox = Sandbox::new();
    sandbox.archer_ok(&["init", "--no-instructions"]);
    let log = sandbox.claude_log();

    let stdout = sandbox.archer_ok(&["uninstall", "--forget-mcp"]);

    assert_eq!(sandbox.claude_log(), log);
    assert!(
        stdout.starts_with(
            "Forgot Archer's MCP server without running `claude`. Claude Code may still list a \
             server named `archer` for this worktree; to remove it, run this here, or where the \
             worktree was when Archer registered it:\n    \
             claude mcp remove --scope local archer\n"
        ),
        "{stdout}"
    );
    assert!(!stdout.contains("Nothing to remove."), "{stdout}");
    assert!(sandbox.claude_entry().exists());
    assert_eq!(sandbox.manifest(), None);
}

#[test]
fn init_with_no_mcp_runs_no_claude_and_says_nothing_of_it() {
    let sandbox = Sandbox::new();

    let stdout = sandbox.archer_ok(&["init", "--no-mcp", "--no-instructions"]);

    assert_eq!(
        stdout,
        "Installed the post-commit hook.\n\
         Installed the post-rewrite hook.\n\
         Added /.claude/settings.local.json to .git/info/exclude.\n\
         Added Archer's hooks to .claude/settings.local.json.\n\
         Next: run `archer` in a terminal and commit as usual.\n"
    );
    assert_eq!(sandbox.claude_log(), "");
}

#[test]
fn uninstall_removes_a_server_archer_registered_before_an_init_with_no_mcp() {
    let sandbox = Sandbox::new();
    sandbox.archer_ok(&["init", "--no-instructions"]);
    sandbox.archer_ok(&["init", "--no-mcp", "--no-instructions"]);

    let stdout = sandbox.archer_ok(&["uninstall"]);

    assert!(stdout.starts_with("Removed Archer's MCP server from Claude Code.\n"), "{stdout}");
    assert!(!sandbox.claude_entry().exists());
}

#[test]
fn uninstall_leaves_archers_git_notes_and_says_how_to_delete_them() {
    let sandbox = Sandbox::new();
    sandbox.git(&["commit", "-q", "--allow-empty", "-m", "First"]);
    sandbox.git(&["notes", "--ref=refs/notes/archer", "add", "-m", "No findings.", "HEAD"]);
    let notes = sandbox.git(&["rev-parse", "refs/notes/archer"]);

    let stdout = sandbox.archer_ok(&["uninstall"]);
    let json = sandbox.archer_ok(&["uninstall", "--json"]);

    assert_eq!(
        stdout,
        "Nothing to remove.\n\
         Left the notes of Archer's reviews in refs/notes/archer, which `git log \
         --notes=archer` shows. To delete them, run:\n    \
         git update-ref -d refs/notes/archer\n"
    );
    assert!(
        json.contains(r#"{"kind":"notes_kept","command":"git update-ref -d refs/notes/archer"}"#),
        "{json}"
    );
    assert_eq!(sandbox.git(&["rev-parse", "refs/notes/archer"]), notes);
}

#[test]
fn uninstall_mentions_no_notes_when_archer_wrote_none() {
    let sandbox = Sandbox::new();
    sandbox.git(&["commit", "-q", "--allow-empty", "-m", "First"]);

    let stdout = sandbox.archer_ok(&["uninstall"]);

    assert_eq!(stdout, "Nothing to remove.\n");
}
