//! The runner end to end: the real `archer` binary reviews a tiny case against a stub Ollama
//! server, and `archer-evals` scores what it found. `cargo test --workspace` builds the
//! `archer` binary that the runner looks for beside its own.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use rustix::process::{Pid, Signal, kill_process, kill_process_group};
use serde_json::{Value, json};

const MODEL: &str = "qwen2.5-coder:14b";
const DIGEST: &str = "0a8c266910232fd3291e71e5ba1e058cc5af9d411192cf88b6d30e92b6e73163";
const FILE: &str = "pricing.py";
const CORRECT: &str = "def total(prices):\n    result = 0\n    for price in prices:\n        result += price\n    return result\n";
const BUGGY: &str = "def total(prices):\n    result = 0\n    for price in prices[1:]:\n        result += price\n    return result\n";
const EVIDENCE: &str = "for price in prices[1:]:";
const BUG_LINE: u32 = 3;
const CASE: &str = r#"
kind = "bug"
message = "Skip the header row"
why = "The slice drops the first price; there is no header row in prices."

[[expect]]
path = "pricing.py"
lines = [3, 3]
keywords = ["first price"]
"#;

/// How long a busy machine may need for the runner and its engine to get somewhere.
const SETTLE_TIMEOUT: Duration = Duration::from_secs(120);

/// An Ollama server on 127.0.0.1 that has [`MODEL`], answers every chat with one finding on
/// the planted line until it has answered as many as it may, leaves the rest unanswered, and
/// keeps the user message of each chat. It stops when dropped.
struct StubModel {
    url: String,
    answers: Arc<AtomicUsize>,
    stop: Arc<AtomicBool>,
    users: Arc<Mutex<Vec<String>>>,
}

impl StubModel {
    fn start() -> Self {
        Self::answering(usize::MAX)
    }

    fn answering(answers: usize) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let stop = Arc::new(AtomicBool::new(false));
        let stopped = Arc::clone(&stop);
        let users = Arc::new(Mutex::new(Vec::new()));
        let heard = Arc::clone(&users);
        let answers = Arc::new(AtomicUsize::new(answers));
        let left = Arc::clone(&answers);
        thread::spawn(move || {
            let mut stalled = Vec::new();
            for stream in listener.incoming() {
                if stopped.load(Ordering::Relaxed) {
                    return;
                }
                if let Ok(stream) = stream
                    && let Some(chat) = answer(stream, &heard, &left)
                {
                    stalled.push(chat);
                }
            }
        });
        Self { url, answers, stop, users }
    }

    fn answer_all(&self) {
        self.answers.store(usize::MAX, Ordering::Relaxed);
    }

    /// The user message of every chat so far.
    fn users(&self) -> Vec<String> {
        self.users.lock().unwrap().clone()
    }
}

impl Drop for StubModel {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        let _ = TcpStream::connect(self.url.trim_start_matches("http://"));
    }
}

/// Reads one request from `stream` and answers it as Ollama would, then closes it, or
/// returns it unanswered when it is a chat after the first `answers`.
fn answer(
    stream: TcpStream,
    users: &Mutex<Vec<String>>,
    answers: &AtomicUsize,
) -> Option<TcpStream> {
    let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
    let clone = stream.try_clone().ok()?;
    let mut reader = BufReader::new(clone);
    let mut request_line = String::new();
    reader.read_line(&mut request_line).ok()?;
    let mut content_length = 0;
    loop {
        let mut header = String::new();
        if reader.read_line(&mut header).is_err() || header.is_empty() {
            return None;
        }
        if header == "\r\n" {
            break;
        }
        if let Some((name, value)) = header.split_once(':')
            && name.eq_ignore_ascii_case("content-length")
        {
            content_length = value.trim().parse().unwrap_or(0);
        }
    }
    let mut body = vec![0; content_length];
    reader.read_exact(&mut body).ok()?;
    let (status, reply) = match request_line.split_whitespace().take(2).collect::<Vec<_>>()[..] {
        ["GET", "/api/tags"] => (
            200,
            json!({ "models": [{ "name": MODEL, "model": MODEL, "digest": format!("sha256:{DIGEST}") }] }),
        ),
        ["POST", "/api/chat"] => {
            let chat: Value = serde_json::from_slice(&body).unwrap_or_default();
            let user = chat["messages"][1]["content"].as_str().unwrap_or_default();
            let mut users = users.lock().unwrap();
            users.push(user.to_owned());
            if users.len() > answers.load(Ordering::Relaxed) {
                return Some(stream);
            }
            (200, if chat["logprobs"] == true { yes_no_reply(user) } else { chat_reply(user) })
        }
        _ => (404, json!({ "error": "not found" })),
    };
    let reply = reply.to_string();
    let mut stream = stream;
    let _ = write!(
        stream,
        "HTTP/1.1 {status} Stub\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{reply}",
        reply.len()
    );
    None
}

/// The start of the question about conditions, the kind of defect the stub's bug is.
const CONDITION: &str = "Look for one kind of defect only: a condition,";

/// How probable the stub finds yes: sure of the bug and of its kind, and of nothing else.
fn probability_of_yes(user: &str) -> f64 {
    let (_, task) = user.rsplit_once("\n<task pass=\"").unwrap();
    if task.starts_with("verify") || task.contains(CONDITION) { 0.9 } else { 0.001 }
}

/// Ollama's answer to a yes or no question whose user message is `user`: its most probable
/// tokens.
fn yes_no_reply(user: &str) -> Value {
    let yes = probability_of_yes(user);
    let token =
        |token: &str, probability: f64| json!({ "token": token, "logprob": probability.ln() });
    json!({
        "model": MODEL,
        "message": { "role": "assistant", "content": "No" },
        "done": true,
        "done_reason": "length",
        "logprobs": [{ "top_logprobs": [token("Yes", yes), token("No", 1.0 - yes)] }],
        "prompt_eval_count": 900,
        "eval_count": 1,
    })
}

/// Ollama's answer to a chat whose user message is `user`: a failing input for a
/// refutation, and for an investigation a finding that follows
/// `prompts/investigation.schema.json`: the bug, or one that quotes no code when the kind is
/// not the bug's.
fn chat_reply(user: &str) -> Value {
    let refutation = json!({
        "failing_input": "total([5])",
        "trace": "The slice starts at 1, so the sum is 0.",
        "preventing_code": "",
        "verdict": "real",
        "reason": "The first price is skipped.",
    });
    let evidence = if user.contains(CONDITION) { EVIDENCE } else { "code that is nowhere" };
    let finding = json!({
        "analysis": "`total([5])` skips the only price.",
        "path": FILE,
        "evidence": evidence,
        "line_start": BUG_LINE,
        "line_end": BUG_LINE,
        "title": "The first price is left out of the total",
        "body": "The slice skips the first price, so `total([5])` returns 0 instead of 5.",
        "severity": "high",
    });
    let content =
        if user.contains("\n<task pass=\"refutation\">\n") { refutation } else { finding };
    json!({
        "model": MODEL,
        "message": { "role": "assistant", "content": content.to_string() },
        "done": true,
        "done_reason": "stop",
        "prompt_eval_count": 900,
        "eval_count": 120,
    })
}

/// A checkout holding one case, `dev/total`, described by `case_toml`, and a home for the
/// runner itself.
fn checkout(root: &Path, case_toml: &str) -> PathBuf {
    let case = root.join("checkout/evals/cases/dev/total");
    for (side, text) in [("before", CORRECT), ("after", BUGGY)] {
        fs::create_dir_all(case.join(side)).unwrap();
        fs::write(case.join(side).join(FILE), text).unwrap();
    }
    fs::write(case.join("case.toml"), case_toml).unwrap();
    fs::create_dir_all(root.join("home")).unwrap();
    root.join("checkout")
}

fn archer_evals(root: &Path, args: &[&str], model_url: &str) -> std::process::Output {
    archer_evals_on(root, CASE, args, model_url)
}

fn archer_evals_on(
    root: &Path,
    case_toml: &str,
    args: &[&str],
    model_url: &str,
) -> std::process::Output {
    archer_evals_command(root, case_toml, args, model_url).output().unwrap()
}

/// Runs the runner with a `claude` first on `PATH` that only leaves [`claude_ran`] behind,
/// so that no test ever starts the real one and a run that tries is caught.
fn archer_evals_command(root: &Path, case_toml: &str, args: &[&str], model_url: &str) -> Command {
    let tripwire = root.join("tripwire");
    fs::create_dir_all(&tripwire).unwrap();
    let claude = tripwire.join("claude");
    fs::write(&claude, format!("#!/bin/sh\ntouch '{}'\nexit 1\n", claude_ran(root).display()))
        .unwrap();
    fs::set_permissions(&claude, fs::Permissions::from_mode(0o755)).unwrap();
    let inherited = std::env::var_os("PATH").unwrap_or_default();
    let search_path =
        std::env::join_paths(std::iter::once(tripwire).chain(std::env::split_paths(&inherited)))
            .unwrap();
    let mut command = Command::new(env!("CARGO_BIN_EXE_archer-evals"));
    command
        .args(args)
        .env("PATH", search_path)
        .current_dir(checkout(root, case_toml))
        .env("HOME", root.join("home"))
        .env("XDG_CONFIG_HOME", root.join("home/c"))
        .env("XDG_DATA_HOME", root.join("home/d"))
        .env("XDG_STATE_HOME", root.join("home/s"))
        .env("XDG_CACHE_HOME", root.join("home/k"))
        .env("ARCHER_MODEL_URL", model_url)
        .env_remove("ARCHER_MODEL");
    command
}

/// The file the tripwire `claude` of [`archer_evals_command`] creates when it runs.
fn claude_ran(root: &Path) -> PathBuf {
    root.join("claude-ran")
}

/// Whether an engine runs with the work folder's home, as `archer status` sees it.
fn engine_running(work: &Path) -> bool {
    let archer = Path::new(env!("CARGO_BIN_EXE_archer-evals")).with_file_name("archer");
    assert!(
        archer.is_file(),
        "{} is missing; build it with `cargo build -p archer-cli`",
        archer.display()
    );
    let output = Command::new(archer)
        .args(["status", "--json"])
        .current_dir(work.join("home"))
        .env("HOME", work.join("home"))
        .env("XDG_CONFIG_HOME", work.join("config"))
        .env("XDG_DATA_HOME", work.join("data"))
        .env("XDG_STATE_HOME", work.join("state"))
        .env("XDG_CACHE_HOME", work.join("cache"))
        .env("GIT_CEILING_DIRECTORIES", work)
        .output()
        .unwrap();
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    let status: Value = serde_json::from_slice(&output.stdout).unwrap();
    status["engine"]["running"].as_bool().unwrap()
}

#[test]
fn a_bug_the_model_reports_is_found_with_no_false_finding_and_no_engine_left_running() {
    let model = StubModel::start();
    let root = tempfile::tempdir().unwrap();
    let root = fs::canonicalize(root.path()).unwrap();
    let work = root.join("w");

    let output = archer_evals(
        &root,
        &[
            "--case",
            "total",
            "--runs",
            "2",
            "--with",
            "refutation",
            "--json",
            "--work",
            work.to_str().unwrap(),
        ],
        &model.url,
    );

    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{stderr}");
    let report: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(report["with"], json!(["refutation"]), "{report}");
    let totals = &report["totals"];
    assert_eq!(
        (totals["found"].as_u64(), totals["expected"].as_u64()),
        (Some(2), Some(2)),
        "{report}"
    );
    assert_eq!(
        (totals["true_delivered"].as_u64(), totals["delivered"].as_u64()),
        (Some(2), Some(2))
    );
    assert_eq!((totals["failed"].as_u64(), totals["timed_out"].as_u64()), (Some(0), Some(0)));
    assert!(totals["p50_ms"].is_u64(), "{report}");
    assert_eq!(
        totals["calls_per_job"],
        json!(18.0),
        "13 screenings, 3 investigations, one verification and one refutation: {report}"
    );
    assert_eq!(report["model"], json!({ "name": MODEL, "url": model.url }));
    let first = &report["results"][0];
    assert_eq!(first["state"], "done", "{report}");
    let mut keys: Vec<&str> = first.as_object().unwrap().keys().map(String::as_str).collect();
    keys.sort_unstable();
    assert_eq!(
        keys,
        ["calls", "case", "findings", "found", "job_ms", "kind", "out_of_time", "run", "state"],
        "{report}"
    );
    assert!(first["job_ms"].is_u64(), "{report}");
    assert_eq!(first["calls"], json!(18), "{report}");
    assert_eq!(first["out_of_time"], json!(false), "{report}");
    assert_eq!(first["found"], json!([true]));
    assert_eq!(first["findings"][0]["path"], FILE);
    assert_eq!(first["findings"][0]["finds"], json!([0]));
    assert!(stderr.contains("dev/total run 2/2: found 1/1, 0 false"), "{stderr}");
    assert!(!engine_running(&work), "the runner left the engine running");
}

#[test]
fn a_cases_request_reaches_the_model_through_claude_codes_commit_hook() {
    const REQUEST: &str = "Total every price, the first one included; the list has no header";
    let model = StubModel::start();
    let root = tempfile::tempdir().unwrap();
    let root = fs::canonicalize(root.path()).unwrap();
    let work = root.join("w");
    let case = format!("request = \"{REQUEST}\"\n{CASE}");

    let output = archer_evals_on(
        &root,
        &case,
        &["--case", "total", "--runs", "1", "--json", "--work", work.to_str().unwrap()],
        &model.url,
    );

    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{stderr}");
    let report: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(report["results"][0]["state"], "done", "{report}");
    assert_eq!(report["results"][0]["found"], json!([true]), "{report}");
    let users = model.users();
    let intent =
        format!("  The user's latest requests to the coding agent, newest last:\n  - {REQUEST}\n");
    assert!(users.iter().all(|user| user.contains(&intent)), "{users:#?}");
    assert!(
        users.iter().any(|user| user.contains("contradicts what the user's request")),
        "a request is checked against: {users:#?}"
    );
    assert!(!engine_running(&work), "the runner left the engine running");
    assert!(!claude_ran(&root).exists(), "`archer init` in the eval sandbox ran `claude`");
}

/// Who a signal is sent to: the runner alone, as `kill <pid>` does, or its whole process
/// group, as a terminal's Ctrl-C does.
#[derive(Clone, Copy)]
enum Recipient {
    Runner,
    Group,
}

/// Starts the runner in a process group of its own against a model that never answers,
/// sends `signal` to `recipient` once the engine is reviewing, and asserts that the runner
/// ends by the signal and leaves no engine running. The runner's stderr goes to a file, not
/// a pipe: a process another test spawns at the same moment may inherit the pipe and hold
/// it open.
fn assert_signal_stops_the_engine(signal: Signal, recipient: Recipient) {
    let model = StubModel::answering(0);
    let root = tempfile::tempdir().unwrap();
    let root = fs::canonicalize(root.path()).unwrap();
    let work = root.join("w");
    let stderr = root.join("stderr.txt");
    let mut runner = archer_evals_command(
        &root,
        CASE,
        &["--case", "total", "--runs", "1", "--work", work.to_str().unwrap()],
        &model.url,
    )
    .process_group(0)
    .stdout(Stdio::null())
    .stderr(fs::File::create(&stderr).unwrap())
    .spawn()
    .unwrap();
    let deadline = Instant::now() + SETTLE_TIMEOUT;
    while model.users().is_empty() {
        if let Some(status) = runner.try_wait().unwrap() {
            let stderr = fs::read_to_string(&stderr).unwrap();
            panic!("the runner ended ({status}) before its engine asked the model: {stderr}");
        }
        assert!(Instant::now() < deadline, "the engine never asked the model");
        thread::sleep(Duration::from_millis(50));
    }

    let pid = Pid::from_child(&runner);
    match recipient {
        Recipient::Runner => kill_process(pid, signal).unwrap(),
        Recipient::Group => kill_process_group(pid, signal).unwrap(),
    }

    let status = runner.wait().unwrap();
    assert_eq!(status.signal(), Some(signal.as_raw()), "{}", fs::read_to_string(&stderr).unwrap());
    let deadline = Instant::now() + SETTLE_TIMEOUT;
    while engine_running(&work) {
        assert!(Instant::now() < deadline, "the runner left the engine running");
        thread::sleep(Duration::from_millis(50));
    }
}

#[test]
fn ctrl_c_sent_to_the_runner_alone_stops_its_engine() {
    assert_signal_stops_the_engine(Signal::INT, Recipient::Runner);
}

#[test]
fn sigterm_sent_to_the_runner_alone_stops_its_engine() {
    assert_signal_stops_the_engine(Signal::TERM, Recipient::Runner);
}

#[test]
fn ctrl_c_sent_to_the_runners_process_group_stops_its_engine() {
    assert_signal_stops_the_engine(Signal::INT, Recipient::Group);
}

#[test]
fn a_work_folder_that_holds_files_is_refused() {
    let root = tempfile::tempdir().unwrap();
    let root = fs::canonicalize(root.path()).unwrap();
    let work = root.join("w");
    fs::create_dir_all(&work).unwrap();
    fs::write(work.join("keep.txt"), "mine").unwrap();

    let output = archer_evals(&root, &["--work", work.to_str().unwrap()], "http://127.0.0.1:9");

    assert_eq!(output.status.code(), Some(1));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("already holds files"), "{stderr}");
    assert_eq!(fs::read_to_string(work.join("keep.txt")).unwrap(), "mine");
}

/// Runs `archer-evals` with `args` on files alone: it starts no engine and asks no model.
fn offline(root: &Path, args: &[&str]) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_archer-evals"))
        .args(args)
        .current_dir(root)
        .env("HOME", root.join("home"))
        .env("ARCHER_MODEL_URL", "http://127.0.0.1:9")
        .output()
        .unwrap()
}

#[test]
fn a_printed_report_can_be_compared_and_swept() {
    let model = StubModel::start();
    let root = tempfile::tempdir().unwrap();
    let root = fs::canonicalize(root.path()).unwrap();
    let work = root.join("w");
    let args = ["--runs", "1", "--json", "--work", work.to_str().unwrap()];
    let output = archer_evals(&root, &args, &model.url);
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    fs::write(root.join("after.json"), &output.stdout).unwrap();
    let mut before: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(before["cases"][0]["id"].as_str().unwrap().len(), 40, "{before}");
    let confidence = before["results"][0]["findings"][0]["confidence"].as_f64();
    before["results"][0]["found"] = json!([false]);
    before["results"][0]["findings"] = json!([]);
    fs::write(root.join("before.json"), before.to_string()).unwrap();

    let compared = offline(&root, &["compare", "before.json", "after.json", "--json"]);
    let missing = offline(&root, &["compare", "before.json", "absent.json"]);
    let swept = offline(&root, &["sweep", "after.json", "--json"]);

    assert!(compared.status.success(), "{}", String::from_utf8_lossy(&compared.stderr));
    let compared: Value = serde_json::from_slice(&compared.stdout).unwrap();
    assert_eq!(compared["changes"][0]["case"], "total", "{compared}");
    assert_eq!(compared["changes"][0]["changes"], json!(["gained"]), "{compared}");
    assert_eq!(compared["significance"][0]["within_noise"], true, "{compared}");
    assert!(swept.status.success(), "{}", String::from_utf8_lossy(&swept.stderr));
    let swept: Value = serde_json::from_slice(&swept.stdout).unwrap();
    let minimums: Vec<_> = swept["minimums"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| (row["min_confidence"].as_f64(), row["found"].as_u64()))
        .collect();
    assert_eq!(minimums, [(Some(0.5), Some(1)), (confidence, Some(1))], "{swept}");
    assert_eq!(missing.status.code(), Some(1));
    let stderr = String::from_utf8_lossy(&missing.stderr);
    assert!(stderr.contains("could not read absent.json"), "{stderr}");
}

/// `report` without what differs between two runs of the same suite: times.
fn without_times(report: &[u8]) -> Value {
    fn strip(value: &mut Value) {
        match value {
            Value::Object(fields) => {
                fields.retain(|key, _| !["job_ms", "p50_ms", "p90_ms"].contains(&key.as_str()));
                fields.values_mut().for_each(strip);
            }
            Value::Array(items) => items.iter_mut().for_each(strip),
            _ => {}
        }
    }
    let mut report = serde_json::from_slice(report).unwrap();
    strip(&mut report);
    report
}

#[test]
fn a_killed_suite_is_finished_with_the_report_an_uninterrupted_one_prints() {
    // The first review asks the model 17 times, so the runner is killed inside the second.
    let model = StubModel::answering(18);
    let root = tempfile::tempdir().unwrap();
    let root = fs::canonicalize(root.path()).unwrap();
    let work = root.join("w");
    let results = work.join("results.jsonl");
    let args = ["--runs", "2", "--json", "--work", work.to_str().unwrap()];
    let mut runner = archer_evals_command(&root, CASE, &args, &model.url)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let deadline = Instant::now() + SETTLE_TIMEOUT;
    while model.users().len() < 19 {
        assert!(Instant::now() < deadline, "the second review never stalled");
        assert!(runner.try_wait().unwrap().is_none(), "the runner ended too soon");
        thread::sleep(Duration::from_millis(50));
    }
    runner.kill().unwrap();
    runner.wait().unwrap();
    let first = fs::read_to_string(&results).unwrap();
    assert_eq!(first.lines().count(), 1, "{first}");
    fs::write(&results, format!("{first}{{\"case\":\"tot")).unwrap();
    model.answer_all();
    let resume = |more: &[&str]| {
        let args = [&["--json", "--resume", work.to_str().unwrap()], more].concat();
        archer_evals(&root, &args, &model.url)
    };

    for (option, value) in [("--set", "heldout"), ("--model", "other"), ("--with", "refutation")] {
        let refused = resume(&[option, value]);
        let stderr = String::from_utf8_lossy(&refused.stderr);
        assert_eq!(refused.status.code(), Some(1), "{stderr}");
        assert!(stderr.contains(&format!("did not begin with that {option}")), "{stderr}");
    }
    let plan = fs::read_to_string(work.join("suite.json")).unwrap();
    let archer = serde_json::from_str::<Value>(&plan).unwrap()["archer"].clone();
    let other = plan.replace(archer.as_str().unwrap(), &"0".repeat(40));
    fs::write(work.join("suite.json"), other).unwrap();
    let refused = resume(&[]);
    let stderr = String::from_utf8_lossy(&refused.stderr);
    assert_eq!(refused.status.code(), Some(1), "{stderr}");
    assert!(stderr.contains("the archer binary is not the one it began with"), "{stderr}");
    assert!(!work.join("r1").exists(), "a refused resume leaves nothing behind");
    fs::write(work.join("suite.json"), plan).unwrap();

    let resumed = resume(&[]);
    let again = resume(&[]);
    let whole = root.join("v");
    let whole = archer_evals(
        &root,
        &["--runs", "2", "--json", "--work", whole.to_str().unwrap()],
        &model.url,
    );

    let stderr = String::from_utf8_lossy(&resumed.stderr);
    assert!(resumed.status.success(), "{stderr}");
    assert!(stderr.contains("resuming after 1 of 2 reviews"), "{stderr}");
    assert!(!stderr.contains("run 1/2"), "the first review is not done again: {stderr}");
    assert_eq!(without_times(&resumed.stdout), without_times(&whole.stdout));
    let lines = fs::read_to_string(&results).unwrap();
    assert!(lines.starts_with(&first), "{lines}");
    let lines: Vec<Value> = lines.lines().map(|line| serde_json::from_str(line).unwrap()).collect();
    let report: Value = serde_json::from_slice(&resumed.stdout).unwrap();
    assert_eq!(report["results"], json!(lines));
    assert_eq!(again.stdout, resumed.stdout, "a finished suite only prints its report again");
    assert!(!work.join("r2").exists(), "a finished suite starts no engine");
    assert!(!engine_running(&work.join("r1")), "the runner left the engine running");
}
