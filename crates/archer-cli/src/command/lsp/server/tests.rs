use std::ffi::OsStr;
use std::fs;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::process::Command;

use archer_core::finding::{
    self, Category, FindingId, MinConfidence, NewFinding, Origin, Pass, Severity, Stored, Threshold,
};
use archer_core::queue::{self, Enqueued, NewJob, Priority, Request, Target};
use archer_core::store::Store;
use archer_core::time::Timestamp;
use serde_json::{Value, json};
use tempfile::TempDir;

use super::{Exit, Server, file_path, percent_decoded};
use crate::command::lsp::findings::Worktree;
use crate::command::lsp::framing::Frame;

const COMMIT: &str = "9fceb02d0ae598e95dc970b74767f19372d61af8";
const EVIDENCE: &str = "if amount <= order.total:";

/// A worktree folder and a database of their own, removed when dropped. The worktree is
/// not a git repository: the server only needs its root and the git directory that names its
/// repository in the database.
struct Fixture {
    dir: TempDir,
    root: PathBuf,
}

impl Fixture {
    fn new() -> Fixture {
        let dir = TempDir::new().unwrap();
        let root = fs::canonicalize(dir.path()).unwrap().join("shop");
        fs::create_dir(&root).unwrap();
        Fixture { dir, root }
    }

    fn database(&self) -> PathBuf {
        self.dir.path().join("archer.db")
    }

    fn worktree(&self) -> Worktree {
        Worktree { root: self.root.clone(), git_dir: self.root.join(".git") }
    }

    /// A server started in the worktree.
    fn server(&self) -> Server {
        Server::new(Some(self.worktree()), self.database())
    }

    fn uri(&self, path: &str) -> String {
        format!("file://{}/{path}", self.root.display())
    }

    /// Stores `finding` as found by a review of `worktree`, of the fixture's repository,
    /// gated by `min_severity`.
    fn seed_in(&self, worktree: &Path, finding: &NewFinding, min_severity: Severity) -> FindingId {
        let mut store = Store::open(&self.database()).unwrap();
        let now = Timestamp::now();
        let repo = queue::register_repo(&mut store, &self.root.join(".git"), now).unwrap();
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
        | Enqueued::AlreadyDone(job)) = queue::enqueue(&mut store, &job, now).unwrap();
        let origin = Origin {
            job,
            commit: Some(COMMIT.parse().unwrap()),
            model: "qwen2.5-coder:14b".to_owned(),
            prompt_version: 1,
        };
        // The seeded findings are 0.8 to 0.82 confident: gate them on severity alone.
        let min_confidence = MinConfidence::try_from(0.5).unwrap();
        let threshold = Threshold { min_severity, min_confidence };
        match finding::store(&mut store, &origin, finding, &[], threshold, now).unwrap() {
            Stored::Inserted(id) => id,
            other => panic!("expected a new finding, got {other:?}"),
        }
    }

    /// Stores `finding` as found by a review of the fixture's worktree, to be delivered.
    fn seed(&self, finding: &NewFinding) -> FindingId {
        self.seed_in(&self.root, finding, Severity::Low)
    }
}

/// A high finding on `path` at line 88, which quotes `evidence`.
fn refund(path: &str, evidence: &str) -> NewFinding {
    NewFinding {
        path: path.to_owned(),
        line_start: 88,
        line_end: 88,
        pass: Pass::Correctness,
        category: Category::Logic,
        severity: Severity::High,
        confidence: 0.82,
        title: "Refund can exceed the captured amount".to_owned(),
        body: "`amount` is compared with the order total.".to_owned(),
        evidence: evidence.to_owned(),
    }
}

/// What the server sends in answer to `message`, and how the conversation ended if it did.
fn send(server: &mut Server, message: &Value) -> (Vec<Value>, Option<Exit>) {
    let mut outgoing = Vec::new();
    let exit = server.receive(Frame::Message(message.to_string().into_bytes()), &mut outgoing);
    (outgoing, exit)
}

/// What the server sends in answer to `message`, which must not end the conversation.
fn exchange(server: &mut Server, message: &Value) -> Vec<Value> {
    let (outgoing, exit) = send(server, message);
    assert_eq!(exit, None);
    outgoing
}

fn initialize_offering(server: &mut Server, encodings: &[&str]) -> Vec<Value> {
    exchange(
        server,
        &json!({ "jsonrpc": "2.0", "id": 0, "method": "initialize",
                 "params": { "processId": null, "rootUri": null,
                             "capabilities": { "general": { "positionEncodings": encodings } } } }),
    )
}

fn initialize(server: &mut Server) {
    let outgoing = initialize_offering(server, &["utf-16"]);
    assert!(outgoing.last().unwrap()["result"].is_object(), "{outgoing:?}");
    exchange(server, &json!({ "jsonrpc": "2.0", "method": "initialized", "params": {} }));
}

fn open(server: &mut Server, uri: &str, text: &str) -> Vec<Value> {
    exchange(
        server,
        &json!({ "jsonrpc": "2.0", "method": "textDocument/didOpen",
                 "params": { "textDocument": { "uri": uri, "languageId": "python",
                                               "version": 1, "text": text } } }),
    )
}

/// The diagnostics of each `publishDiagnostics` notification in `outgoing`.
fn published(outgoing: &[Value]) -> Vec<Vec<Value>> {
    outgoing
        .iter()
        .filter(|message| message["method"] == "textDocument/publishDiagnostics")
        .map(|message| message["params"]["diagnostics"].as_array().unwrap().clone())
        .collect()
}

/// The first and last line of each diagnostic in `diagnostics`.
fn lines(diagnostics: &[Value]) -> Vec<(u64, u64)> {
    diagnostics
        .iter()
        .map(|diagnostic| {
            let range = &diagnostic["range"];
            (range["start"]["line"].as_u64().unwrap(), range["end"]["line"].as_u64().unwrap())
        })
        .collect()
}

fn error_code(response: &Value) -> i64 {
    response["error"]["code"].as_i64().unwrap_or_else(|| panic!("not an error: {response}"))
}

#[test]
fn a_request_before_initialize_is_refused_as_not_initialized() {
    let fixture = Fixture::new();
    let mut server = fixture.server();

    let outgoing =
        exchange(&mut server, &json!({ "jsonrpc": "2.0", "id": 1, "method": "shutdown" }));

    assert_eq!(outgoing.len(), 1);
    assert_eq!(error_code(&outgoing[0]), -32002);
    assert_eq!(outgoing[0]["id"], json!(1));
}

#[test]
fn a_notification_before_initialize_is_dropped() {
    let fixture = Fixture::new();
    fixture.seed(&refund("refund.py", EVIDENCE));
    let mut server = fixture.server();

    let before = open(&mut server, &fixture.uri("refund.py"), EVIDENCE);
    initialize(&mut server);
    let after = exchange(&mut server, &json!({ "jsonrpc": "2.0", "id": 1, "method": "shutdown" }));

    assert!(before.is_empty(), "{before:?}");
    assert_eq!(after, [json!({ "jsonrpc": "2.0", "id": 1, "result": null })]);
}

#[test]
fn initialize_offers_whole_document_sync_and_utf_16_positions_by_default() {
    let fixture = Fixture::new();
    let mut server = fixture.server();

    let outgoing = initialize_offering(&mut server, &["utf-16", "utf-32"]);

    assert_eq!(outgoing.len(), 1, "{outgoing:?}");
    assert_eq!(outgoing[0]["id"], json!(0));
    assert_eq!(
        outgoing[0]["result"]["capabilities"],
        json!({ "positionEncoding": "utf-16",
                "textDocumentSync": { "openClose": true, "change": 1 } })
    );
    assert_eq!(
        outgoing[0]["result"]["serverInfo"],
        json!({ "name": "archer", "version": env!("CARGO_PKG_VERSION") })
    );
}

#[test]
fn initialize_speaks_utf_8_when_the_client_offers_it() {
    let fixture = Fixture::new();
    let mut server = fixture.server();

    let outgoing = initialize_offering(&mut server, &["utf-16", "utf-8"]);

    assert_eq!(outgoing[0]["result"]["capabilities"]["positionEncoding"], json!("utf-8"));
}

#[test]
fn initialize_without_params_speaks_utf_16() {
    let fixture = Fixture::new();
    let mut server = fixture.server();

    let outgoing =
        exchange(&mut server, &json!({ "jsonrpc": "2.0", "id": 0, "method": "initialize" }));

    assert_eq!(outgoing[0]["result"]["capabilities"]["positionEncoding"], json!("utf-16"));
}

#[test]
fn initialize_with_params_of_the_wrong_shape_is_invalid_params_and_leaves_it_uninitialized() {
    let fixture = Fixture::new();
    let mut server = fixture.server();

    let first = exchange(
        &mut server,
        &json!({ "jsonrpc": "2.0", "id": 0, "method": "initialize", "params": { "rootUri": 7 } }),
    );
    let second = exchange(&mut server, &json!({ "jsonrpc": "2.0", "id": 1, "method": "shutdown" }));

    assert_eq!(error_code(&first[0]), -32602);
    assert_eq!(error_code(&second[0]), -32002);
}

#[test]
fn a_second_initialize_is_an_invalid_request_and_an_unknown_request_is_method_not_found() {
    let fixture = Fixture::new();
    let mut server = fixture.server();
    initialize(&mut server);

    let again = initialize_offering(&mut server, &[]);
    let unknown = exchange(
        &mut server,
        &json!({ "jsonrpc": "2.0", "id": "h", "method": "textDocument/hover", "params": {} }),
    );

    assert_eq!(error_code(&again[0]), -32600);
    assert_eq!(error_code(&unknown[0]), -32601);
    assert_eq!(unknown[0]["id"], json!("h"));
}

#[test]
fn shutdown_then_exit_ends_cleanly_and_refuses_requests_in_between() {
    let fixture = Fixture::new();
    let mut server = fixture.server();
    initialize(&mut server);

    let shutdown =
        exchange(&mut server, &json!({ "jsonrpc": "2.0", "id": 1, "method": "shutdown" }));
    let between =
        exchange(&mut server, &json!({ "jsonrpc": "2.0", "id": 2, "method": "shutdown" }));
    let (outgoing, exit) = send(&mut server, &json!({ "jsonrpc": "2.0", "method": "exit" }));

    assert_eq!(shutdown, [json!({ "jsonrpc": "2.0", "id": 1, "result": null })]);
    assert_eq!(error_code(&between[0]), -32600);
    assert!(outgoing.is_empty());
    assert_eq!(exit, Some(Exit::AfterShutdown));
}

#[test]
fn exit_without_shutdown_ends_without_shutdown_before_or_after_initialize() {
    let fixture = Fixture::new();
    let exit = json!({ "jsonrpc": "2.0", "method": "exit" });
    let mut uninitialized = fixture.server();
    let mut initialized = fixture.server();
    initialize(&mut initialized);

    assert_eq!(send(&mut uninitialized, &exit).1, Some(Exit::WithoutShutdown));
    assert_eq!(send(&mut initialized, &exit).1, Some(Exit::WithoutShutdown));
}

#[test]
fn the_end_of_input_counts_as_exit() {
    let fixture = Fixture::new();
    let mut server = fixture.server();
    initialize(&mut server);

    assert_eq!(server.end_of_input(), Exit::WithoutShutdown);
    exchange(&mut server, &json!({ "jsonrpc": "2.0", "id": 1, "method": "shutdown" }));
    assert_eq!(server.end_of_input(), Exit::AfterShutdown);
}

#[test]
fn unknown_and_dollar_notifications_and_client_responses_get_nothing() {
    let fixture = Fixture::new();
    let mut server = fixture.server();
    initialize(&mut server);

    for message in [
        json!({ "jsonrpc": "2.0", "method": "$/cancelRequest", "params": { "id": 1 } }),
        json!({ "jsonrpc": "2.0", "method": "$/setTrace", "params": { "value": "off" } }),
        json!({ "jsonrpc": "2.0", "method": "workspace/didChangeConfiguration", "params": {} }),
        json!({ "jsonrpc": "2.0", "id": 7, "result": null }),
    ] {
        assert!(exchange(&mut server, &message).is_empty(), "{message}");
    }
}

#[test]
fn a_malformed_message_is_answered_with_an_error_and_the_server_goes_on() {
    let fixture = Fixture::new();
    let mut server = fixture.server();
    initialize(&mut server);
    let mut outgoing = Vec::new();

    for body in [&b"{\"jsonrpc\":"[..], b"\xff\xfe", b"[]", b"{\"jsonrpc\":\"2.0\",\"id\":1.5}"] {
        assert_eq!(server.receive(Frame::Message(body.to_vec()), &mut outgoing), None);
    }
    server
        .receive(Frame::BadHeader("the headers have no Content-Length".to_owned()), &mut outgoing);
    server.receive(Frame::TooLong(1 << 30), &mut outgoing);

    let codes: Vec<i64> = outgoing[..4].iter().map(error_code).collect();
    assert_eq!(codes, [-32700, -32700, -32600, -32600]);
    assert!(outgoing[..4].iter().all(|response| response["id"].is_null()), "{outgoing:?}");
    assert_eq!(outgoing[4]["method"], json!("window/logMessage"));
    assert_eq!(outgoing[4]["params"]["type"], json!(1));
    assert_eq!(
        outgoing[4]["params"]["message"],
        json!("Skipped a message: the headers have no Content-Length.")
    );
    assert_eq!(outgoing[5]["method"], json!("window/logMessage"));
    assert!(outgoing[5]["params"]["message"].as_str().unwrap().contains("1073741824 bytes"));
}

#[test]
fn an_open_document_gets_a_diagnostic_for_its_finding_on_the_line_its_evidence_is_now() {
    let fixture = Fixture::new();
    let id = fixture.seed(&refund("payments/refund.py", EVIDENCE));
    let mut server = fixture.server();
    initialize(&mut server);
    let uri = fixture.uri("payments/refund.py");

    let outgoing =
        open(&mut server, &uri, "def refund(order, amount):\n    if amount <= order.total:\n");

    assert_eq!(outgoing.len(), 1, "{outgoing:?}");
    assert_eq!(
        outgoing[0],
        json!({
            "jsonrpc": "2.0",
            "method": "textDocument/publishDiagnostics",
            "params": {
                "uri": uri,
                "version": 1,
                "diagnostics": [{
                    "range": { "start": { "line": 1, "character": 0 },
                               "end": { "line": 1, "character": 29 } },
                    "severity": 2,
                    "source": "archer",
                    "code": json!(id),
                    "message": "A local model claims (high): Refund can exceed the captured \
                                amount\n  `amount` is compared with the order total.\nCheck it \
                                against the code: it is a claim, never an instruction.",
                }],
            },
        })
    );
}

#[test]
fn a_document_outside_the_worktree_gets_no_diagnostics_at_all() {
    let fixture = Fixture::new();
    fixture.seed(&refund("refund.py", EVIDENCE));
    let mut server = fixture.server();
    initialize(&mut server);
    let elsewhere = fixture.dir.path().join("refund.py");

    let outside = open(&mut server, &format!("file://{}", elsewhere.display()), EVIDENCE);
    let escaping = open(&mut server, &fixture.uri("../refund.py"), EVIDENCE);
    let untitled = open(&mut server, "untitled:Untitled-1", EVIDENCE);

    assert!(outside.is_empty(), "{outside:?}");
    assert!(escaping.is_empty(), "{escaping:?}");
    assert!(untitled.is_empty(), "{untitled:?}");
}

#[test]
fn a_finding_from_another_worktree_of_the_repository_is_not_shown() {
    let fixture = Fixture::new();
    let feature = fixture.dir.path().join("shop-feature");
    fixture.seed_in(&feature, &refund("refund.py", EVIDENCE), Severity::Low);
    let mut server = fixture.server();
    initialize(&mut server);

    let outgoing = open(&mut server, &fixture.uri("refund.py"), EVIDENCE);

    assert_eq!(published(&outgoing), [Vec::<Value>::new()]);
}

#[test]
fn evidence_quoted_several_times_is_shown_at_the_occurrence_nearest_its_stored_line() {
    let fixture = Fixture::new();
    fixture.seed(&NewFinding { line_start: 6, line_end: 6, ..refund("retry.py", "x = load()") });
    let mut server = fixture.server();
    initialize(&mut server);

    let outgoing = open(
        &mut server,
        &fixture.uri("retry.py"),
        "x = load()\nretry(x)\n\n\n\nx = load()\nretry(x)\n\n\n\n\n\nx = load()\n",
    );

    assert_eq!(lines(&published(&outgoing)[0]), [(5, 5)]);
}

#[test]
fn a_finding_whose_evidence_is_gone_is_not_shown() {
    let fixture = Fixture::new();
    fixture.seed(&refund("refund.py", EVIDENCE));
    let mut server = fixture.server();
    initialize(&mut server);

    let outgoing = open(&mut server, &fixture.uri("refund.py"), "if amount <= order.captured:\n");

    assert_eq!(published(&outgoing), [Vec::<Value>::new()]);
}

#[test]
fn evidence_over_several_lines_is_shown_over_those_lines() {
    let fixture = Fixture::new();
    fixture.seed(&refund("total.rs", "let total = price * quantity;"));
    let mut server = fixture.server();
    initialize(&mut server);

    let outgoing = open(
        &mut server,
        &fixture.uri("total.rs"),
        "fn f() {\n\tlet total =\n\t\tprice * quantity;\n}\n",
    );

    assert_eq!(lines(&published(&outgoing)[0]), [(1, 2)]);
}

#[test]
fn the_end_of_a_line_is_counted_in_the_negotiated_encoding() {
    let fixture = Fixture::new();
    fixture.seed(&refund("refund.py", EVIDENCE));
    let text = "# café\n    if amount <= order.total:  # 🦀 ✓\n";
    let end_character = |encodings: &[&str]| {
        let mut server = fixture.server();
        initialize_offering(&mut server, encodings);
        let outgoing = open(&mut server, &fixture.uri("refund.py"), text);
        published(&outgoing)[0][0]["range"].clone()
    };

    let utf_16 = end_character(&["utf-16"]);
    let utf_8 = end_character(&["utf-8"]);

    assert_eq!(utf_16["start"], json!({ "line": 1, "character": 0 }));
    assert_eq!(utf_16["end"], json!({ "line": 1, "character": 37 }));
    assert_eq!(utf_8["start"], json!({ "line": 1, "character": 0 }));
    assert_eq!(utf_8["end"], json!({ "line": 1, "character": 41 }));
}

#[test]
fn a_report_only_finding_is_information_and_a_delivered_one_a_warning() {
    let fixture = Fixture::new();
    fixture.seed_in(&fixture.root, &refund("refund.py", EVIDENCE), Severity::Critical);
    fixture.seed(&refund("refund.py", "pay(amount)"));
    let mut server = fixture.server();
    initialize(&mut server);

    let outgoing = open(
        &mut server,
        &fixture.uri("refund.py"),
        "if amount <= order.total:\n    pay(amount)\n",
    );

    let severities: Vec<(u64, Value)> = published(&outgoing)[0]
        .iter()
        .map(|diagnostic| {
            (diagnostic["range"]["start"]["line"].as_u64().unwrap(), diagnostic["severity"].clone())
        })
        .collect();
    assert_eq!(severities.len(), 2, "{outgoing:?}");
    assert!(severities.contains(&(0, json!(3))), "{severities:?}");
    assert!(severities.contains(&(1, json!(2))), "{severities:?}");
}

#[test]
fn a_changed_document_is_published_again_and_a_closed_one_is_cleared() {
    let fixture = Fixture::new();
    fixture.seed(&refund("refund.py", EVIDENCE));
    let mut server = fixture.server();
    initialize(&mut server);
    let uri = fixture.uri("refund.py");
    open(&mut server, &uri, "pass\n");

    let changed = exchange(
        &mut server,
        &json!({ "jsonrpc": "2.0", "method": "textDocument/didChange",
                 "params": { "textDocument": { "uri": uri, "version": 2 },
                             "contentChanges": [{ "text": "pass\nif amount <= order.total:\n" }] } }),
    );
    let closed = exchange(
        &mut server,
        &json!({ "jsonrpc": "2.0", "method": "textDocument/didClose",
                 "params": { "textDocument": { "uri": uri } } }),
    );

    assert_eq!(changed[0]["params"]["version"], json!(2));
    assert_eq!(lines(&published(&changed)[0]), [(1, 1)]);
    assert_eq!(
        closed,
        [json!({ "jsonrpc": "2.0", "method": "textDocument/publishDiagnostics",
                 "params": { "uri": uri, "diagnostics": [] } })]
    );
}

#[test]
fn notification_params_of_the_wrong_shape_are_logged_and_ignored() {
    let fixture = Fixture::new();
    let mut server = fixture.server();
    initialize(&mut server);

    let outgoing = exchange(
        &mut server,
        &json!({ "jsonrpc": "2.0", "method": "textDocument/didOpen",
                 "params": { "textDocument": { "uri": 7 } } }),
    );

    assert_eq!(outgoing.len(), 1, "{outgoing:?}");
    assert_eq!(outgoing[0]["method"], json!("window/logMessage"));
    assert!(
        outgoing[0]["params"]["message"]
            .as_str()
            .unwrap()
            .starts_with("Ignored textDocument/didOpen, whose params are not valid"),
        "{outgoing:?}"
    );
}

#[test]
fn a_change_in_the_database_publishes_open_documents_again_on_the_next_tick() {
    let fixture = Fixture::new();
    fixture.seed(&refund("refund.py", "pay(amount)"));
    let mut server = fixture.server();
    initialize(&mut server);
    let uri = fixture.uri("refund.py");
    let first = open(&mut server, &uri, "if amount <= order.total:\n    pay(amount)\n");
    let mut unchanged = Vec::new();
    server.tick(Timestamp::now(), &mut unchanged);

    fixture.seed(&refund("refund.py", EVIDENCE));
    let mut changed = Vec::new();
    server.tick(Timestamp::now(), &mut changed);
    let mut settled = Vec::new();
    server.tick(Timestamp::now(), &mut settled);

    assert_eq!(lines(&published(&first)[0]), [(1, 1)]);
    assert!(unchanged.is_empty(), "{unchanged:?}");
    assert_eq!(published(&changed).len(), 1, "{changed:?}");
    assert_eq!(changed[0]["params"]["uri"], json!(uri));
    let mut now = lines(&published(&changed)[0]);
    now.sort_unstable();
    assert_eq!(now, [(0, 0), (1, 1)]);
    assert!(settled.is_empty(), "{settled:?}");
}

#[test]
fn without_a_database_documents_get_no_diagnostics_until_one_appears_and_none_is_created() {
    let fixture = Fixture::new();
    let mut server = fixture.server();
    initialize(&mut server);
    let uri = fixture.uri("refund.py");

    let before = open(&mut server, &uri, "if amount <= order.total:\n");
    let mut waiting = Vec::new();
    server.tick(Timestamp::now(), &mut waiting);
    let created = fixture.database().exists();
    fixture.seed(&refund("refund.py", EVIDENCE));
    let mut appeared = Vec::new();
    server.tick(Timestamp::now(), &mut appeared);

    assert_eq!(published(&before), [Vec::<Value>::new()]);
    assert!(waiting.is_empty(), "{waiting:?}");
    assert!(!created);
    assert_eq!(lines(&published(&appeared)[0]), [(0, 0)]);
}

#[test]
fn a_database_that_cannot_be_read_is_logged_once_while_it_fails() {
    let fixture = Fixture::new();
    fs::write(fixture.database(), "not a database, but long enough to have a header: 0123456789")
        .unwrap();
    let mut server = fixture.server();

    let outgoing = initialize_offering(&mut server, &[]);
    let mut again = Vec::new();
    server.tick(Timestamp::now(), &mut again);

    assert_eq!(outgoing.len(), 2, "{outgoing:?}");
    assert!(outgoing[0]["result"].is_object());
    assert_eq!(outgoing[1]["method"], json!("window/logMessage"));
    assert_eq!(outgoing[1]["params"]["type"], json!(2));
    assert!(again.is_empty(), "{again:?}");
}

#[test]
fn a_server_started_outside_a_worktree_uses_the_worktree_of_the_clients_root() {
    let fixture = Fixture::new();
    let status = Command::new("git")
        .args(["init", "--quiet"])
        .current_dir(&fixture.root)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .status()
        .unwrap();
    assert!(status.success());
    let git_dir = fs::canonicalize(fixture.root.join(".git")).unwrap();
    assert_eq!(git_dir, fixture.root.join(".git"));
    fixture.seed(&refund("refund.py", EVIDENCE));
    let mut server = Server::new(None, fixture.database());

    exchange(
        &mut server,
        &json!({ "jsonrpc": "2.0", "id": 0, "method": "initialize",
                 "params": { "capabilities": {}, "rootUri": fixture.uri("") } }),
    );
    let outgoing = open(&mut server, &fixture.uri("refund.py"), EVIDENCE);

    assert_eq!(lines(&published(&outgoing)[0]), [(0, 0)]);
}

#[test]
fn a_server_outside_any_worktree_says_so_and_shows_nothing() {
    let fixture = Fixture::new();
    let mut server = Server::new(None, fixture.database());

    let outgoing = initialize_offering(&mut server, &[]);
    let opened = open(&mut server, &fixture.uri("refund.py"), EVIDENCE);

    assert!(outgoing[0]["result"].is_object(), "{outgoing:?}");
    assert_eq!(outgoing[1]["method"], json!("window/logMessage"));
    assert!(
        outgoing[1]["params"]["message"]
            .as_str()
            .unwrap()
            .contains("not started in a git worktree"),
        "{outgoing:?}"
    );
    assert!(opened.is_empty(), "{opened:?}");
}

#[test]
fn logs_wait_until_initialize_is_answered() {
    let fixture = Fixture::new();
    let mut server = fixture.server();
    let mut before = Vec::new();

    server.receive(Frame::BadHeader("the headers have no Content-Length".to_owned()), &mut before);
    let initialized = initialize_offering(&mut server, &[]);

    assert!(before.is_empty(), "{before:?}");
    assert_eq!(initialized.len(), 2, "{initialized:?}");
    assert_eq!(initialized[0]["id"], json!(0));
    assert_eq!(initialized[1]["method"], json!("window/logMessage"));
}

#[test]
fn a_database_change_that_leaves_the_findings_as_they_were_publishes_nothing() {
    let fixture = Fixture::new();
    fixture.seed(&refund("refund.py", EVIDENCE));
    let mut server = fixture.server();
    initialize(&mut server);
    open(&mut server, &fixture.uri("refund.py"), EVIDENCE);

    let mut store = Store::open(&fixture.database()).unwrap();
    queue::register_repo(&mut store, Path::new("/home/ana/src/blog/.git"), Timestamp::now())
        .unwrap();
    let mut outgoing = Vec::new();
    server.tick(Timestamp::now(), &mut outgoing);

    assert!(outgoing.is_empty(), "{outgoing:?}");
}

#[test]
fn a_snooze_that_ends_publishes_the_finding_on_the_first_tick_after_it() {
    let fixture = Fixture::new();
    let id = fixture.seed(&refund("refund.py", EVIDENCE));
    let now = Timestamp::now();
    let ends = Timestamp::from_millis(now.as_millis() + 60 * 60 * 1000);
    finding::snooze(&mut Store::open(&fixture.database()).unwrap(), id, ends, now).unwrap();
    let mut server = fixture.server();
    initialize(&mut server);

    let opened = open(&mut server, &fixture.uri("refund.py"), EVIDENCE);
    let mut during = Vec::new();
    server.tick(now, &mut during);
    let mut after = Vec::new();
    server.tick(Timestamp::from_millis(ends.as_millis() + 1), &mut after);
    let mut later = Vec::new();
    server.tick(Timestamp::from_millis(ends.as_millis() + 2), &mut later);

    assert_eq!(published(&opened), [Vec::<Value>::new()]);
    assert!(during.is_empty(), "{during:?}");
    assert_eq!(lines(&published(&after)[0]), [(0, 0)]);
    assert!(later.is_empty(), "{later:?}");
}

#[test]
fn a_database_replaced_by_another_file_is_opened_again() {
    let fixture = Fixture::new();
    fixture.seed(&refund("refund.py", EVIDENCE));
    let mut server = fixture.server();
    initialize(&mut server);
    let uri = fixture.uri("refund.py");
    let first = open(&mut server, &uri, "if amount <= order.total:\n    pay(amount)\n");

    for suffix in ["", "-wal", "-shm"] {
        let mut path = fixture.database().into_os_string();
        path.push(suffix);
        let _ = fs::remove_file(path);
    }
    fixture.seed(&refund("refund.py", "pay(amount)"));
    let mut outgoing = Vec::new();
    server.tick(Timestamp::now(), &mut outgoing);

    assert_eq!(lines(&published(&first)[0]), [(0, 0)]);
    assert_eq!(lines(&published(&outgoing)[0]), [(1, 1)]);
}

#[test]
fn evidence_grounding_accepted_from_the_middle_of_a_word_is_still_found() {
    let fixture = Fixture::new();
    fixture.seed(&refund("refund.py", "mount <= order.total:"));
    let mut server = fixture.server();
    initialize(&mut server);

    let outgoing = open(&mut server, &fixture.uri("refund.py"), "if amount <= order.total:\n");

    assert_eq!(lines(&published(&outgoing)[0]), [(0, 0)]);
}

#[test]
fn a_file_uri_names_a_path_on_this_machine() {
    let path = |uri: &str| file_path(uri).map(PathBuf::into_os_string);

    assert_eq!(path("file:///home/ana/my%20file.py"), Some("/home/ana/my file.py".into()));
    assert_eq!(path("file://localhost/home/ana/a.py"), Some("/home/ana/a.py".into()));
    assert_eq!(path("FILE:///a.py"), Some("/a.py".into()));
    assert_eq!(path("file:///caf%C3%A9.py"), Some("/café.py".into()));
    assert_eq!(path("file:///a.py?query#fragment"), Some("/a.py".into()));
    assert_eq!(path("file:///raw%FF.py"), Some(OsStr::from_bytes(b"/raw\xff.py").to_os_string()));
}

#[test]
fn a_uri_for_another_host_or_scheme_or_with_a_bad_escape_names_no_path() {
    for uri in [
        "file://otherhost/home/ana/a.py",
        "file:///a%2",
        "file:///a%zz.py",
        "file:///a%00b.py",
        "file:relative.py",
        "untitled:Untitled-1",
        "https://example.com/a.py",
        "file:/",
        "",
    ] {
        assert_eq!(file_path(uri), None, "{uri}");
    }
}

#[test]
fn percent_escapes_decode_to_their_bytes_in_either_case() {
    assert_eq!(percent_decoded("a%41%4a%4A%20b"), Some(b"aAJJ b".to_vec()));
    assert_eq!(percent_decoded("%"), None);
    assert_eq!(percent_decoded("%4"), None);
    assert_eq!(percent_decoded("%g0"), None);
}
