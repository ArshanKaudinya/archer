//! The whole product loop, end to end, with the real `archer` binary: a commit in a
//! repository with Archer installed reaches the running engine through the git hook, a stub
//! Ollama server reviews it, the finding is stored, and Claude Code's or Codex's hooks
//! deliver it, or an agent pulls and resolves it through the MCP server.
//!
//! `archer ui` has no end-to-end test here: without a terminal it only prints what
//! `archer findings` prints, so there is no path that resolves a finding without a pty.
//!
//! The 50 ms budget of `archer notify` is measured by ignored tests, with the engine stopped
//! and running, because a debug build is slower. Run them on a release build:
//!
//! ```sh
//! cargo test --release -p archer-cli --test loop -- --ignored --nocapture
//! ```

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::collections::BTreeSet;
use std::fmt::Write as _;
use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use archer_core::agent::Agent;
use archer_core::queue::{self, Enqueued, NewJob, Priority, Request, Target};
use archer_core::store::Store;
use archer_core::time::Timestamp;
use serde_json::{Value, json};

/// How long a test waits for what it awaits: a command to exit or the engine to print a
/// line. Only a broken test reaches it; on a loaded machine a working one can take seconds.
const WAIT: Duration = Duration::from_secs(60);
const SESSION: &str = "5f1c2b3a-0d4e-4f6a-8b9c-0123456789ab";
const MODEL: &str = "qwen2.5-coder:14b";
const DIGEST: &str = "0a8c266910232fd3291e71e5ba1e058cc5af9d411192cf88b6d30e92b6e73163";

const FILE: &str = "pricing.py";
const CORRECT: &str = "def total(prices):\n    result = 0\n    for price in prices:\n        result += price\n    return result\n";
const BUGGY: &str = "def total(prices):\n    result = 0\n    for price in prices[1:]:\n        result += price\n    return result\n";
const EVIDENCE: &str = "for price in prices[1:]:";
const BUG_LINE: u32 = 3;
const REQUEST: &str = "Add up every price, the first one included";
const TITLE: &str = "The first price is left out of the total";

/// A git repository, a home, XDG directories and a Codex folder of its own, and a `claude`
/// that fails at everything first on `PATH`, which holds no real `claude` or `codex`;
/// removed when dropped. Short names keep the socket path under macOS's 104-byte limit.
struct Sandbox {
    root: PathBuf,
    model_url: String,
}

impl Sandbox {
    fn new(model_url: &str) -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let name =
            format!("archer-l{}-{}", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed));
        let root = std::env::temp_dir().join(name);
        let _ = fs::remove_dir_all(&root);
        for dir in ["repo", "home", "c", "d", "s", "b"] {
            fs::create_dir_all(root.join(dir)).unwrap();
        }
        let root = fs::canonicalize(root).unwrap();
        write_fake_agent(&root.join("b/claude"), "#!/bin/sh\nexit 1\n");
        let socket = root.join("s/archer/archer.sock");
        assert!(socket.as_os_str().len() < 104, "socket path too long: {}", socket.display());
        let sandbox = Self { root, model_url: model_url.to_owned() };
        sandbox.configure("");
        sandbox
    }

    /// Writes `text` as the global config, with desktop notifications pinned off, though it
    /// is the default, so that no review shows a real one if the default changes.
    fn configure(&self, text: &str) {
        let off = "[delivery]\ndesktop_notifications = false\n";
        let text = if text.contains("[delivery]\n") {
            text.replacen("[delivery]\n", off, 1)
        } else {
            format!("{text}{off}")
        };
        fs::create_dir_all(self.root.join("c/archer")).unwrap();
        fs::write(self.root.join("c/archer/config.toml"), text).unwrap();
    }

    fn repo(&self) -> PathBuf {
        self.root.join("repo")
    }

    fn marker(&self) -> PathBuf {
        self.root.join("marker")
    }

    fn codex_home(&self) -> PathBuf {
        self.root.join("codex-home")
    }

    /// Gives `command` this sandbox's home, XDG directories, model server and git identity,
    /// and runs it in the repository. Git passes all of it on to the hooks it runs.
    fn isolated<'a>(&self, command: &'a mut Command) -> &'a mut Command {
        let inherited = std::env::var_os("PATH").unwrap_or_default();
        let inherited = std::env::split_paths(&inherited)
            .filter(|dir| !dir.join("claude").exists() && !dir.join("codex").exists());
        let search_path =
            std::env::join_paths(std::iter::once(self.root.join("b")).chain(inherited)).unwrap();
        command
            .current_dir(self.repo())
            .env("PATH", search_path)
            .env("HOME", self.root.join("home"))
            .env("XDG_CONFIG_HOME", self.root.join("c"))
            .env("XDG_DATA_HOME", self.root.join("d"))
            .env("XDG_STATE_HOME", self.root.join("s"))
            .env("XDG_CACHE_HOME", self.root.join("k"))
            .env("CODEX_HOME", self.codex_home())
            .env("ARCHER_MODEL_URL", &self.model_url)
            .env_remove("ARCHER_MODEL")
            .env_remove("CLAUDECODE")
            .env_remove("CLAUDE_CODE_SESSION_ID")
            .env_remove("CODEX_THREAD_ID")
            .env_remove("CODEX_CI")
            .env("GIT_CEILING_DIRECTORIES", &self.root)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_COUNT", "2")
            .env("GIT_CONFIG_KEY_0", "maintenance.auto")
            .env("GIT_CONFIG_VALUE_0", "false")
            .env("GIT_CONFIG_KEY_1", "gc.auto")
            .env("GIT_CONFIG_VALUE_1", "0")
            .env("GIT_AUTHOR_NAME", "Ada Author")
            .env("GIT_AUTHOR_EMAIL", "ada@example.com")
            .env("GIT_COMMITTER_NAME", "Ada Author")
            .env("GIT_COMMITTER_EMAIL", "ada@example.com")
            .env_remove("GIT_DIR")
            .env_remove("GIT_WORK_TREE")
    }

    fn git(&self, args: &[&str]) -> String {
        Self::run_git(self.isolated(&mut Command::new("git")), args)
    }

    /// [`Sandbox::git`] in the environment Claude Code gives its Bash commands.
    fn git_in_claude(&self, args: &[&str]) -> String {
        let mut git = Command::new("git");
        let git =
            self.isolated(&mut git).env("CLAUDECODE", "1").env("CLAUDE_CODE_SESSION_ID", SESSION);
        Self::run_git(git, args)
    }

    fn run_git(git: &mut Command, args: &[&str]) -> String {
        let output = git.args(args).output().unwrap();
        assert!(
            output.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout).unwrap().trim_end().to_owned()
    }

    /// A repository with a post-commit hook of the user's own that writes a marker, and one
    /// file in one commit, then `archer init`.
    fn install(&self) {
        self.install_with(&["init"]);
    }

    /// [`Sandbox::install`] with `archer init --codex`, and a `codex` first on `PATH` that
    /// registers an MCP server in `$CODEX_HOME/config.toml` for `mcp add`, as the real one
    /// does.
    fn install_for_codex(&self) {
        let script = r#"#!/bin/sh
[ "$1 $2" = "mcp add" ] || exit 1
name=$3
shift 4
command=$1
shift
args=''
for arg in "$@"; do args="$args${args:+, }\"$arg\""; done
mkdir -p "$CODEX_HOME"
printf '[mcp_servers.%s]\ncommand = "%s"\nargs = [%s]\n' "$name" "$command" "$args" \
    >> "$CODEX_HOME/config.toml"
"#;
        write_fake_agent(&self.root.join("b/codex"), script);
        self.install_with(&["init", "--codex", "--no-instructions"]);
    }

    fn install_with(&self, init: &[&str]) {
        self.git(&["init", "-q", "-b", "main"]);
        let hook = self.repo().join(".git/hooks/post-commit");
        fs::write(&hook, format!("#!/bin/sh\necho ran >> '{}'\n", self.marker().display()))
            .unwrap();
        fs::set_permissions(&hook, fs::Permissions::from_mode(0o755)).unwrap();
        fs::write(self.repo().join(FILE), CORRECT).unwrap();
        self.git(&["add", FILE]);
        self.git(&["commit", "-q", "-m", "Add the price total"]);

        let init = self.archer(init, "");
        assert_eq!(init.status.code(), Some(0), "archer init: {}", stderr(&init));
        fs::remove_file(self.marker()).unwrap();
    }

    /// Commits the bug and returns the new commit.
    fn commit_bug(&self) -> String {
        fs::write(self.repo().join(FILE), BUGGY).unwrap();
        self.git(&["add", FILE]);
        self.git(&["commit", "-q", "-m", "Skip the header row"]);
        self.git(&["rev-parse", "HEAD"])
    }

    /// Runs `archer` with `stdin`, killing it if it does not finish within [`WAIT`].
    fn archer(&self, args: &[&str], stdin: &str) -> Output {
        let mut child = self
            .isolated(&mut Command::new(env!("CARGO_BIN_EXE_archer")))
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        // A command that does not read its input may already have exited.
        let _ = child.stdin.take().unwrap().write_all(stdin.as_bytes());
        // Read as it runs, so that output larger than a pipe holds cannot block it.
        let drain = |mut pipe: Box<dyn Read + Send>| {
            thread::spawn(move || {
                let mut bytes = Vec::new();
                let _ = pipe.read_to_end(&mut bytes);
                bytes
            })
        };
        let stdout = drain(Box::new(child.stdout.take().unwrap()));
        let stderr = drain(Box::new(child.stderr.take().unwrap()));
        let deadline = Instant::now() + WAIT;
        let status = loop {
            if let Some(status) = child.try_wait().unwrap() {
                break status;
            }
            if Instant::now() >= deadline {
                let _ = child.kill();
                let _ = child.wait();
                panic!(
                    "`archer {}` did not finish within {WAIT:?}; stderr: {}\nlog: {}",
                    args.join(" "),
                    String::from_utf8_lossy(&stderr.join().unwrap()),
                    self.log()
                );
            }
            thread::sleep(Duration::from_millis(10));
        };
        Output { status, stdout: stdout.join().unwrap(), stderr: stderr.join().unwrap() }
    }

    /// Runs Claude Code's hook for `event` with `input`, as Claude Code does.
    fn claude_hook(&self, event: &str, input: &Value) -> Output {
        self.archer(&["hook", "claude", event], &input.to_string())
    }

    /// Runs Codex's hook for `event` with `input`, as Codex does.
    fn codex_hook(&self, event: &str, input: &Value) -> Output {
        self.archer(&["hook", "codex", event], &input.to_string())
    }

    /// Codex's input to its hook for `event` in `session`: the fields every event has, then
    /// `fields`. Codex never says how long a command ran.
    fn codex_input(&self, session: &str, event: &str, fields: &Value) -> Value {
        let mut input = json!({
            "session_id": session,
            "transcript_path": null,
            "cwd": self.repo(),
            "hook_event_name": event,
            "model": "gpt-5-codex",
        });
        input.as_object_mut().unwrap().extend(fields.as_object().unwrap().clone());
        input
    }

    /// The findings `archer findings --json` lists for the repository.
    fn findings(&self) -> Vec<Value> {
        let output = self.archer(&["findings", "--json"], "");
        assert_eq!(output.status.code(), Some(0), "archer findings: {}", stderr(&output));
        let listed: Value = serde_json::from_slice(&output.stdout).unwrap();
        listed["findings"].as_array().unwrap().clone()
    }

    /// Starts the engine with `--json`, with threads passing each line it prints to the
    /// returned [`Engine`].
    fn start_engine(&self) -> Engine {
        let mut child = self
            .isolated(&mut Command::new(env!("CARGO_BIN_EXE_archer")))
            .arg("--json")
            .current_dir(self.root.join("home"))
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let (sender, lines) = mpsc::channel();
        let stderr_sender = sender.clone();
        let stdout = child.stdout.take().unwrap();
        let stderr = child.stderr.take().unwrap();
        thread::spawn(move || {
            for line in BufReader::new(stdout).lines().map_while(Result::ok) {
                if sender.send(line).is_err() {
                    return;
                }
            }
        });
        thread::spawn(move || {
            for line in BufReader::new(stderr).lines().map_while(Result::ok) {
                if stderr_sender.send(format!("stderr: {line}")).is_err() {
                    return;
                }
            }
        });
        Engine { child, lines, seen: Vec::new(), read: 0 }
    }

    fn spool(&self) -> String {
        fs::read_to_string(self.root.join("s/archer/spool.jsonl")).unwrap_or_default()
    }

    fn log(&self) -> String {
        fs::read_to_string(self.root.join("s/archer/archer.log")).unwrap_or_default()
    }

    /// Claude Code's input to its hook after the Bash `command` that began at `started`.
    /// The hook takes a commit as the command's only if it was made while the command ran,
    /// so the running time is measured, never assumed: on a loaded machine it is long.
    fn tool_use_input(&self, command: &str, started: Instant) -> Value {
        let ran_for = u64::try_from(started.elapsed().as_millis()).unwrap();
        json!({
            "session_id": SESSION,
            "transcript_path": "/home/ana/.claude/projects/shop/5f1c.jsonl",
            "cwd": self.repo(),
            "permission_mode": "default",
            "hook_event_name": "PostToolUse",
            "tool_name": "Bash",
            "tool_input": { "command": command, "description": "Commit the change" },
            "tool_response": { "stdout": "", "stderr": "", "interrupted": false, "isImage": false },
            "tool_use_id": "toolu_01ABC123",
            "duration_ms": ran_for,
        })
    }

    /// The transcript of a Claude Code session whose user asked for [`REQUEST`].
    fn transcript(&self) -> PathBuf {
        let path = self.root.join("transcript.jsonl");
        let line = json!({
            "type": "user",
            "timestamp": "2025-01-01T00:00:00.000Z",
            "message": { "role": "user", "content": REQUEST },
        });
        fs::write(&path, format!("{line}\n")).unwrap();
        path
    }

    fn stop_input(&self) -> Value {
        json!({
            "session_id": SESSION,
            "transcript_path": "/home/ana/.claude/projects/shop/5f1c.jsonl",
            "cwd": self.repo(),
            "permission_mode": "default",
            "hook_event_name": "Stop",
            "stop_hook_active": false,
            "last_assistant_message": "Done.",
        })
    }
}

impl Drop for Sandbox {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

/// Writes `script` as the executable program at `path` and runs it once.
fn write_fake_agent(path: &Path, script: &str) {
    fs::write(path, script).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
    // macOS can hold a new program's first run for seconds, past Archer's time limit.
    run_once_written(path);
}

/// Runs a program this test process has just written. On Linux another test's thread may
/// fork while the file is still open for writing, and the child holds that descriptor until
/// it execs, so running the file can fail with "Text file busy" for a moment.
fn run_once_written(program: &Path) {
    for _ in 0..100 {
        match Command::new(program).output() {
            Err(error) if error.kind() == std::io::ErrorKind::ExecutableFileBusy => {
                thread::sleep(Duration::from_millis(10));
            }
            result => {
                result.unwrap();
                return;
            }
        }
    }
    panic!("{} stayed busy for a second", program.display());
}

/// A running engine, killed and reaped when dropped so that no test leaves one behind.
struct Engine {
    child: Child,
    lines: Receiver<String>,
    seen: Vec<String>,
    /// How many of `seen` [`Engine::wait_for`] has looked at.
    read: usize,
}

impl Engine {
    /// The first JSON line after those already matched for which `wanted` holds. Fails with
    /// everything the engine printed if none comes within [`WAIT`].
    fn wait_for(&mut self, what: &str, wanted: impl Fn(&Value) -> bool) -> Value {
        let deadline = Instant::now() + WAIT;
        loop {
            while self.read < self.seen.len() {
                let line = &self.seen[self.read];
                self.read += 1;
                if let Ok(value) = serde_json::from_str::<Value>(line)
                    && wanted(&value)
                {
                    return value;
                }
            }
            let left = deadline.saturating_duration_since(Instant::now());
            match self.lines.recv_timeout(left) {
                Ok(line) => self.seen.push(line),
                Err(RecvTimeoutError::Timeout) => {
                    panic!("no {what} within {WAIT:?}; the engine printed:\n{}", self.output());
                }
                Err(RecvTimeoutError::Disconnected) => {
                    panic!("the engine exited before {what}; it printed:\n{}", self.output());
                }
            }
        }
    }

    /// Everything the engine has printed so far.
    fn output(&mut self) -> String {
        self.seen.extend(self.lines.try_iter());
        self.seen.join("\n")
    }
}

impl Drop for Engine {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// An Ollama server on 127.0.0.1 that has [`MODEL`] and answers every chat with one finding
/// about [`EVIDENCE`], keeping the body of each chat request. It stops when dropped.
struct StubModel {
    url: String,
    stop: Arc<AtomicBool>,
    chats: Arc<Mutex<Vec<Value>>>,
}

impl StubModel {
    fn start() -> Self {
        Self::serving(answer)
    }

    /// Like an Ollama from before it reported logprobs.
    fn older() -> Self {
        Self::serving(|stream, chats| {
            answer_with(stream, chats, |chat| {
                let mut reply = chat_reply(chat);
                reply.as_object_mut().unwrap().remove("logprobs");
                reply
            });
        })
    }

    fn serving(answer: fn(TcpStream, &Mutex<Vec<Value>>)) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let stop = Arc::new(AtomicBool::new(false));
        let stopped = Arc::clone(&stop);
        let chats = Arc::new(Mutex::new(Vec::new()));
        let kept = Arc::clone(&chats);
        thread::spawn(move || {
            for stream in listener.incoming() {
                if stopped.load(Ordering::Relaxed) {
                    return;
                }
                if let Ok(stream) = stream {
                    answer(stream, &kept);
                }
            }
        });
        Self { url, stop, chats }
    }

    /// The body of each request for a review the model received, in order.
    fn reviews(&self) -> Vec<Value> {
        self.chats
            .lock()
            .unwrap()
            .iter()
            .filter(|chat| {
                chat["messages"][0]["content"]
                    .as_str()
                    .is_some_and(|system| system.starts_with("You are a reviewer in Archer"))
            })
            .cloned()
            .collect()
    }
}

impl Drop for StubModel {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        // Wakes the accept loop so that it sees the flag.
        let _ = TcpStream::connect(self.url.trim_start_matches("http://"));
    }
}

/// Reads one request from `stream` and answers it as Ollama would, then closes it. The body of
/// a chat is added to `chats`.
fn answer(stream: TcpStream, chats: &Mutex<Vec<Value>>) {
    answer_with(stream, chats, chat_reply);
}

fn answer_with(stream: TcpStream, chats: &Mutex<Vec<Value>>, chat_reply: fn(&Value) -> Value) {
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
        ["POST", "/api/chat"] => {
            let chat: Value = serde_json::from_slice(&body).unwrap_or_default();
            let reply = chat_reply(&chat);
            chats.lock().unwrap().push(chat);
            (200, reply)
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
}

/// The start of the question about conditions, the kind of defect the stub's bug is.
const CONDITION: &str = "Look for one kind of defect only: a condition,";

/// Whether the question whose user message is `user` is about conditions in a change that
/// does not remove the bug.
fn asks_about_the_bug(user: &str) -> bool {
    user.contains(CONDITION) && !user.contains(&format!("-\t    {EVIDENCE}"))
}

/// How probable the stub finds yes: sure of the bug and of its kind, and of nothing else.
fn probability_of_yes(user: &str) -> f64 {
    let (_, task) = user.rsplit_once("\n<task pass=\"").unwrap();
    if task.starts_with("verify") || asks_about_the_bug(user) { 0.9 } else { 0.001 }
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

/// Ollama's answer to `chat`: a probability for a yes or no question, a failing input for a
/// refutation, and for an investigation a finding that follows
/// `prompts/investigation.schema.json`: the bug, or one that quotes no code when the kind is
/// not the bug's.
fn chat_reply(chat: &Value) -> Value {
    let user = chat["messages"][1]["content"].as_str().unwrap_or_default();
    if chat["logprobs"] == true {
        return yes_no_reply(user);
    }
    let answer = if user.contains("\n<task pass=\"refutation\">\n") {
        json!({
            "failing_input": "total([5])",
            "trace": "The slice starts at 1, so the only price is skipped and 0 is returned.",
            "preventing_code": "",
            "verdict": "real",
            "reason": "The first price is never added.",
        })
    } else {
        let evidence = if asks_about_the_bug(user) { EVIDENCE } else { "code that is nowhere" };
        json!({
            "analysis": "`total([5])` skips the only price.",
            "path": FILE,
            "evidence": evidence,
            "line_start": BUG_LINE,
            "line_end": BUG_LINE,
            "title": TITLE,
            "body": "The slice skips the first price, so `total([5])` returns 0 instead of 5. Iterate over all of `prices`.",
            "severity": "high",
        })
    };
    json!({
        "model": MODEL,
        "message": { "role": "assistant", "content": answer.to_string() },
        "done": true,
        "done_reason": "stop",
        "prompt_eval_count": 900,
        "eval_count": 120,
    })
}

fn stdout(output: &Output) -> String {
    String::from_utf8(output.stdout.clone()).unwrap()
}

fn stderr(output: &Output) -> String {
    String::from_utf8(output.stderr.clone()).unwrap()
}

fn is_finished_with_one_new_finding(line: &Value, head: &str) -> bool {
    line["kind"] == "job_finished"
        && line["target"] == head
        && line["outcome"]["state"] == "done"
        && line["summary"]["inserted"] == 1
}

#[test]
fn an_agent_commit_is_reviewed_and_its_finding_reaches_claude() {
    let model = StubModel::start();
    let sandbox = Sandbox::new(&model.url);
    sandbox.install();
    let mut engine = sandbox.start_engine();
    engine.wait_for("listening line", |line| line["kind"] == "listening");
    engine.wait_for("model ready line", |line| line["kind"] == "model_ready");

    let started = Instant::now();
    let head = sandbox.commit_bug();

    assert!(sandbox.marker().exists(), "the user's own post-commit hook did not run");

    let hook = sandbox.claude_hook(
        "post-tool-use",
        &sandbox.tool_use_input("git commit -m 'Skip the header row'", started),
    );
    assert_eq!(
        hook.status.code(),
        Some(2),
        "the post-tool-use hook did not wake Claude; stderr: {}\nlog: {}\nengine:\n{}",
        stderr(&hook),
        sandbox.log(),
        engine.output()
    );
    assert_eq!(stdout(&hook), "");
    let findings = sandbox.findings();
    assert_eq!(findings.len(), 1, "{findings:?}");
    let finding = &findings[0];
    assert_eq!(finding["state"], "delivered");
    assert_eq!(finding["commit"], head);
    assert_eq!(finding["path"], FILE);
    assert_eq!(finding["line_start"], BUG_LINE);
    assert_eq!(finding["title"], TITLE);
    let id = finding["id"].as_i64().unwrap();
    let message = stderr(&hook);
    assert!(message.contains(TITLE), "{message}");
    assert!(message.contains(&format!("#{id} ")), "{message}");
    assert!(message.contains(&format!("archer resolve {id} ")), "{message}");

    engine.wait_for("start of the commit's review", |line| {
        line["kind"] == "job_started" && line["target"] == head
    });
    engine.wait_for("end of the commit's review with 1 new finding", |line| {
        is_finished_with_one_new_finding(line, &head)
    });

    let stop = sandbox.claude_hook("stop", &sandbox.stop_input());
    assert_eq!(stop.status.code(), Some(0), "{}", stderr(&stop));
    assert_eq!(stdout(&stop), "", "the finding was already delivered");
    assert_eq!(stderr(&stop), "");

    let id = id.to_string();
    let resolve = sandbox.archer(
        &["resolve", &id, "rejected", "--agent", "claude", "--reason", "Row 0 is a header"],
        "",
    );
    assert_eq!(resolve.status.code(), Some(0), "{}", stderr(&resolve));
    assert_eq!(stdout(&resolve), format!("Rejected #{id}.\n"));
    assert_eq!(sandbox.findings(), Vec::<Value>::new());
    assert_eq!(sandbox.log(), "");
}

/// The start of the question whether the change contradicts what was asked for.
const CONTRADICTION: &str = "Look for one kind of defect only: code that contradicts";

/// Whether `chat` asks `question` with [`REQUEST`] in its prompt.
fn asks_with_the_request(chat: &Value, question: &str) -> bool {
    let user = chat["messages"][1]["content"].as_str().unwrap();
    user.contains(REQUEST) && user.contains(question)
}

#[test]
fn a_claude_commit_waits_for_claudes_report_and_is_reviewed_against_the_request() {
    let model = StubModel::start();
    let sandbox = Sandbox::new(&model.url);
    sandbox.install();
    let mut engine = sandbox.start_engine();
    engine.wait_for("model ready line", |line| line["kind"] == "model_ready");

    let started = Instant::now();
    fs::write(sandbox.repo().join(FILE), BUGGY).unwrap();
    sandbox.git_in_claude(&["commit", "-q", "-am", "Skip the header row"]);
    engine.wait_for("the git hook's report", |line| line["kind"] == "event_accepted");
    // Longer than an idle engine takes to notice a job that is due.
    thread::sleep(Duration::from_millis(1500));
    assert!(!engine.output().contains("job_started"), "{}", engine.output());
    let status = sandbox.archer(&["status", "--json"], "");
    let status: Value = serde_json::from_slice(&status.stdout).unwrap();
    let queue = &status["queue"];
    assert_eq!((&queue["queued"], &queue["running"]), (&json!(1), &json!(0)), "{queue}");
    let mut input = sandbox.tool_use_input("git commit -am 'Skip the header row'", started);
    input["transcript_path"] = json!(sandbox.transcript());
    let hook = sandbox.claude_hook("post-tool-use", &input);

    assert_eq!(hook.status.code(), Some(2), "{}\n{}", stderr(&hook), engine.output());
    let reviews = model.reviews();
    for question in [CONDITION, CONTRADICTION] {
        assert!(
            reviews.iter().any(|chat| asks_with_the_request(chat, question)),
            "{question}: {reviews:?}"
        );
    }
    assert_eq!(sandbox.log(), "");
}

#[test]
fn commits_of_one_claude_command_are_reviewed_as_one_range_against_the_request() {
    let model = StubModel::start();
    let sandbox = Sandbox::new(&model.url);
    sandbox.install();
    let base = sandbox.git(&["rev-parse", "HEAD"]);
    let mut engine = sandbox.start_engine();
    engine.wait_for("model ready line", |line| line["kind"] == "model_ready");

    let started = Instant::now();
    fs::write(sandbox.repo().join("tax.py"), "def tax(price):\n    return price / 5\n").unwrap();
    sandbox.git(&["add", "tax.py"]);
    sandbox.git_in_claude(&["commit", "-q", "-m", "Add the tax"]);
    fs::write(sandbox.repo().join(FILE), BUGGY).unwrap();
    sandbox.git_in_claude(&["commit", "-q", "-am", "Skip the header row"]);
    let head = sandbox.git(&["rev-parse", "HEAD"]);
    let mut input = sandbox.tool_use_input("git commit -m a && git commit -am b", started);
    input["transcript_path"] = json!(sandbox.transcript());
    let hook = sandbox.claude_hook("post-tool-use", &input);

    assert_eq!(hook.status.code(), Some(2), "{}\n{}", stderr(&hook), engine.output());
    let range = format!("{base}..{head}");
    engine.wait_for("both commits joined into one range", |line| {
        line["kind"] == "commits_joined" && line["target"] == range && line["commits"] == 2
    });
    let reviews = model.reviews();
    assert!(reviews.iter().any(|chat| asks_with_the_request(chat, CONTRADICTION)), "{reviews:?}");
    assert_eq!(sandbox.log(), "");
}

#[test]
fn a_commit_that_removes_the_bug_closes_its_finding_and_one_that_brings_it_back_adds_another() {
    let model = StubModel::start();
    let sandbox = Sandbox::new(&model.url);
    sandbox.install();
    let mut engine = sandbox.start_engine();
    let bug = sandbox.commit_bug();
    let reviewed = engine.wait_for("end of the bug's review with 1 new finding", |line| {
        is_finished_with_one_new_finding(line, &bug)
    });
    assert_eq!(reviewed["summary"]["fixed"], 0);
    let id = sandbox.findings()[0]["id"].as_i64().unwrap();

    fs::write(sandbox.repo().join(FILE), CORRECT).unwrap();
    sandbox.git(&["commit", "-q", "-a", "-m", "Count the first price"]);
    let fix = sandbox.git(&["rev-parse", "HEAD"]);
    let closed = engine.wait_for("the closed finding", |line| line["kind"] == "findings_closed");
    assert_eq!((&closed["fixed"], &closed["stale"]), (&json!([id]), &json!([])));
    let reviewed = engine.wait_for("end of the fix's review", |line| {
        line["kind"] == "job_finished" && line["target"] == fix
    });

    assert_eq!(reviewed["outcome"]["state"], "done");
    let summary = &reviewed["summary"];
    assert_eq!(
        (&summary["inserted"], &summary["fixed"], &summary["stale"]),
        (&json!(0), &json!(1), &json!(0)),
        "{summary}"
    );
    assert_eq!(sandbox.findings(), Vec::<Value>::new());
    let shown = sandbox.archer(&["show", &id.to_string()], "");
    assert!(stdout(&shown).contains("\nState fixed, "), "{}", stdout(&shown));
    let again = sandbox.archer(&["resolve", &id.to_string(), "fixed"], "");
    assert_eq!(stdout(&again), format!("#{id} is already fixed.\n"));
    let verdict: (String, String, String) =
        rusqlite::Connection::open(sandbox.root.join("d/archer/archer.db"))
            .unwrap()
            .query_row(
                "SELECT verdict, actor, reason FROM verdicts WHERE finding_id = ?1",
                [id],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .unwrap();
    let reason = format!("the code it quotes is gone as of {}", &fix[..7]);
    assert!(
        stdout(&shown).ends_with(&format!("\nMarked fixed by archer: {reason}\n")),
        "{}",
        stdout(&shown)
    );
    let shown = sandbox.archer(&["show", &id.to_string(), "--json"], "");
    let shown: Value = serde_json::from_str(&stdout(&shown)).unwrap();
    assert_eq!(shown["state"], "fixed");
    assert_eq!(shown["last_verdict"]["actor"], "archer");
    assert_eq!(shown["last_verdict"]["reason"], reason);
    assert_eq!(verdict, ("fixed".to_owned(), "archer".to_owned(), reason));

    let regression = sandbox.commit_bug();
    engine.wait_for("end of the regression's review with 1 new finding", |line| {
        is_finished_with_one_new_finding(line, &regression)
    });
    let findings = sandbox.findings();
    assert_eq!(findings.len(), 1, "{findings:?}");
    assert_ne!(findings[0]["id"].as_i64().unwrap(), id);
    assert_eq!(findings[0]["commit"], regression);
    let refused = sandbox.archer(&["resolve", &id.to_string(), "accepted"], "");
    let live = &findings[0]["id"];
    let why = format!("#{id} cannot be accepted again, because #{live} is about the same code.");
    let stderr = String::from_utf8_lossy(&refused.stderr);
    assert!(!refused.status.success() && stderr.contains(&why), "{stderr}");
    sandbox.archer(&["resolve", &live.to_string(), "fixed"], "");
    let accepted = sandbox.archer(&["resolve", &id.to_string(), "accepted"], "");
    assert!(stdout(&accepted).starts_with(&format!("Accepted #{id} ")), "{}", stdout(&accepted));
    assert_eq!(sandbox.log(), "");
}

#[test]
fn an_agent_commit_is_reviewed_and_its_finding_reaches_codex() {
    let model = StubModel::start();
    let sandbox = Sandbox::new(&model.url);
    sandbox.install_for_codex();
    let hooks = fs::read_to_string(sandbox.codex_home().join("hooks.json")).unwrap();
    assert!(hooks.contains("\"archer hook codex stop\""), "{hooks}");
    let config = fs::read_to_string(sandbox.codex_home().join("config.toml")).unwrap();
    assert!(config.contains("[mcp_servers.archer]"), "{config}");
    let mut engine = sandbox.start_engine();
    engine.wait_for("model ready line", |line| line["kind"] == "model_ready");

    let head = sandbox.commit_bug();
    let tool_use = sandbox.codex_hook(
        "post-tool-use",
        &sandbox.codex_input(
            SESSION,
            "PostToolUse",
            &json!({
                "turn_id": "turn-7",
                "tool_name": "Bash",
                "tool_use_id": "call_1",
                "tool_input": { "command": "git commit -m 'Skip the header row'" },
                "tool_response": format!("[main {}] Skip the header row", &head[..7]),
            }),
        ),
    );
    let stop_input = |active: bool| {
        sandbox.codex_input(
            SESSION,
            "Stop",
            &json!({ "turn_id": "turn-7", "stop_hook_active": active, "last_assistant_message": "Done." }),
        )
    };
    // Settled first, so that Stop never depends on its 20 s cap for a review still running.
    engine.wait_for("end of the commit's review with 1 new finding", |line| {
        is_finished_with_one_new_finding(line, &head)
    });
    let stop = sandbox.codex_hook("stop", &stop_input(false));
    let continued_stop = sandbox.codex_hook("stop", &stop_input(true));
    let new_session = sandbox.codex_hook(
        "session-start",
        &sandbox.codex_input(
            "9a8b7c6d-5e4f-4a3b-8c2d-1e0f9a8b7c6d",
            "SessionStart",
            &json!({ "source": "startup" }),
        ),
    );

    assert!(sandbox.marker().exists(), "the user's own post-commit hook did not run");
    assert_eq!(tool_use.status.code(), Some(0), "{}", stderr(&tool_use));
    assert_eq!((stdout(&tool_use), stderr(&tool_use)), (String::new(), String::new()));
    assert_eq!(
        stop.status.code(),
        Some(0),
        "stderr: {}\nlog: {}\nengine:\n{}",
        stderr(&stop),
        sandbox.log(),
        engine.output()
    );
    assert_eq!(stderr(&stop), "");
    let decision: Value = serde_json::from_str(&stdout(&stop))
        .unwrap_or_else(|error| panic!("not one JSON object ({error}): {}", stdout(&stop)));
    assert_eq!(decision.as_object().unwrap().len(), 2, "{decision}");
    assert_eq!(decision["decision"], "block");
    let findings = sandbox.findings();
    assert_eq!(findings.len(), 1, "{findings:?}");
    assert_eq!(findings[0]["state"], "delivered");
    assert_eq!(findings[0]["commit"], head);
    let id = findings[0]["id"].as_i64().unwrap();
    let reason = decision["reason"].as_str().unwrap();
    assert!(reason.contains(TITLE), "{reason}");
    assert!(reason.contains(&format!("#{id} ")), "{reason}");
    assert!(reason.contains(&format!("archer resolve {id} fixed --agent codex")), "{reason}");
    for silent in [&continued_stop, &new_session] {
        assert_eq!(silent.status.code(), Some(0), "{}", stderr(silent));
        assert_eq!((stdout(silent), stderr(silent)), (String::new(), String::new()));
    }
    let database = rusqlite::Connection::open(sandbox.root.join("d/archer/archer.db")).unwrap();
    let reviewed_for: (String, String) = database
        .query_row("SELECT agent, session FROM jobs WHERE target = ?1", [&head], |row| {
            Ok((row.get(0)?, row.get(1)?))
        })
        .unwrap();
    assert_eq!(reviewed_for, ("codex".to_owned(), SESSION.to_owned()));
    assert_eq!(sandbox.log(), "");
}

#[test]
fn a_finding_is_listed_and_resolved_through_mcp() {
    let model = StubModel::start();
    let sandbox = Sandbox::new(&model.url);
    sandbox.install();
    let mut engine = sandbox.start_engine();
    let head = sandbox.commit_bug();
    engine.wait_for("end of the commit's review with 1 new finding", |line| {
        is_finished_with_one_new_finding(line, &head)
    });
    // Stopped, so that no write of the engine's can hold the database while it is read.
    drop(engine);
    let findings = sandbox.findings();
    assert_eq!(findings.len(), 1, "{findings:?}");
    let id = findings[0]["id"].as_i64().unwrap();
    let count_before = sandbox.archer(&["status", "--count"], "");
    let messages = [
        json!({ "jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {
            "protocolVersion": "2025-11-25", "capabilities": {},
            "clientInfo": { "name": "claude-code", "version": "2.1.0" } } }),
        json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }),
        json!({ "jsonrpc": "2.0", "id": 2, "method": "tools/call",
                "params": { "name": "list_findings", "arguments": {} } }),
        json!({ "jsonrpc": "2.0", "id": 3, "method": "tools/call", "params": {
            "name": "resolve_finding",
            "arguments": { "id": id, "verdict": "rejected", "reason": "Row 0 is a header" } } }),
    ];
    let session: String = messages.iter().map(|message| message.to_string() + "\n").collect();

    let server = sandbox.archer(&["mcp", "--agent", "claude"], &session);

    assert_eq!(server.status.code(), Some(0), "{}", stderr(&server));
    let responses: Vec<Value> =
        stdout(&server).lines().map(|line| serde_json::from_str(line).unwrap()).collect();
    assert_eq!(responses.len(), 3, "{responses:?}");
    assert_eq!(responses[0]["id"], 1);
    assert_eq!(responses[0]["result"]["protocolVersion"], "2025-11-25", "{}", responses[0]);
    let listed = &responses[1]["result"];
    assert_eq!(responses[1]["id"], 2);
    assert_eq!(listed["isError"], false, "{listed}");
    let listing = listed["content"][0]["text"].as_str().unwrap();
    assert!(listing.contains(&format!("#{id} high {FILE}:{BUG_LINE}  {TITLE}")), "{listing}");
    let resolved = &responses[2]["result"];
    assert_eq!(responses[2]["id"], 3);
    assert_eq!(resolved["isError"], false, "{resolved}");
    assert_eq!(resolved["content"][0]["text"], format!("Rejected #{id}."));

    assert_eq!(count_before.status.code(), Some(0));
    assert_eq!(stdout(&count_before), "1\n");
    let count_after = sandbox.archer(&["status", "--count"], "");
    assert_eq!(count_after.status.code(), Some(0));
    assert_eq!((stdout(&count_after), stderr(&count_after)), (String::new(), String::new()));
    let show = sandbox.archer(&["show", &id.to_string(), "--json"], "");
    assert_eq!(show.status.code(), Some(0), "{}", stderr(&show));
    let shown: Value = serde_json::from_slice(&show.stdout).unwrap();
    assert_eq!(shown["state"], "rejected", "{shown}");
    let database = rusqlite::Connection::open(sandbox.root.join("d/archer/archer.db")).unwrap();
    let verdict: (String, String, String) = database
        .query_row(
            "SELECT verdict, reason, actor FROM verdicts WHERE finding_id = ?1",
            [id],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .unwrap();
    assert_eq!(
        verdict,
        ("rejected".to_owned(), "Row 0 is a header".to_owned(), "claude".to_owned())
    );
    assert_eq!(sandbox.log(), "");
}

/// Queues a review of each of `commits` as Claude's, in this order, the way the engine
/// would have queued them had they arrived while it was busy reviewing.
fn queue_as_claudes(sandbox: &Sandbox, commits: &[&str]) {
    let data = sandbox.root.join("d/archer");
    fs::create_dir_all(&data).unwrap();
    let mut store = Store::open(&data.join("archer.db")).unwrap();
    let now = Timestamp::now();
    let repo = queue::register_repo(&mut store, &sandbox.repo().join(".git"), now).unwrap();
    for commit in commits {
        let job = NewJob {
            repo,
            worktree: sandbox.repo(),
            target: Target::Commit(commit.parse().unwrap()),
            priority: Priority::AgentCommit,
            agent: Some(Agent::Claude),
            session: Some(SESSION.to_owned()),
            transcript: Some(PathBuf::from("/home/ana/.claude/projects/shop/5f1c.jsonl")),
            requested: Request::Event,
        };
        assert!(matches!(queue::enqueue(&mut store, &job, now).unwrap(), Enqueued::New(_)));
    }
}

#[test]
fn commits_queued_behind_a_review_are_reviewed_as_one_range_whose_findings_reach_claude() {
    let model = StubModel::start();
    let sandbox = Sandbox::new(&model.url);
    sandbox.install();
    let base = sandbox.git(&["rev-parse", "HEAD"]);
    let started = Instant::now();
    let mut commits = Vec::new();
    for note in ["one", "two"] {
        fs::write(sandbox.repo().join("notes.txt"), format!("{note}\n")).unwrap();
        sandbox.git(&["add", "notes.txt"]);
        sandbox.git(&["commit", "-q", "-m", &format!("Note {note}")]);
        commits.push(sandbox.git(&["rev-parse", "HEAD"]));
    }
    let head = sandbox.commit_bug();
    commits.push(head.clone());
    queue_as_claudes(&sandbox, &commits.iter().map(String::as_str).collect::<Vec<_>>());
    let range = format!("{base}..{head}");

    let mut engine = sandbox.start_engine();
    sandbox.git(&["checkout", "-q", &commits[1]]);
    let earlier_hook = sandbox
        .claude_hook("post-tool-use", &sandbox.tool_use_input("git commit -m 'Note two'", started));
    sandbox.git(&["checkout", "-q", "main"]);
    let hook = sandbox.claude_hook(
        "post-tool-use",
        &sandbox.tool_use_input("git commit -m 'Skip the header row'", started),
    );

    assert_eq!(earlier_hook.status.code(), Some(0), "{}", stderr(&earlier_hook));
    assert_eq!(
        (stdout(&earlier_hook), stderr(&earlier_hook)),
        (String::new(), String::new()),
        "only the hook of the range's last commit delivers its findings"
    );
    assert_eq!(
        hook.status.code(),
        Some(2),
        "the post-tool-use hook did not wake Claude; stderr: {}\nlog: {}\nengine:\n{}",
        stderr(&hook),
        sandbox.log(),
        engine.output()
    );
    let message = stderr(&hook);
    assert!(
        message.starts_with(&format!(
            "Archer reviewed your commits {}..{} together and found 1 possible bug.",
            &base[..7],
            &head[..7]
        )),
        "{message}"
    );
    assert!(message.contains(TITLE), "{message}");
    engine.wait_for("the queued commits joined into one range", |line| {
        line["kind"] == "commits_joined" && line["target"] == range && line["commits"] == 3
    });
    engine.wait_for("end of the range's review with 1 new finding", |line| {
        is_finished_with_one_new_finding(line, &range)
    });
    let reviews = model.reviews();
    let changes_read: BTreeSet<&str> = reviews
        .iter()
        .filter_map(|chat| chat["messages"][1]["content"].as_str())
        .filter_map(|user| user.split("\n<task pass=").next())
        .collect();
    assert_eq!(changes_read.len(), 1, "one review, of all three commits: {changes_read:?}");
    let findings = sandbox.findings();
    assert_eq!(findings.len(), 1, "{findings:?}");
    assert_eq!(findings[0]["state"], "delivered");

    let review = sandbox.archer(&["review", &commits[0]], "");
    assert_eq!(review.status.code(), Some(0), "{}", stderr(&review));
    assert_eq!(
        stdout(&review),
        format!("{} was already reviewed. Add --force to review it again.\n", &commits[0][..7])
    );
    assert_eq!(sandbox.log(), "");
}

#[test]
fn a_commit_made_while_the_engine_is_down_is_reviewed_when_it_starts() {
    let model = StubModel::start();
    let sandbox = Sandbox::new(&model.url);
    sandbox.install();

    let started = Instant::now();
    let head = sandbox.commit_bug();
    // A hook that waited for a review with no engine would wait the default
    // `delivery.wait_secs` of 540 s, so `claude_hook` would fail it at `WAIT`.
    let hook = sandbox.claude_hook(
        "post-tool-use",
        &sandbox.tool_use_input("git add -A && git commit -m 'Skip the header row'", started),
    );

    assert!(sandbox.marker().exists(), "the user's own post-commit hook did not run");
    assert_eq!(hook.status.code(), Some(0), "{}", stderr(&hook));
    assert_eq!((stdout(&hook), stderr(&hook)), (String::new(), String::new()));
    assert!(sandbox.spool().contains(&head), "spool: {}", sandbox.spool());

    let mut engine = sandbox.start_engine();
    engine.wait_for("the spooled commit", |line| {
        line["kind"] == "event_accepted" && line["event"] == "commit" && line["queued"] == 1
    });
    engine.wait_for("start of the commit's review", |line| {
        line["kind"] == "job_started" && line["target"] == head
    });
    engine.wait_for("end of the commit's review with 1 new finding", |line| {
        is_finished_with_one_new_finding(line, &head)
    });

    let findings = sandbox.findings();
    assert_eq!(findings.len(), 1, "{findings:?}");
    assert_eq!(findings[0]["state"], "open");
    assert_eq!(findings[0]["commit"], head);
    assert_eq!(findings[0]["title"], TITLE);
    assert_eq!(sandbox.spool(), "");
    assert_eq!(sandbox.log(), "");
}

#[test]
fn a_model_server_without_logprobs_fails_the_review_and_status_says_to_update_ollama() {
    let model = StubModel::older();
    let sandbox = Sandbox::new(&model.url);
    sandbox.install();
    let mut engine = sandbox.start_engine();

    let head = sandbox.commit_bug();

    let finished = engine.wait_for("end of the commit's review", |line| {
        line["kind"] == "job_finished" && line["target"] == head
    });
    assert_eq!(finished["outcome"]["state"], "failed", "{finished}");
    assert_eq!(model.reviews().len(), 1, "nothing more is asked of it");
    assert!(sandbox.findings().is_empty());
    let status = sandbox.archer(&["status"], "");
    assert!(stdout(&status).contains("update Ollama to"), "{}", stdout(&status));
}

/// A new Python file of `functions` functions of 20 lines each.
fn long_functions(functions: u32) -> String {
    let mut file = String::new();
    for n in 1..=functions {
        let _ = writeln!(file, "def f{n}(value_{n}):\n    total = {n}");
        for step in 1..=18 {
            let _ = writeln!(file, "    total = total * {step} + value_{n} - {step}");
        }
        let _ = writeln!(file, "    return total\n\n");
    }
    file
}

#[test]
fn archer_context_shows_the_very_requests_the_review_sends() {
    const CONTEXT_TOKENS: u64 = 8192;
    let model = StubModel::start();
    let sandbox = Sandbox::new(&model.url);
    let text = format!("[model]\ncontext_tokens = {CONTEXT_TOKENS}\n\n[review]\nrefute = true\n");
    sandbox.configure(&text);
    sandbox.install();
    fs::write(sandbox.repo().join("stats.py"), long_functions(40)).unwrap();
    sandbox.git(&["add", "stats.py"]);
    let started = Instant::now();
    let head = sandbox.commit_bug();

    eprintln!("commit took {:?}", started.elapsed());
    let started = Instant::now();
    let shown = sandbox.archer(&["context", "--prompt", "--json", &head], "");
    eprintln!("context took {:?}", started.elapsed());
    let mut engine = sandbox.start_engine();
    let finished = engine.wait_for("end of the commit's review with 1 new finding", |line| {
        is_finished_with_one_new_finding(line, &head)
    });

    assert_eq!(shown.status.code(), Some(0), "archer context: {}", stderr(&shown));
    let shown: Value = serde_json::from_slice(&shown.stdout).unwrap();
    let schema: Value =
        serde_json::from_str(include_str!("../../archer-core/prompts/investigation.schema.json"))
            .unwrap();
    let request = |call: &Value, task: &Value| -> Value {
        let user =
            format!("{}{}", call["user_start"].as_str().unwrap(), task["text"].as_str().unwrap());
        let mut request = json!({
            "model": MODEL,
            "messages": [
                { "role": "system", "content": call["system"] },
                { "role": "user", "content": user },
            ],
            "stream": false,
        });
        let answer_tokens = if task["stage"] == "investigation" {
            request["format"] = schema.clone();
            700
        } else {
            request["logprobs"] = json!(true);
            request["top_logprobs"] = json!(20);
            1
        };
        request["options"] = json!({
            "temperature": 0.0,
            "seed": 0,
            "num_ctx": CONTEXT_TOKENS,
            "num_predict": answer_tokens,
        });
        request["keep_alive"] = json!("15m");
        request
    };
    let calls = shown["calls"].as_array().unwrap();
    let shown_as = |stage: &str| -> Vec<Value> {
        calls
            .iter()
            .flat_map(|call| call["tasks"].as_array().unwrap().iter().map(move |task| (call, task)))
            .filter(|(_, task)| task["stage"] == stage)
            .map(|(call, task)| request(call, task))
            .collect()
    };
    let reviews = model.reviews();
    let asked = |pass: &str| -> Vec<Value> {
        let task = format!("\n<task pass=\"{pass}\">\n");
        let user = |chat: &Value| chat["messages"][1]["content"].as_str().unwrap().contains(&task);
        reviews.iter().filter(|chat| user(chat)).cloned().collect()
    };
    // The review asks the calls riskiest first, and `archer context` lists them in diff order.
    let in_any_order = |requests: &[Value]| {
        let mut requests: Vec<String> = requests.iter().map(Value::to_string).collect();
        requests.sort_unstable();
        requests
    };
    let screenings = shown_as("screening");
    assert!(calls.len() >= 2, "{shown}");
    assert_eq!(screenings.len(), 13 * calls.len());
    assert_eq!(in_any_order(&asked("question")), in_any_order(&screenings));
    let investigations = asked("finding");
    assert_eq!(investigations.len(), 3 * calls.len());
    let shown_investigations = shown_as("investigation");
    assert!(investigations.iter().all(|asked| shown_investigations.contains(asked)));
    let [verification] = asked("verify").try_into().unwrap();
    let user = verification["messages"][1]["content"].as_str().unwrap().to_owned();
    let is_shown = |template: &Value| {
        let shown = template["messages"][1]["content"].as_str().unwrap();
        let (before, after) = shown.split_once("{claim}").unwrap();
        user.starts_with(before) && user.ends_with(after)
    };
    assert!(shown_as("verification").iter().any(is_shown), "{user}");
    let [refutation] = asked("refutation").try_into().unwrap();
    let user_start = calls[0]["user_start"].as_str().unwrap();
    assert!(refutation["messages"][1]["content"].as_str().unwrap().starts_with(user_start));
    assert_eq!(refutation["messages"][0], screenings[0]["messages"][0]);
    assert_eq!(refutation["options"]["num_ctx"], CONTEXT_TOKENS);
    assert_eq!(finished["summary"]["calls"], reviews.len(), "{finished}");
    let first_user = screenings[0]["messages"][1]["content"].as_str().unwrap();
    assert!(first_user.contains("<context source=\"intent\" title=\"Intent\">"), "{first_user}");
    let context = &finished["summary"]["context"];
    assert!(context["items"].as_u64().unwrap() > 1, "{finished}");
    assert!(context["unavailable"].is_array() && context["left_out"].is_array(), "{finished}");
}

/// Runs `archer notify commit` 20 times after a warm-up and returns the median and the
/// slowest run.
fn time_notify_commit(sandbox: &Sandbox) -> (Duration, Duration) {
    let notify = || {
        let mut command = Command::new(env!("CARGO_BIN_EXE_archer"));
        sandbox.isolated(&mut command).args(["notify", "commit"]).stdin(Stdio::null());
        let start = Instant::now();
        let output = command.output().unwrap();
        let took = start.elapsed();
        assert_eq!(output.status.code(), Some(0));
        took
    };
    // A new binary's first run can pay a one-time check by the operating system.
    notify();

    let mut times: Vec<Duration> = (0..20).map(|_| notify()).collect();
    times.sort();
    ((times[9] + times[10]) / 2, times[19])
}

#[test]
#[ignore = "times a release build: cargo test --release -p archer-cli --test loop -- --ignored --nocapture"]
fn notify_commit_takes_under_50_ms_at_the_median() {
    let model = StubModel::start();
    let sandbox = Sandbox::new(&model.url);
    sandbox.install();

    let (median, slowest) = time_notify_commit(&sandbox);

    println!(
        "archer notify commit, engine stopped: median {median:?} over 20 runs, slowest {slowest:?}"
    );
    assert!(median < Duration::from_millis(50), "median {median:?}");
    assert_eq!(sandbox.log(), "");
}

#[test]
#[ignore = "times a release build: cargo test --release -p archer-cli --test loop -- --ignored --nocapture"]
fn notify_commit_takes_under_50_ms_at_the_median_while_the_engine_runs() {
    let model = StubModel::start();
    let sandbox = Sandbox::new(&model.url);
    sandbox.install();
    let mut engine = sandbox.start_engine();
    engine.wait_for("model ready line", |line| line["kind"] == "model_ready");

    let (median, slowest) = time_notify_commit(&sandbox);

    println!(
        "archer notify commit, engine running: median {median:?} over 20 runs, slowest {slowest:?}"
    );
    assert!(median < Duration::from_millis(50), "median {median:?}");
    for _ in 0..21 {
        engine.wait_for("each commit", |line| line["kind"] == "event_accepted");
    }
    assert_eq!(sandbox.log(), "");
}
