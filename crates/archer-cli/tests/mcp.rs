//! End-to-end checks of `archer mcp`, the MCP server, run as an agent client runs it.

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

use serde_json::{Value, json};
use tempfile::TempDir;

/// A home, XDG directories and a git repository of its own for one test, removed when
/// dropped.
struct Sandbox {
    root: PathBuf,
    _dir: TempDir,
}

impl Sandbox {
    fn new() -> Sandbox {
        let dir = tempfile::Builder::new().prefix("archer-mcp-").tempdir().unwrap();
        let root = fs::canonicalize(dir.path()).unwrap();
        fs::create_dir(root.join("home")).unwrap();
        Sandbox { root, _dir: dir }
    }

    fn git_repo(&self) -> PathBuf {
        let dir = self.root.join("shop");
        fs::create_dir(&dir).unwrap();
        let status = self.command("git", &dir).args(["init", "--quiet"]).status().unwrap();
        assert!(status.success(), "git init failed in {}", dir.display());
        dir
    }

    /// `program`, run in `dir`, seeing only this sandbox's home, XDG directories and
    /// repository.
    fn command(&self, program: &str, dir: &Path) -> Command {
        let mut command = Command::new(program);
        command
            .current_dir(dir)
            .env("HOME", self.root.join("home"))
            .env("XDG_CONFIG_HOME", self.root.join("config"))
            .env("XDG_DATA_HOME", self.root.join("data"))
            .env("XDG_STATE_HOME", self.root.join("state"))
            .env("XDG_CACHE_HOME", self.root.join("cache"))
            .env("XDG_RUNTIME_DIR", self.root.join("runtime"))
            .env("GIT_CEILING_DIRECTORIES", &self.root)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env_remove("GIT_DIR")
            .env_remove("GIT_WORK_TREE")
            .env_remove("GIT_COMMON_DIR")
            .env_remove("GIT_INDEX_FILE");
        command
    }

    /// Runs `archer` with `args` in `dir`, writes `input` to its stdin, then closes it.
    fn archer(&self, dir: &Path, args: &[&str], input: &str) -> Output {
        let mut child = self
            .command(env!("CARGO_BIN_EXE_archer"), dir)
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let mut stdin = child.stdin.take().unwrap();
        stdin.write_all(input.as_bytes()).unwrap();
        drop(stdin);
        child.wait_with_output().unwrap()
    }
}

#[test]
fn an_agent_client_initializes_lists_the_tools_and_calls_one_on_stdout_alone() {
    let sandbox = Sandbox::new();
    let repo = sandbox.git_repo();
    let messages = [
        json!({ "jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {
            "protocolVersion": "2025-06-18", "capabilities": {},
            "clientInfo": { "name": "test-client", "version": "1.0" } } }),
        json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }),
        json!({ "jsonrpc": "2.0", "id": 2, "method": "tools/list" }),
        json!({ "jsonrpc": "2.0", "id": "three", "method": "tools/call",
                "params": { "name": "list_findings", "arguments": {} } }),
    ];
    let input: String = messages.iter().map(|message| message.to_string() + "\n").collect();

    let output = sandbox.archer(&repo, &["mcp"], &input);

    assert!(output.status.success(), "{output:?}");
    let stdout = String::from_utf8(output.stdout).unwrap();
    let responses: Vec<Value> = stdout
        .lines()
        .map(|line| serde_json::from_str(line).unwrap_or_else(|_| panic!("not JSON: {line}")))
        .collect();
    assert_eq!(responses.len(), 3, "{stdout}");
    for response in &responses {
        assert_eq!(response["jsonrpc"], json!("2.0"), "{response}");
        assert!(response.get("result").is_some(), "{response}");
    }
    let ids: Vec<&Value> = responses.iter().map(|response| &response["id"]).collect();
    assert_eq!(ids, [&json!(1), &json!(2), &json!("three")]);
    assert_eq!(responses[0]["result"]["serverInfo"]["name"], json!("archer"));
    assert_eq!(responses[1]["result"]["tools"].as_array().unwrap().len(), 2);
    let listing = &responses[2]["result"];
    assert_eq!(listing["isError"], json!(false), "{listing}");
    assert_eq!(listing["content"][0]["text"], json!("No open findings in this worktree."));
    assert!(!sandbox.root.join("data").join("archer").join("archer.db").exists());
}

#[test]
fn json_is_a_usage_error_for_the_mcp_server() {
    let sandbox = Sandbox::new();
    let repo = sandbox.git_repo();

    let output = sandbox.archer(&repo, &["mcp", "--json"], "");

    assert_eq!(output.status.code(), Some(2), "{output:?}");
    assert!(output.stdout.is_empty(), "{output:?}");
    assert!(String::from_utf8_lossy(&output.stderr).contains("--json"), "{output:?}");
}
