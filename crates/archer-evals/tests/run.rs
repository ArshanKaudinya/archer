//! The runner end to end: the real `archer` binary reviews a tiny case against a stub Ollama
//! server, and `archer-evals` scores what it found. `cargo test --workspace` builds the
//! `archer` binary that the runner looks for beside its own.

use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::Duration;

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

/// An Ollama server on 127.0.0.1 that has [`MODEL`] and answers every chat with one finding
/// on the planted line. It stops when dropped.
struct StubModel {
    url: String,
    stop: Arc<AtomicBool>,
}

impl StubModel {
    fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let stop = Arc::new(AtomicBool::new(false));
        let stopped = Arc::clone(&stop);
        thread::spawn(move || {
            for stream in listener.incoming() {
                if stopped.load(Ordering::Relaxed) {
                    return;
                }
                if let Ok(stream) = stream {
                    answer(stream);
                }
            }
        });
        Self { url, stop }
    }
}

impl Drop for StubModel {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        let _ = TcpStream::connect(self.url.trim_start_matches("http://"));
    }
}

/// Reads one request from `stream` and answers it as Ollama would, then closes it.
fn answer(stream: TcpStream) {
    let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
    let Ok(clone) = stream.try_clone() else { return };
    let mut reader = BufReader::new(clone);
    let mut request_line = String::new();
    if reader.read_line(&mut request_line).is_err() {
        return;
    }
    let mut content_length = 0;
    loop {
        let mut header = String::new();
        if reader.read_line(&mut header).is_err() || header.is_empty() {
            return;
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
    if reader.read_exact(&mut body).is_err() {
        return;
    }
    let (status, reply) = match request_line.split_whitespace().take(2).collect::<Vec<_>>()[..] {
        ["GET", "/api/tags"] => (
            200,
            json!({ "models": [{ "name": MODEL, "model": MODEL, "digest": format!("sha256:{DIGEST}") }] }),
        ),
        ["POST", "/api/chat"] => (200, chat_reply()),
        _ => (404, json!({ "error": "not found" })),
    };
    let reply = reply.to_string();
    let mut stream = stream;
    let _ = write!(
        stream,
        "HTTP/1.1 {status} Stub\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{reply}",
        reply.len()
    );
}

/// Ollama's answer to a chat, whose content follows `prompts/correctness.schema.json`.
fn chat_reply() -> Value {
    let findings = json!({ "findings": [{
        "path": FILE,
        "evidence": EVIDENCE,
        "line_start": BUG_LINE,
        "line_end": BUG_LINE,
        "title": "The first price is left out of the total",
        "body": "The slice skips the first price, so `total([5])` returns 0 instead of 5.",
        "category": "logic",
        "severity": "high",
        "confidence": 0.95,
    }]});
    json!({
        "model": MODEL,
        "message": { "role": "assistant", "content": findings.to_string() },
        "done": true,
        "done_reason": "stop",
        "prompt_eval_count": 900,
        "eval_count": 120,
    })
}

/// A checkout holding one case, `dev/total`, and a home for the runner itself.
fn checkout(root: &Path) -> PathBuf {
    let case = root.join("checkout/evals/cases/dev/total");
    for (side, text) in [("before", CORRECT), ("after", BUGGY)] {
        fs::create_dir_all(case.join(side)).unwrap();
        fs::write(case.join(side).join(FILE), text).unwrap();
    }
    fs::write(case.join("case.toml"), CASE).unwrap();
    fs::create_dir_all(root.join("home")).unwrap();
    root.join("checkout")
}

fn archer_evals(root: &Path, args: &[&str], model_url: &str) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_archer-evals"))
        .args(args)
        .current_dir(checkout(root))
        .env("HOME", root.join("home"))
        .env("XDG_CONFIG_HOME", root.join("home/c"))
        .env("XDG_DATA_HOME", root.join("home/d"))
        .env("XDG_STATE_HOME", root.join("home/s"))
        .env("XDG_CACHE_HOME", root.join("home/k"))
        .env("ARCHER_MODEL_URL", model_url)
        .env_remove("ARCHER_MODEL")
        .output()
        .unwrap()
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
        &["--case", "total", "--runs", "2", "--json", "--work", work.to_str().unwrap()],
        &model.url,
    );

    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{stderr}");
    let report: Value = serde_json::from_slice(&output.stdout).unwrap();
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
    assert_eq!(report["model"], json!({ "name": MODEL, "url": model.url }));
    let first = &report["results"][0];
    assert_eq!(first["state"], "done", "{report}");
    assert_eq!(first["found"], json!([true]));
    assert_eq!(first["findings"][0]["path"], FILE);
    assert_eq!(first["findings"][0]["finds"], json!([0]));
    assert!(stderr.contains("dev/total run 2/2: found 1/1, 0 false"), "{stderr}");
    assert!(!engine_running(&work), "the runner left the engine running");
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
