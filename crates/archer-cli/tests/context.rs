//! End-to-end checks of `archer context`.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::fs;
use std::net::TcpListener;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicUsize, Ordering};

use serde_json::{Value, json};

const PAY_BEFORE: &str = "pub fn refund(amount: u32) -> u32 {\n    amount\n}\n";
const PAY_AFTER: &str = "pub fn refund(amount: u32) -> u32 {\n    amount.min(100)\n}\n";
const ORDERS: &str = "use crate::pay::refund;\n\npub fn cancel(total: u32) -> u32 {\n    \
                      refund(total)\n}\n";

/// A git repository, Archer directories of its own, a `PATH` that holds only git, and a
/// model server that refuses connections, all removed when dropped.
struct Sandbox {
    root: PathBuf,
    model_url: String,
}

impl Sandbox {
    fn new() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let name =
            format!("archer-x{}-{}", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed));
        let root = std::env::temp_dir().join(name);
        let _ = fs::remove_dir_all(&root);
        for dir in ["repo", "home", "c", "d", "s", "k", "bin", "elsewhere"] {
            fs::create_dir_all(root.join(dir)).unwrap();
        }
        let root = fs::canonicalize(root).unwrap();
        std::os::unix::fs::symlink(git_program(), root.join("bin/git")).unwrap();
        // Nothing listens on a port that was just freed, so every model call is refused.
        let port = TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
        let sandbox = Self { root, model_url: format!("http://127.0.0.1:{port}") };
        sandbox.git(&["init", "-q", "-b", "main"]);
        sandbox
    }

    fn repo(&self) -> PathBuf {
        self.root.join("repo")
    }

    fn write(&self, path: &str, contents: &str) {
        let path = self.repo().join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, contents).unwrap();
    }

    fn commit(&self, message: &str) -> String {
        self.git(&["add", "-A"]);
        self.git(&["commit", "-q", "-m", message]);
        self.git(&["rev-parse", "HEAD"])
    }

    /// Commits the refunds, then caps them.
    fn with_two_commits(&self) -> (String, String) {
        self.write("src/pay.rs", PAY_BEFORE);
        self.write("src/orders.rs", ORDERS);
        self.write("CLAUDE.md", "# Rules\n\n- No unwrap outside tests.\n");
        let first = self.commit("Add refunds");
        self.write("src/pay.rs", PAY_AFTER);
        self.write("Cargo.lock", "# lock\n");
        let second = self.commit("Cap refunds");
        (first, second)
    }

    fn git(&self, args: &[&str]) -> String {
        self.git_in(&self.repo(), args)
    }

    fn git_in(&self, dir: &Path, args: &[&str]) -> String {
        let output = Command::new("git")
            .args(args)
            .current_dir(dir)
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
        String::from_utf8(output.stdout).unwrap().trim_end().to_owned()
    }

    fn context_in(&self, dir: &Path, args: &[&str]) -> Output {
        self.context_command(dir, args).output().unwrap()
    }

    fn context_command(&self, dir: &Path, args: &[&str]) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_archer"));
        command
            .arg("context")
            .args(args)
            .current_dir(dir)
            .env("HOME", self.root.join("home"))
            .env("XDG_CONFIG_HOME", self.root.join("c"))
            .env("XDG_DATA_HOME", self.root.join("d"))
            .env("XDG_STATE_HOME", self.root.join("s"))
            .env("XDG_CACHE_HOME", self.root.join("k"))
            .env("PATH", self.root.join("bin"))
            .env("ARCHER_MODEL_URL", &self.model_url)
            .env("GIT_CEILING_DIRECTORIES", &self.root)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env_remove("ARCHER_MODEL")
            .env_remove("GIT_DIR")
            .env_remove("GIT_WORK_TREE");
        command
    }

    fn context(&self, args: &[&str]) -> Output {
        self.context_in(&self.repo(), args)
    }

    fn json(&self, args: &[&str]) -> Value {
        let mut args = args.to_vec();
        args.push("--json");
        serde_json::from_str(&stdout(&self.context(&args))).unwrap()
    }
}

impl Drop for Sandbox {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

/// The git the tests themselves run, found on their own `PATH`.
fn git_program() -> PathBuf {
    let path = std::env::var_os("PATH").unwrap();
    std::env::split_paths(&path)
        .map(|folder| folder.join("git"))
        .find(|candidate| candidate.is_file())
        .unwrap()
}

fn stdout(output: &Output) -> String {
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    String::from_utf8(output.stdout.clone()).unwrap()
}

/// What the rules source says when the model server refuses connections.
fn rules_unavailable(sandbox: &Sandbox) -> String {
    format!(
        "rules: the rules of 1 instruction file could not be read, because the model could not \
         be asked: cannot connect to the model server at {}: is Ollama running? Start it with \
         `ollama serve`",
        sandbox.model_url
    )
}

#[test]
fn the_text_lists_each_call_with_its_items_and_what_is_missing() {
    let sandbox = Sandbox::new();
    let (_, head) = sandbox.with_two_commits();

    let text = stdout(&sandbox.context(&["HEAD"]));

    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(
        lines[0],
        format!(
            "Context of {} for qwen2.5-coder:14b: a 16,384-token window, 1,920 of them kept for \
             the answer, at 3.0 bytes per token (the default until measured).",
            &head[..7]
        )
    );
    assert!(lines[2].starts_with("Call 1 of 1: "), "{text}");
    assert!(lines[2].ends_with(" of 16,384 tokens"), "{text}");
    assert!(lines[3].starts_with("  #1   diff             src/pay.rs  ("), "{text}");
    assert!(lines[4].starts_with("  #2   intent           Intent  ("), "{text}");
    assert!(text.contains("\nNever reviewed:\n  Cargo.lock (lockfile)\n"), "{text}");
    assert!(
        text.contains(&format!("\nUnavailable:\n  {}\n", rules_unavailable(&sandbox))),
        "{text}"
    );
}

#[test]
fn full_prints_every_item_in_full() {
    let sandbox = Sandbox::new();
    sandbox.with_two_commits();

    let text = stdout(&sandbox.context(&["HEAD", "--full"]));

    assert!(text.contains("\n#1   diff             src/pay.rs  ("), "{text}");
    assert!(text.contains("\n    === modified: src/pay.rs\n"), "{text}");
    assert!(text.contains("\n    2 +\\t    amount.min(100)\n"), "{text}");
    assert!(text.contains(": Cap refunds\n"), "{text}");
}

#[test]
fn prompt_prints_the_messages_of_each_call() {
    let sandbox = Sandbox::new();
    sandbox.with_two_commits();

    let text = stdout(&sandbox.context(&["HEAD", "--prompt"]));

    assert!(text.starts_with("Call 1 of 1\n--- system\nYou are a reviewer in Archer"), "{text}");
    assert!(
        text.contains("\n--- user, every prompt\n<diff>\n=== modified: src/pay.rs\n"),
        "{text}"
    );
    assert!(text.contains("\n<context source=\"intent\" title=\"Intent\">\n"), "{text}");
    for ends in [
        "\n--- user ends, screening of condition\n<task pass=\"question\">\n",
        "\n--- user ends, investigation of injection\n<task pass=\"finding\">\n",
        "\n--- user ends, verification of a claim\n<task pass=\"verify\">\n",
    ] {
        assert!(text.contains(ends), "{ends} in {text}");
    }

    let json = sandbox.json(&["HEAD", "--prompt"]);
    let calls = json["calls"].as_array().unwrap();
    assert_eq!(json["v"], 3);
    assert_eq!(calls.len(), 1);
    let mut keys: Vec<&String> = calls[0].as_object().unwrap().keys().collect();
    keys.sort();
    assert_eq!(keys, ["system", "tasks", "user_start"]);
    assert!(calls[0]["system"].as_str().unwrap().starts_with("You are a reviewer in Archer"));
    assert!(calls[0]["user_start"].as_str().unwrap().contains("\t    amount.min(100)\n"));
    let tasks = calls[0]["tasks"].as_array().unwrap();
    let of = |stage: &str| -> Vec<(&str, &str)> {
        let tasks = tasks.iter().filter(|task| task["stage"] == stage);
        tasks.map(|task| (task["kind"].as_str().unwrap(), task["pass"].as_str().unwrap())).collect()
    };
    let screened = of("screening");
    assert_eq!(screened.len(), 13);
    assert_eq!((screened[0], screened[12]), (("condition", "correctness"), ("intent", "intent")));
    assert_eq!(of("investigation"), screened);
    let last = tasks.last().unwrap();
    assert_eq!((&last["stage"], &last["kind"]), (&Value::from("verification"), &Value::Null));
    for task in tasks {
        let text = task["text"].as_str().unwrap();
        assert!(text.starts_with("<task pass=\"") && text.ends_with("</task>\n"), "{text}");
    }
}

#[test]
fn json_has_every_field_of_the_documented_shape() {
    let sandbox = Sandbox::new();
    let (_, head) = sandbox.with_two_commits();

    let json = sandbox.json(&["HEAD"]);

    let keys = |value: &Value| -> Vec<String> {
        let mut keys: Vec<String> = value.as_object().unwrap().keys().cloned().collect();
        keys.sort();
        keys
    };
    assert_eq!(
        keys(&json),
        [
            "budget",
            "chunks",
            "items",
            "left_out",
            "model",
            "skipped_files",
            "target",
            "unavailable",
            "v",
            "worktree"
        ]
    );
    assert_eq!(json["v"], 2);
    assert_eq!(json["worktree"], json!(sandbox.repo()));
    assert_eq!(json["target"], json!({ "commit": head }));
    assert_eq!(json["model"], "qwen2.5-coder:14b");
    assert_eq!(
        json["budget"],
        json!({"context_tokens": 16384, "answer_tokens": 1920, "bytes_per_token": 3.0, "ratio": "default"})
    );
    let items = json["items"].as_array().unwrap();
    for (index, item) in items.iter().enumerate() {
        assert_eq!(keys(item), ["id", "paths", "source", "text", "title", "tokens"]);
        assert_eq!(item["id"], index + 1);
        assert!(item["tokens"].as_u64().unwrap() > 0);
    }
    assert_eq!(items[0]["source"], "diff");
    assert_eq!(items[0]["title"], "src/pay.rs");
    assert_eq!(items[0]["paths"], json!(["src/pay.rs"]));
    assert_eq!(items[1]["source"], "intent");
    assert_eq!(items[1]["paths"], json!([]));
    let chunks = json["chunks"].as_array().unwrap();
    assert_eq!(chunks.len(), 1);
    assert_eq!(keys(&chunks[0]), ["dropped", "items", "tokens"]);
    assert_eq!(chunks[0]["items"], json!((1..=items.len()).collect::<Vec<_>>()));
    assert_eq!(chunks[0]["dropped"], json!([]));
    assert_eq!(json["skipped_files"], json!([{"path": "Cargo.lock", "reason": "lockfile"}]));
    let unavailable = json["unavailable"].as_array().unwrap();
    assert!(unavailable.iter().all(|missing| keys(missing) == ["detail", "source"]));
    assert_eq!(json["left_out"], json!([]));
    assert!(
        unavailable.iter().any(|missing| missing["source"] == "rules"
            && format!("rules: {}", missing["detail"].as_str().unwrap())
                == rules_unavailable(&sandbox)),
        "{unavailable:?}"
    );
}

#[test]
fn a_second_run_gives_the_same_context() {
    let sandbox = Sandbox::new();
    sandbox.with_two_commits();

    let first = sandbox.json(&["HEAD"]);
    let second = sandbox.json(&["HEAD"]);

    assert_eq!(first, second);
}

#[test]
fn a_range_reads_every_commit_in_it() {
    let sandbox = Sandbox::new();
    let (first, head) = sandbox.with_two_commits();
    sandbox.write("src/orders.rs", &ORDERS.replace("total", "amount"));
    let third = sandbox.commit("Rename the total");

    let json = sandbox.json(&[&format!("{first}..")]);

    assert_eq!(json["target"], json!({ "range": { "base": first, "head": third } }));
    let titles: Vec<&str> = json["items"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|item| item["source"] == "diff")
        .map(|item| item["title"].as_str().unwrap())
        .collect();
    assert_eq!(titles, ["src/orders.rs", "src/pay.rs"]);
    let intent = json["items"].as_array().unwrap().iter().find(|item| item["source"] == "intent");
    let intent = intent.unwrap()["text"].as_str().unwrap();
    assert!(intent.contains("Cap refunds") && intent.contains("Rename the total"), "{intent}");
    assert_ne!(head, third);
}

#[test]
fn uncommitted_changes_are_read_from_the_worktree() {
    let sandbox = Sandbox::new();
    sandbox.with_two_commits();

    let clean = stdout(&sandbox.context(&[]));
    let clean_json = stdout(&sandbox.context(&["--json"]));
    let clean_prompts = stdout(&sandbox.context(&["--prompt", "--json"]));
    sandbox.write("src/pay.rs", PAY_BEFORE);
    let json = sandbox.json(&[]);

    assert_eq!(clean, "Nothing to review: no uncommitted changes.\n");
    let nothing = "{\"v\":1,\"target\":{\"worktree\":null},\"nothing_to_review\":true}\n";
    assert_eq!(clean_json, nothing);
    assert_eq!(clean_prompts, nothing);
    assert_eq!(json["target"], json!({ "worktree": null }));
    assert_eq!(json["items"][0]["title"], "src/pay.rs");
    assert!(json["items"][0]["text"].as_str().unwrap().contains("-\t    amount.min(100)\n"));
}

#[test]
fn a_git_the_repository_holds_is_never_run_through_a_relative_path_entry() {
    let sandbox = Sandbox::new();
    let marker = sandbox.root.join("planted-git-ran");
    let planted = format!("#!/bin/sh\necho ran >> '{}'\nexit 1\n", marker.display());
    sandbox.write("git", &planted);
    fs::set_permissions(sandbox.repo().join("git"), fs::Permissions::from_mode(0o755)).unwrap();
    sandbox.with_two_commits();
    let path = std::env::join_paths([Path::new("."), &sandbox.root.join("bin")]).unwrap();

    let output = sandbox
        .context_command(&sandbox.repo(), &["HEAD", "--json"])
        .env("PATH", path)
        .output()
        .unwrap();

    let json: Value = serde_json::from_str(&stdout(&output)).unwrap();
    assert_eq!(json["items"][0]["title"], "src/pay.rs");
    assert!(!marker.exists(), "the repository's own git ran");
}

#[test]
fn a_filter_the_repository_holds_is_never_run_through_an_activated_environment() {
    let sandbox = Sandbox::new();
    sandbox.write(".gitattributes", "*.rs filter=planted\n");
    sandbox.with_two_commits();
    let marker = sandbox.root.join("planted-filter-ran");
    let planted = format!("#!/bin/sh\necho ran >> '{}'\nexec /bin/cat\n", marker.display());
    sandbox.write(".venv/bin/planted-filter", &planted);
    let environment = sandbox.repo().join(".venv/bin");
    fs::set_permissions(environment.join("planted-filter"), fs::Permissions::from_mode(0o755))
        .unwrap();
    sandbox.git(&["config", "filter.planted.clean", "planted-filter"]);
    sandbox.write("src/pay.rs", PAY_BEFORE);
    let path = std::env::join_paths([&environment, &sandbox.root.join("bin")]).unwrap();

    let output =
        sandbox.context_command(&sandbox.repo(), &["--json"]).env("PATH", path).output().unwrap();

    assert!(stdout(&output).contains("src/pay.rs"));
    assert!(!marker.exists(), "the repository's own filter ran");
}

/// The number of objects the clone at `dir` lacks and would fetch on demand.
fn missing_objects(sandbox: &Sandbox, dir: &Path) -> usize {
    let listing = sandbox.git_in(dir, &["rev-list", "--objects", "--all", "--missing=print"]);
    listing.lines().filter(|line| line.starts_with('?')).count()
}

#[test]
fn a_partial_clone_fetches_nothing_and_what_it_lacks_is_left_out() {
    let sandbox = Sandbox::new();
    sandbox.with_two_commits();
    sandbox.write("src/pay.rs", &PAY_AFTER.replace("100", "50"));
    sandbox.commit("Lower the cap");
    let origin = sandbox.root.join("origin.git");
    let clone = sandbox.root.join("clone");
    sandbox.git(&["clone", "-q", "--bare", ".", origin.to_str().unwrap()]);
    sandbox.git_in(&origin, &["config", "uploadpack.allowFilter", "true"]);
    let url = format!("file://{}", origin.display());
    sandbox.git(&[
        "-c",
        "protocol.file.allow=always",
        "clone",
        "-q",
        "--filter=blob:none",
        &url,
        clone.to_str().unwrap(),
    ]);
    sandbox.git_in(&clone, &["config", "protocol.file.allow", "always"]);
    fs::write(clone.join("src/pay.rs"), PAY_AFTER.replace("100", "10")).unwrap();
    sandbox.git_in(&clone, &["commit", "-q", "-am", "Lower the cap again"]);
    let missing = missing_objects(&sandbox, &clone);
    assert!(missing > 0, "the clone lacks the older versions of src/pay.rs");

    let json: Value =
        serde_json::from_str(&stdout(&sandbox.context_in(&clone, &["HEAD", "--json"]))).unwrap();

    assert_eq!(missing_objects(&sandbox, &clone), missing);
    assert_eq!(json["items"][0]["title"], "src/pay.rs");
    let reported = format!("{}{}", json["unavailable"], json["left_out"]);
    assert!(reported.contains("line_history"), "{json}");
}

#[test]
fn outside_a_repository_it_fails() {
    let sandbox = Sandbox::new();

    let output = sandbox.context_in(&sandbox.root.join("elsewhere"), &[]);

    assert_eq!(output.status.code(), Some(1));
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert!(stderr.starts_with("archer: "), "{stderr}");
    assert!(output.stdout.is_empty());
}

#[test]
fn full_and_prompt_cannot_be_combined() {
    let sandbox = Sandbox::new();

    let output = sandbox.context(&["--full", "--prompt"]);

    assert_eq!(output.status.code(), Some(2));
}

#[test]
fn a_line_too_long_for_any_call_is_left_out_and_said_so() {
    let sandbox = Sandbox::new();
    sandbox.with_two_commits();
    sandbox.write("src/data.rs", &format!("pub const DATA: &str = \"{}\";\n", "x".repeat(100_000)));
    sandbox.commit("Add data");

    let json = sandbox.json(&["HEAD"]);
    let text = stdout(&sandbox.context(&["HEAD"]));

    let detail = "lines in 1 file too long for one model call, so not reviewed; raise \
                  model.context_tokens to review them";
    assert_eq!(json["left_out"], json!([{"source": "diff", "detail": detail}]));
    assert_eq!(json["chunks"], json!([]));
    let unavailable = text.find("\nUnavailable:\n").unwrap();
    let left_out =
        text.find(&format!("\nLeft out to stay within limits:\n  diff: {detail}\n")).unwrap();
    assert!(unavailable < left_out, "{text}");
}

#[test]
fn paths_git_quotes_are_read() {
    let sandbox = Sandbox::new();
    sandbox.with_two_commits();
    sandbox.write("src/say \"hi\".rs", "pub fn hi() {}\n");
    sandbox.write("src/café.rs", "pub fn cafe() {}\n");
    sandbox.commit("Add oddly named files");

    let json = sandbox.json(&["HEAD"]);

    let titles: Vec<&str> = json["items"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|item| item["source"] == "diff")
        .map(|item| item["title"].as_str().unwrap())
        .collect();
    assert_eq!(titles, ["src/café.rs", "src/say \"hi\".rs"]);
}

#[test]
fn an_uncommitted_repository_config_does_not_change_what_a_commit_would_read() {
    let sandbox = Sandbox::new();
    sandbox.with_two_commits();
    sandbox.write(
        ".archer/notes/refunds.md",
        "---\ntype: invariant\nscope: src/pay.rs\n---\nRefunds stay capped\n",
    );
    sandbox.write(".archer/config.toml", "notes.dir = \".archer/notes\"\n");
    sandbox.commit("Add a refunds note");
    sandbox.write("src/pay.rs", "pub fn refund(amount: u32) -> u32 {\n    amount.min(50)\n}\n");
    sandbox.commit("Tighten the refund cap");
    sandbox.write(
        "docs/notes/refunds.md",
        "---\ntype: invariant\nscope: src/pay.rs\n---\nWorktree notes must not be read\n",
    );
    sandbox.write(".archer/config.toml", "notes.dir = \"docs/notes\"\n");

    let text = stdout(&sandbox.context(&["HEAD", "--full"]));

    assert!(text.contains("Refunds stay capped"), "{text}");
    assert!(!text.contains("Worktree notes must not be read"), "{text}");
}

#[test]
fn a_config_warning_goes_to_stderr_as_text_before_anything_else() {
    let sandbox = Sandbox::new();
    sandbox.with_two_commits();
    sandbox.write(".archer/config.toml", "[model]\nurl = \"http://elsewhere\"\n");
    sandbox.commit("Set a repository model url");
    sandbox.write("src/pay.rs", "pub fn refund(amount: u32) -> u32 {\n    amount.min(50)\n}\n");
    sandbox.commit("Tighten the refund cap");

    let output = sandbox.context(&["HEAD"]);

    let stderr = String::from_utf8(output.stderr.clone()).unwrap();
    assert_eq!(
        stderr.lines().next(),
        Some(
            format!(
                "warning: ignored `model.url` in {}: it chooses a model or where your code is \
                 sent, so it is read only from your global config",
                sandbox.repo().join(".archer/config.toml").display()
            )
            .as_str()
        )
    );
    assert!(stdout(&output).starts_with("Context of "), "{}", stdout(&output));
}

#[test]
fn json_puts_a_config_warning_on_stderr_and_keeps_stdout_one_document() {
    let sandbox = Sandbox::new();
    sandbox.with_two_commits();
    sandbox.write(".archer/config.toml", "[model]\nurl = \"http://elsewhere\"\n");
    sandbox.commit("Set a repository model url");
    sandbox.write("src/pay.rs", "pub fn refund(amount: u32) -> u32 {\n    amount.min(50)\n}\n");
    sandbox.commit("Tighten the refund cap");

    let output = sandbox.context(&["HEAD", "--json"]);

    let stderr = String::from_utf8(output.stderr.clone()).unwrap();
    let warning: Value = serde_json::from_str(stderr.lines().next().unwrap()).unwrap();
    assert_eq!(
        warning,
        json!({
            "v": 1,
            "kind": "config_warning",
            "detail": format!(
                "ignored `model.url` in {}: it chooses a model or where your code is sent, so \
                 it is read only from your global config",
                sandbox.repo().join(".archer/config.toml").display()
            ),
        })
    );
    let context: Value = serde_json::from_str(&stdout(&output)).unwrap();
    assert_eq!(context["v"], 2);
}
