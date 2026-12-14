//! End-to-end checks of `archer lsp`, the language server, run as an editor runs it.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

use archer_core::finding::{
    self, Category, FindingId, MinConfidence, NewFinding, Origin, Pass, Severity, Stored, Threshold,
};
use archer_core::queue::{self, Enqueued, NewJob, Priority, Request, Target};
use archer_core::store::Store;
use archer_core::time::Timestamp;
use serde_json::{Value, json};
use tempfile::TempDir;

const COMMIT: &str = "9fceb02d0ae598e95dc970b74767f19372d61af8";

/// A home, XDG directories and a git repository of its own for one test, removed when
/// dropped.
struct Sandbox {
    root: PathBuf,
    _dir: TempDir,
}

impl Sandbox {
    fn new() -> Sandbox {
        let dir = tempfile::Builder::new().prefix("archer-lsp-").tempdir().unwrap();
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
    fn archer(&self, dir: &Path, args: &[&str], input: &[u8]) -> Output {
        let mut child = self
            .command(env!("CARGO_BIN_EXE_archer"), dir)
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let mut stdin = child.stdin.take().unwrap();
        stdin.write_all(input).unwrap();
        drop(stdin);
        child.wait_with_output().unwrap()
    }

    fn store(&self) -> Store {
        let dir = self.root.join("data").join("archer");
        fs::create_dir_all(&dir).unwrap();
        Store::open(&dir.join("archer.db")).unwrap()
    }
}

/// Stores one finding about `payments/refund.py`, as found by a review of `worktree`.
fn seed_finding(store: &mut Store, worktree: &Path) -> FindingId {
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
    let refund = NewFinding {
        path: "payments/refund.py".to_owned(),
        line_start: 88,
        line_end: 88,
        pass: Pass::Correctness,
        category: Category::Logic,
        severity: Severity::High,
        confidence: 0.82,
        title: "Refund can exceed the captured amount".to_owned(),
        body: "`amount` is compared with the order total.".to_owned(),
        evidence: "if amount <= order.total:".to_owned(),
    };
    let min_confidence = MinConfidence::try_from(0.5).unwrap();
    let threshold = Threshold { min_severity: Severity::Medium, min_confidence };
    match finding::store(store, &origin, &refund, &[], threshold, now).unwrap() {
        Stored::Inserted(id) => id,
        other => panic!("expected a new finding, got {other:?}"),
    }
}

/// `messages`, each framed with its `Content-Length`, as an editor sends them.
fn framed(messages: &[Value]) -> Vec<u8> {
    let mut bytes = Vec::new();
    for message in messages {
        let body = message.to_string();
        bytes.extend_from_slice(format!("Content-Length: {}\r\n\r\n{body}", body.len()).as_bytes());
    }
    bytes
}

/// Every message in `output`, which must hold nothing but framed messages.
fn unframed(mut output: &[u8]) -> Vec<Value> {
    let mut messages = Vec::new();
    while !output.is_empty() {
        let text = std::str::from_utf8(output).unwrap();
        let header_end = text.find("\r\n\r\n").unwrap();
        let length: usize =
            text[..header_end].strip_prefix("Content-Length: ").unwrap().parse().unwrap();
        let body = &output[header_end + 4..header_end + 4 + length];
        messages.push(serde_json::from_slice(body).unwrap());
        output = &output[header_end + 4 + length..];
    }
    messages
}

#[test]
fn an_editor_sees_the_worktrees_finding_where_its_code_is_now_and_the_server_exits_cleanly() {
    let sandbox = Sandbox::new();
    let repo = sandbox.git_repo();
    let id = seed_finding(&mut sandbox.store(), &repo);
    let uri = format!("file://{}/payments/refund.py", repo.display());
    let input = framed(&[
        json!({ "jsonrpc": "2.0", "id": 0, "method": "initialize",
                "params": { "processId": null, "rootUri": format!("file://{}", repo.display()),
                            "capabilities": {} } }),
        json!({ "jsonrpc": "2.0", "method": "initialized", "params": {} }),
        json!({ "jsonrpc": "2.0", "method": "textDocument/didOpen",
                "params": { "textDocument": {
                    "uri": uri, "languageId": "python", "version": 3,
                    "text": "def refund(order, amount):\n    # é\n    if amount <= order.total:\n" } } }),
        json!({ "jsonrpc": "2.0", "id": 1, "method": "shutdown" }),
        json!({ "jsonrpc": "2.0", "method": "exit" }),
    ]);

    let output = sandbox.archer(&repo, &["lsp"], &input);

    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{:?}: {stderr}", output.status);
    let messages = unframed(&output.stdout);
    assert_eq!(messages.len(), 3, "{messages:?}");
    assert_eq!(messages[0]["id"], json!(0));
    assert_eq!(messages[0]["result"]["capabilities"]["positionEncoding"], json!("utf-16"));
    let published = &messages[1];
    assert_eq!(published["method"], json!("textDocument/publishDiagnostics"));
    assert_eq!(published["params"]["uri"], json!(uri));
    assert_eq!(published["params"]["version"], json!(3));
    let diagnostics = published["params"]["diagnostics"].as_array().unwrap();
    assert_eq!(diagnostics.len(), 1, "{published}");
    assert_eq!(
        diagnostics[0]["range"],
        json!({ "start": { "line": 2, "character": 0 }, "end": { "line": 2, "character": 29 } })
    );
    assert_eq!(diagnostics[0]["severity"], json!(2));
    assert_eq!(diagnostics[0]["source"], json!("archer"));
    assert_eq!(diagnostics[0]["code"], json!(id));
    assert!(
        diagnostics[0]["message"]
            .as_str()
            .unwrap()
            .starts_with("A local model claims (high): Refund can exceed the captured amount\n"),
        "{published}"
    );
    assert_eq!(messages[2], json!({ "jsonrpc": "2.0", "id": 1, "result": null }));
}

#[test]
fn exiting_without_shutdown_exits_with_status_1() {
    let sandbox = Sandbox::new();
    let repo = sandbox.git_repo();
    let input = framed(&[
        json!({ "jsonrpc": "2.0", "id": 0, "method": "initialize", "params": { "capabilities": {} } }),
        json!({ "jsonrpc": "2.0", "method": "exit" }),
    ]);

    let output = sandbox.archer(&repo, &["lsp"], &input);

    assert_eq!(output.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&output.stderr).contains("shut down"), "{output:?}");
    assert!(!sandbox.root.join("data").join("archer").join("archer.db").exists());
}

#[test]
fn json_is_a_usage_error() {
    let sandbox = Sandbox::new();
    let repo = sandbox.git_repo();

    let output = sandbox.archer(&repo, &["lsp", "--json"], b"");

    assert_eq!(output.status.code(), Some(2));
    assert!(output.stdout.is_empty());
    assert!(String::from_utf8_lossy(&output.stderr).contains("no --json"), "{output:?}");
}

#[test]
fn a_malformed_header_block_is_skipped_and_the_next_message_is_answered() {
    let sandbox = Sandbox::new();
    let repo = sandbox.git_repo();
    let mut input = b"Content-Length: 2\r\nnot a header\r\n\r\n{}".to_vec();
    input.extend(framed(&[
        json!({ "jsonrpc": "2.0", "id": 0, "method": "initialize", "params": { "capabilities": {} } }),
        json!({ "jsonrpc": "2.0", "id": 1, "method": "shutdown" }),
        json!({ "jsonrpc": "2.0", "method": "exit" }),
    ]));

    let output = sandbox.archer(&repo, &["lsp"], &input);

    assert!(output.status.success(), "{output:?}");
    let messages = unframed(&output.stdout);
    assert_eq!(messages.len(), 3, "{messages:?}");
    assert_eq!(messages[0]["id"], json!(0));
    assert_eq!(messages[1]["method"], json!("window/logMessage"));
    assert_eq!(messages[2], json!({ "jsonrpc": "2.0", "id": 1, "result": null }));
}

#[test]
fn a_client_that_stops_reading_before_shutdown_ends_with_status_1() {
    let sandbox = Sandbox::new();
    let repo = sandbox.git_repo();
    let mut child = sandbox
        .command(env!("CARGO_BIN_EXE_archer"), &repo)
        .arg("lsp")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    drop(child.stdout.take());
    let mut stdin = child.stdin.take().unwrap();
    stdin
        .write_all(&framed(&[json!({ "jsonrpc": "2.0", "id": 0, "method": "initialize",
                                     "params": { "capabilities": {} } })]))
        .unwrap();

    let output = child.wait_with_output().unwrap();

    drop(stdin);
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    assert!(String::from_utf8_lossy(&output.stderr).contains("stdout"), "{output:?}");
}

/// The verdicts recorded on finding `id`, oldest first, as (verdict, reason, actor).
fn verdicts(sandbox: &Sandbox, id: FindingId) -> Vec<(String, String, String)> {
    let database = sandbox.root.join("data").join("archer").join("archer.db");
    let conn = rusqlite::Connection::open(database).unwrap();
    let mut statement = conn
        .prepare("SELECT verdict, reason, actor FROM verdicts WHERE finding_id = ?1 ORDER BY id")
        .unwrap();
    statement
        .query_map([id.to_string().parse::<i64>().unwrap()], |row| {
            Ok((row.get(0)?, row.get(1)?, row.get(2)?))
        })
        .unwrap()
        .collect::<rusqlite::Result<_>>()
        .unwrap()
}

#[test]
fn an_editor_snoozes_a_finding_then_rejects_it_with_a_reason_chosen_from_a_message() {
    let sandbox = Sandbox::new();
    let repo = sandbox.git_repo();
    let id = seed_finding(&mut sandbox.store(), &repo);
    let uri = format!("file://{}/payments/refund.py", repo.display());
    let input = framed(&[
        json!({ "jsonrpc": "2.0", "id": 0, "method": "initialize",
                "params": { "processId": null,
                            "capabilities": { "window": { "showMessage": {} } } } }),
        json!({ "jsonrpc": "2.0", "method": "initialized", "params": {} }),
        json!({ "jsonrpc": "2.0", "method": "textDocument/didOpen",
                "params": { "textDocument": {
                    "uri": uri, "languageId": "python", "version": 1,
                    "text": "def refund(order, amount):\n    if amount <= order.total:\n" } } }),
        json!({ "jsonrpc": "2.0", "id": 1, "method": "workspace/executeCommand",
                "params": { "command": "archer.snoozeForADay", "arguments": [id] } }),
        json!({ "jsonrpc": "2.0", "id": 2, "method": "workspace/executeCommand",
                "params": { "command": "archer.reject", "arguments": [id] } }),
        // The server numbers its own requests from 1, so its question about the reason is 1.
        json!({ "jsonrpc": "2.0", "id": 1, "result": { "title": "Intended behaviour" } }),
        json!({ "jsonrpc": "2.0", "id": 3, "method": "shutdown" }),
        json!({ "jsonrpc": "2.0", "method": "exit" }),
    ]);

    let output = sandbox.archer(&repo, &["lsp"], &input);

    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{:?}: {stderr}", output.status);
    let messages = unframed(&output.stdout);
    let diagnostics: Vec<usize> = messages
        .iter()
        .filter(|message| message["method"] == "textDocument/publishDiagnostics")
        .map(|message| message["params"]["diagnostics"].as_array().unwrap().len())
        .collect();
    // Rejecting the finding the snooze already hid changes no mark, so nothing is published.
    assert_eq!(diagnostics, [1, 0], "{messages:?}");
    let question = messages
        .iter()
        .find(|message| message["method"] == "window/showMessageRequest")
        .unwrap_or_else(|| panic!("no question in {messages:?}"));
    assert_eq!(question["id"], json!(1));
    for answered in [1, 2, 3] {
        let response = messages
            .iter()
            .find(|message| message["id"] == answered && message.get("method").is_none());
        assert_eq!(response.map(|response| &response["result"]), Some(&Value::Null), "{answered}");
    }
    assert!(
        !messages.iter().any(|message| message["method"] == "window/showMessage"),
        "{messages:?}"
    );
    let state = finding::get(&sandbox.store(), id).unwrap().unwrap().state;
    assert_eq!(state.as_str(), "rejected");
    assert_eq!(
        verdicts(&sandbox, id),
        [("rejected".to_owned(), "Intended behaviour".to_owned(), "user".to_owned())]
    );
}
