//! End-to-end checks of `archer notify`, the command git hooks run.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::ffi::OsStr;
use std::fs::{self, DirBuilder};
use std::io::{ErrorKind, Write};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::DirBuilderExt;
use std::os::unix::net::UnixListener;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use archer_core::agent::Agent;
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

    /// `archer notify`, run in `dir` with this sandbox's home and XDG directories.
    fn notify_command(&self, dir: &Path) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_archer"));
        command
            .arg("notify")
            .current_dir(dir)
            .env("HOME", self.root.join("home"))
            .env("XDG_CONFIG_HOME", self.root.join("c"))
            .env("XDG_DATA_HOME", self.root.join("d"))
            .env("XDG_STATE_HOME", self.root.join("s"))
            .env("XDG_CACHE_HOME", self.root.join("k"))
            .env("GIT_CEILING_DIRECTORIES", &self.root)
            .env_remove("GIT_DIR")
            .env_remove("GIT_WORK_TREE")
            .env_remove("CLAUDECODE")
            .env_remove("CLAUDE_CODE_SESSION_ID")
            .env_remove("CODEX_THREAD_ID")
            .env_remove("CODEX_CI");
        command
    }

    fn notify(&self, dir: &Path, args: &[&str], stdin: &str) -> Output {
        self.notify_with(dir, args, stdin, &[])
    }

    /// [`Sandbox::notify`] with the variables `env` set too.
    fn notify_with(&self, dir: &Path, args: &[&str], stdin: &str, env: &[(&str, &str)]) -> Output {
        let mut child = self
            .notify_command(dir)
            .args(args)
            .envs(env.iter().copied())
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

/// Listens on the socket the engine would use, as a running engine does, and keeps what the
/// spool holds at the first connection, as the engine would drain it then.
struct FakeEngine {
    stop: Arc<AtomicBool>,
    listening: JoinHandle<Option<String>>,
}

impl FakeEngine {
    fn start(state_home: &Path) -> Self {
        let dir = state_home.join("archer");
        DirBuilder::new().recursive(true).mode(0o700).create(&dir).unwrap();
        let socket = dir.join("archer.sock");
        assert!(socket.as_os_str().len() < 104, "socket path too long: {}", socket.display());
        let listener = UnixListener::bind(&socket).unwrap();
        listener.set_nonblocking(true).unwrap();
        let stop = Arc::new(AtomicBool::new(false));
        let stopped = Arc::clone(&stop);
        let listening = thread::spawn(move || {
            loop {
                // Read before accepting, so that a connection made before the stop is taken.
                let stopping = stopped.load(Ordering::SeqCst);
                match listener.accept() {
                    Ok(_) => {
                        return Some(
                            fs::read_to_string(dir.join("spool.jsonl")).unwrap_or_default(),
                        );
                    }
                    Err(error) if error.kind() == ErrorKind::WouldBlock && stopping => {
                        return None;
                    }
                    Err(error) if error.kind() == ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(1));
                    }
                    Err(error) => panic!("accepting a connection failed: {error}"),
                }
            }
        });
        Self { stop, listening }
    }

    /// What the spool held when a client first connected, if one has connected by now.
    fn stop(self) -> Option<String> {
        self.stop.store(true, Ordering::SeqCst);
        self.listening.join().unwrap()
    }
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
    assert_eq!(events[0].worktree(), sandbox.repo());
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

    assert_eq!(sandbox.spooled()[0].worktree(), sandbox.repo());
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
fn a_commit_is_spooled_before_a_running_engine_is_woken() {
    let sandbox = Sandbox::new();
    let head = sandbox.commit("First");
    let engine = FakeEngine::start(&sandbox.root.join("s"));

    sandbox.notify(&sandbox.repo(), &["commit"], "");

    // notify has exited, so a connection it made is already waiting to be accepted.
    let spool_at_wake_up = engine.stop();
    let events = sandbox.spooled();
    assert!(
        matches!(&events[..], [event] if matches!(event.kind(), EventKind::Commit(id) if id.as_str() == head)),
        "{events:?}"
    );
    // The wake-up gets 5 ms, which a loaded machine can miss; the engine then finds the event
    // at its next drain. A wake-up that came must come after the event was spooled.
    if let Some(spool) = spool_at_wake_up {
        assert!(spool.contains(&head), "{spool:?}");
    }
    assert_eq!(sandbox.log(), "");
}

#[test]
fn a_commit_in_a_claude_code_command_is_tagged_with_its_session() {
    let sandbox = Sandbox::new();
    sandbox.commit("First");
    let long = "s".repeat(257);
    for (args, env, agent, session) in [
        (
            &["commit"][..],
            &[("CLAUDECODE", "1"), ("CLAUDE_CODE_SESSION_ID", "s1")][..],
            Some(Agent::Claude),
            Some("s1"),
        ),
        (&["commit"], &[("CLAUDECODE", "1")], Some(Agent::Claude), None),
        (
            &["commit"],
            &[("CLAUDECODE", "1"), ("CLAUDE_CODE_SESSION_ID", "")],
            Some(Agent::Claude),
            None,
        ),
        (
            &["commit"],
            &[("CLAUDECODE", "1"), ("CLAUDE_CODE_SESSION_ID", "s\u{1b}[2J")],
            Some(Agent::Claude),
            None,
        ),
        (
            &["commit"],
            &[("CLAUDECODE", "1"), ("CLAUDE_CODE_SESSION_ID", &long)],
            Some(Agent::Claude),
            None,
        ),
        (
            &["commit"],
            &[("CLAUDECODE", "1"), ("CLAUDE_CODE_SESSION_ID", "s1"), ("CODEX_THREAD_ID", "t1")],
            None,
            None,
        ),
        (&["commit"], &[("CLAUDECODE", "1"), ("CODEX_CI", "1")], None, None),
        (&["commit"], &[("CLAUDECODE", "0"), ("CLAUDE_CODE_SESSION_ID", "s1")], None, None),
        (
            &["--agent", "codex", "commit"],
            &[("CLAUDECODE", "1"), ("CLAUDE_CODE_SESSION_ID", "s1")],
            Some(Agent::Codex),
            None,
        ),
    ] {
        sandbox.notify_with(&sandbox.repo(), args, "", env);

        let events = sandbox.spooled();
        let event = events.last().unwrap();
        assert_eq!((event.agent(), event.session()), (agent, session), "{args:?} {env:?}");
    }
    assert_eq!(sandbox.spooled().len(), 9);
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
        log.contains("archer notify --agent bogus commit: `bogus` is not a valid agent"),
        "{log}"
    );
}

#[test]
fn an_argument_that_is_not_utf8_exits_0_and_loses_no_commit() {
    let sandbox = Sandbox::new();
    sandbox.commit("First");

    let output = sandbox
        .notify_command(&sandbox.repo())
        .args([OsStr::new("commit"), OsStr::from_bytes(b"\xff")])
        .output()
        .unwrap();

    assert_eq!(output.status.code(), Some(0));
    assert_eq!((output.stdout, output.stderr), (Vec::new(), Vec::new()));
    assert_eq!(sandbox.spooled().len(), 1);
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
    let sandbox = Sandbox::new();

    let output = sandbox.notify_command(&sandbox.repo()).arg("--help").output().unwrap();

    assert!(output.status.success());
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert!(stdout.contains("Usage: archer notify"), "{stdout}");
    assert!(stdout.contains("rewrite <amend|rebase>"), "{stdout}");
}
