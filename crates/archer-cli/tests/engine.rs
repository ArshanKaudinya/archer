//! End-to-end checks of `archer` with no command, which runs the engine.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::fs;
use std::io::{BufRead, BufReader};
use std::net::TcpListener;
use std::path::PathBuf;
use std::process::{Child, Command, Output, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver};
use std::thread;
use std::time::{Duration, Instant};

const WAIT: Duration = Duration::from_secs(10);

/// Archer directories of their own, removed when dropped. Short names keep the socket path
/// under macOS's 104-byte limit.
struct Sandbox {
    root: PathBuf,
    model_url: String,
}

impl Sandbox {
    fn new() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let name =
            format!("archer-e{}-{}", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed));
        let root = std::env::temp_dir().join(name);
        let _ = fs::remove_dir_all(&root);
        for dir in ["home", "c/archer", "d", "s"] {
            fs::create_dir_all(root.join(dir)).unwrap();
        }
        // Pinned off, though it is the default, so that a review that finds a critical bug
        // never shows a real notification if the default changes.
        let config = "[delivery]\ndesktop_notifications = false\n";
        fs::write(root.join("c/archer/config.toml"), config).unwrap();
        let root = fs::canonicalize(root).unwrap();
        let socket = root.join("s/archer/archer.sock");
        assert!(socket.as_os_str().len() < 104, "socket path too long: {}", socket.display());
        Self { root, model_url: closed_port_url() }
    }

    fn archer(&self, args: &[&str]) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_archer"));
        command
            .args(args)
            .current_dir(self.root.join("home"))
            .env("HOME", self.root.join("home"))
            .env("XDG_CONFIG_HOME", self.root.join("c"))
            .env("XDG_DATA_HOME", self.root.join("d"))
            .env("XDG_STATE_HOME", self.root.join("s"))
            .env("XDG_CACHE_HOME", self.root.join("k"))
            .env("ARCHER_MODEL_URL", &self.model_url)
            .env_remove("ARCHER_MODEL")
            .env("GIT_CEILING_DIRECTORIES", &self.root)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env_remove("GIT_DIR")
            .env_remove("GIT_WORK_TREE")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        command
    }

    /// Starts the engine, with a thread passing each line it prints to the receiver.
    fn start(&self, args: &[&str]) -> (Engine, Receiver<String>) {
        let mut child = self.archer(args).stderr(Stdio::inherit()).spawn().unwrap();
        let stdout = child.stdout.take().unwrap();
        let (sender, lines) = mpsc::channel();
        thread::spawn(move || {
            for line in BufReader::new(stdout).lines() {
                let Ok(line) = line else { return };
                if sender.send(line).is_err() {
                    return;
                }
            }
        });
        (Engine(child), lines)
    }

    /// Runs a command that must finish on its own, killing it if it does not.
    fn run(&self, args: &[&str]) -> Output {
        let mut child = self.archer(args).spawn().unwrap();
        let deadline = Instant::now() + WAIT;
        while child.try_wait().unwrap().is_none() {
            if Instant::now() >= deadline {
                let _ = child.kill();
                panic!("`archer {}` did not finish within {WAIT:?}", args.join(" "));
            }
            thread::sleep(Duration::from_millis(10));
        }
        child.wait_with_output().unwrap()
    }

    fn status_engine_line(&self) -> String {
        let text = stdout(&self.run(&["status"]));
        text.lines().next().unwrap().to_owned()
    }
}

impl Drop for Sandbox {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

/// A running engine, killed when dropped so a failing test leaves none behind.
struct Engine(Child);

impl Engine {
    fn kill(&mut self) {
        self.0.kill().unwrap();
        self.0.wait().unwrap();
    }
}

impl Drop for Engine {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// The URL of a local port nothing listens on.
fn closed_port_url() -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    drop(listener);
    format!("http://127.0.0.1:{port}")
}

fn stdout(output: &Output) -> String {
    assert_eq!(output.status.code(), Some(0), "{}", String::from_utf8_lossy(&output.stderr));
    String::from_utf8(output.stdout.clone()).unwrap()
}

fn next_line(lines: &Receiver<String>) -> String {
    lines.recv_timeout(WAIT).expect("the engine printed no line in time")
}

/// Whether `line` starts with a `HH:MM:SSZ` time and a space.
fn starts_with_clock(line: &str) -> bool {
    let bytes = line.as_bytes();
    bytes.len() > 10
        && [0, 1, 3, 4, 6, 7].iter().all(|&i| bytes[i].is_ascii_digit())
        && &line[2..3] == ":"
        && &line[5..6] == ":"
        && &line[8..10] == "Z "
}

#[test]
fn the_engine_runs_once_and_status_follows_it() {
    let sandbox = Sandbox::new();
    let (mut engine, lines) = sandbox.start(&[]);

    assert_eq!(
        next_line(&lines),
        format!(
            "archer {} · model qwen2.5-coder:14b · watching for commits (Ctrl-C to stop)",
            env!("CARGO_PKG_VERSION")
        )
    );
    let listening = next_line(&lines);
    assert!(starts_with_clock(&listening), "{listening}");
    assert!(listening[10..].starts_with("listen   on "), "{listening}");

    let second = sandbox.run(&[]);
    assert_eq!(stdout(&second), "Archer is already running. See `archer status`.\n");
    assert_eq!(sandbox.status_engine_line(), "engine    running");

    engine.kill();
    assert_eq!(sandbox.status_engine_line(), "engine    not running · start it with `archer`");
}

#[test]
fn json_prints_one_activity_per_line_and_already_running_as_json() {
    let sandbox = Sandbox::new();
    let (_engine, lines) = sandbox.start(&["--json"]);

    let first: serde_json::Value = serde_json::from_str(&next_line(&lines)).unwrap();
    assert_eq!(first["v"], 1);
    assert_eq!(first["kind"], "listening");
    assert!(first["socket"].as_str().unwrap().ends_with("archer.sock"), "{first}");
    assert!(first["at"].as_i64().unwrap() > 1_735_689_600_000, "{first}");

    let second: serde_json::Value =
        serde_json::from_str(&stdout(&sandbox.run(&["--json"]))).unwrap();
    assert_eq!(second, serde_json::json!({ "v": 1, "kind": "already_running" }));

    let status: serde_json::Value =
        serde_json::from_str(&stdout(&sandbox.run(&["status", "--json"]))).unwrap();
    assert_eq!(status["engine"]["running"], true);
    assert_eq!(status["findings"], serde_json::Value::Null);
}

/// Starts the engine in a repository whose config sets a key only yours may set, and
/// returns the first line it prints on stdout and on stderr.
fn first_lines_with_a_config_warning(sandbox: &Sandbox, args: &[&str]) -> (String, String) {
    let repo = sandbox.root.join("home/shop");
    fs::create_dir_all(repo.join(".archer")).unwrap();
    let init = Command::new("git")
        .args(["init", "-q"])
        .current_dir(&repo)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .status()
        .unwrap();
    assert!(init.success());
    fs::write(repo.join(".archer/config.toml"), "[model]\nurl = \"http://elsewhere\"\n").unwrap();

    let mut child = sandbox.archer(args).current_dir(&repo).spawn().unwrap();
    let (mut stdout, mut stderr) = (String::new(), String::new());
    BufReader::new(child.stderr.take().unwrap()).read_line(&mut stderr).unwrap();
    BufReader::new(child.stdout.take().unwrap()).read_line(&mut stdout).unwrap();
    drop(Engine(child));
    (stdout, stderr)
}

fn config_warning(sandbox: &Sandbox) -> String {
    format!(
        "ignored `model.url` in {}: it chooses a model or where your code is sent, so it is \
         read only from your global config",
        sandbox.root.join("home/shop/.archer/config.toml").display()
    )
}

#[test]
fn a_config_warning_goes_to_stderr_as_text_before_the_engine_starts() {
    let sandbox = Sandbox::new();

    let (stdout, stderr) = first_lines_with_a_config_warning(&sandbox, &[]);

    assert_eq!(stderr, format!("warning: {}\n", config_warning(&sandbox)));
    assert!(stdout.starts_with("archer "), "{stdout}");
}

#[test]
fn json_puts_a_config_warning_on_stderr_as_the_running_engine_reports_one() {
    let sandbox = Sandbox::new();

    let (stdout, stderr) = first_lines_with_a_config_warning(&sandbox, &["--json"]);

    let warning: serde_json::Value = serde_json::from_str(&stderr).unwrap();
    assert_eq!(
        warning,
        serde_json::json!({ "v": 1, "kind": "config_warning", "detail": config_warning(&sandbox) })
    );
    let first: serde_json::Value = serde_json::from_str(&stdout).unwrap();
    assert_eq!(first["kind"], "listening");
}
