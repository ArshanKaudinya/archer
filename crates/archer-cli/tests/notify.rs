//! End-to-end checks of `archer notify`, the command git hooks run.

use std::fs::{self, DirBuilder};
use std::io::{BufRead, BufReader, ErrorKind, Write};
use std::os::unix::fs::DirBuilderExt;
use std::os::unix::net::UnixListener;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

use archer_core::event::{Event, EventKind};

/// A git repository, a home and a state directory of its own, removed when dropped.
struct Sandbox {
    root: PathBuf,
}

impl Sandbox {
    fn new() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let name =
            format!("archer-n{}-{}", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed));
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

    fn commit(&self, message: &str) -> String {
        self.git(&["commit", "-q", "--allow-empty", "-m", message]);
        self.git(&["rev-parse", "HEAD"])
    }

    fn git(&self, args: &[&str]) -> String {
        let output = Command::new("git")
            .args(args)
            .current_dir(self.repo())
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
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

    fn notify(&self, dir: &Path, args: &[&str], stdin: &str) -> Output {
        let mut child = Command::new(env!("CARGO_BIN_EXE_archer"))
            .arg("notify")
            .args(args)
            .current_dir(dir)
            .env("HOME", self.root.join("home"))
            .env("XDG_STATE_HOME", self.root.join("s"))
            .env("GIT_CEILING_DIRECTORIES", &self.root)
            .env_remove("XDG_CONFIG_HOME")
            .env_remove("XDG_DATA_HOME")
            .env_remove("GIT_DIR")
            .env_remove("GIT_WORK_TREE")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        child.stdin.take().unwrap().write_all(stdin.as_bytes()).unwrap();
        let output = child.wait_with_output().unwrap();
        assert!(output.status.success(), "notify must always exit 0");
        assert_eq!(String::from_utf8_lossy(&output.stdout), "", "notify must print nothing");
        assert_eq!(String::from_utf8_lossy(&output.stderr), "", "notify must print nothing");
        output
    }

    fn spooled(&self) -> Vec<Event> {
        let spool = self.root.join("s/archer/spool.jsonl");
        let text = fs::read_to_string(spool).unwrap_or_default();
        text.lines()
            .filter(|line| !line.is_empty())
            .map(|line| Event::from_line(line).unwrap())
            .collect()
    }

    fn log(&self) -> String {
        fs::read_to_string(self.root.join("s/archer/archer.log")).unwrap_or_default()
    }
}

/// Listens on the socket the engine would use and acknowledges one event with the bytes the
/// engine writes, handing the event to the test. Every wait is bounded.
fn fake_engine(state_home: &Path) -> mpsc::Receiver<Event> {
    let dir = state_home.join("archer");
    DirBuilder::new().recursive(true).mode(0o700).create(&dir).unwrap();
    let socket = dir.join("archer.sock");
    assert!(socket.as_os_str().len() < 104, "socket path too long: {}", socket.display());
    let listener = UnixListener::bind(&socket).unwrap();
    listener.set_nonblocking(true).unwrap();
    let (sender, receiver) = mpsc::channel();
    thread::spawn(move || {
        let deadline = Instant::now() + Duration::from_secs(10);
        let stream = loop {
            match listener.accept() {
                Ok((stream, _)) => break stream,
                Err(error)
                    if error.kind() == ErrorKind::WouldBlock && Instant::now() < deadline =>
                {
                    thread::sleep(Duration::from_millis(1));
                }
                Err(error) => panic!("no client connected: {error}"),
            }
        };
        stream.set_nonblocking(false).unwrap();
        stream.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        let mut line = String::new();
        BufReader::new(&stream).read_line(&mut line).unwrap();
        let event = Event::from_line(line.strip_suffix('\n').unwrap()).unwrap();
        (&stream).write_all(b"ok\n").unwrap();
        sender.send(event).unwrap();
    });
    receiver
}

impl Drop for Sandbox {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn id(digit: char) -> String {
    digit.to_string().repeat(40)
}

#[test]
fn a_commit_is_spooled_as_one_commit_event_for_head() {
    let sandbox = Sandbox::new();
    let head = sandbox.commit("First");

    sandbox.notify(&sandbox.repo(), &["commit"], "");

    let events = sandbox.spooled();
    assert_eq!(events.len(), 1, "{events:?}");
    assert_eq!(events[0].repo(), sandbox.repo());
    assert!(matches!(events[0].kind(), EventKind::Commit(id) if id.as_str() == head));
    assert_eq!(sandbox.log(), "");
}

#[test]
fn a_commit_from_a_subdirectory_names_the_top_level() {
    let sandbox = Sandbox::new();
    sandbox.commit("First");
    let nested = sandbox.repo().join("src");
    fs::create_dir(&nested).unwrap();

    sandbox.notify(&nested, &["commit"], "");

    assert_eq!(sandbox.spooled()[0].repo(), sandbox.repo());
}

#[test]
fn an_amend_of_three_pairs_is_spooled_as_one_rewrite_event() {
    let sandbox = Sandbox::new();
    sandbox.commit("First");
    let input =
        format!("{} {}\n{} {}\n\n{} {}\n", id('1'), id('2'), id('3'), id('4'), id('5'), id('6'));

    sandbox.notify(&sandbox.repo(), &["rewrite", "amend"], &input);

    let events = sandbox.spooled();
    assert_eq!(events.len(), 1, "{events:?}");
    let EventKind::Rewrite(pairs) = events[0].kind() else {
        panic!("not a rewrite: {:?}", events[0]);
    };
    let pairs: Vec<_> = pairs.iter().map(|(old, new)| (old.to_string(), new.to_string())).collect();
    assert_eq!(pairs, [(id('1'), id('2')), (id('3'), id('4')), (id('5'), id('6'))]);
    assert_eq!(sandbox.log(), "");
}

#[test]
fn garbage_on_stdin_exits_0_spools_nothing_and_logs_one_line() {
    let sandbox = Sandbox::new();
    sandbox.commit("First");
    let input = format!("{} {}\nnot a commit \u{1b}[2J\n", id('1'), id('2'));

    sandbox.notify(&sandbox.repo(), &["rewrite", "rebase"], &input);

    assert_eq!(sandbox.spooled(), []);
    let log = sandbox.log();
    assert_eq!(log.lines().count(), 1, "{log}");
    assert!(log.contains("archer notify rewrite rebase: line 2 "), "{log}");
}

#[test]
fn outside_a_repository_exits_0_and_logs_one_line() {
    let sandbox = Sandbox::new();
    let outside = sandbox.root.join("home");

    sandbox.notify(&outside, &["commit"], "");

    assert_eq!(sandbox.spooled(), []);
    let log = sandbox.log();
    assert_eq!(log.lines().count(), 1, "{log}");
    assert!(log.contains("archer notify commit: "), "{log}");
    assert!(log.contains("is not a directory inside a git worktree"), "{log}");
}

#[test]
fn a_commit_is_recorded_quickly() {
    let sandbox = Sandbox::new();
    sandbox.commit("First");
    // A new binary's first run can pay a one-time check by the operating system.
    sandbox.notify(&sandbox.repo(), &["commit"], "");

    let start = Instant::now();
    sandbox.notify(&sandbox.repo(), &["commit"], "");
    let elapsed = start.elapsed();

    // The budget is 50 ms in a release build; this debug build on a busy CI machine gets more.
    assert!(elapsed < Duration::from_millis(500), "notify commit took {elapsed:?}");
    assert_eq!(sandbox.spooled().len(), 2);
}

#[test]
fn a_commit_is_delivered_to_a_running_engine_and_not_spooled() {
    let sandbox = Sandbox::new();
    let head = sandbox.commit("First");
    let engine = fake_engine(&sandbox.root.join("s"));

    sandbox.notify(&sandbox.repo(), &["commit"], "");

    let event = engine.recv_timeout(Duration::from_secs(5)).unwrap();
    assert!(matches!(event.kind(), EventKind::Commit(id) if id.as_str() == head), "{event:?}");
    assert_eq!(sandbox.spooled(), []);
    assert_eq!(sandbox.log(), "");
}

#[test]
fn an_unknown_agent_exits_0_records_nothing_and_logs_one_line() {
    let sandbox = Sandbox::new();
    sandbox.commit("First");

    sandbox.notify(&sandbox.repo(), &["--agent", "bogus", "commit"], "");

    assert_eq!(sandbox.spooled(), []);
    let log = sandbox.log();
    assert_eq!(log.lines().count(), 1, "{log}");
    assert!(
        log.contains("archer notify --agent bogus commit: `bogus` is not a supported agent"),
        "{log}"
    );
}

#[test]
fn arguments_a_later_git_may_add_are_ignored() {
    let sandbox = Sandbox::new();
    sandbox.commit("First");

    sandbox.notify(
        &sandbox.repo(),
        &["rewrite", "amend", "extra-arg"],
        &format!("{} {}\n", id('1'), id('2')),
    );

    assert!(
        matches!(sandbox.spooled()[..], [ref event] if matches!(event.kind(), EventKind::Rewrite(_)))
    );
    assert_eq!(sandbox.log(), "");
}

#[test]
fn help_is_still_printed_for_people() {
    let output =
        Command::new(env!("CARGO_BIN_EXE_archer")).args(["notify", "--help"]).output().unwrap();

    assert!(output.status.success());
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert!(stdout.contains("Usage: archer notify"), "{stdout}");
    assert!(stdout.contains("rewrite <amend|rebase>"), "{stdout}");
}
