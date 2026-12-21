//! Finding a program on `PATH` where a repository cannot plant one, and running it with a
//! time limit, keeping at most a set amount of its output.

use std::ffi::{OsStr, OsString};
use std::fs;
use std::io::{self, Read, Write};
use std::ops::ControlFlow;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::thread;
use std::time::{Duration, Instant};

use rustix::io::Errno;
use rustix::process::{Pid, WaitId, WaitIdOptions, waitid};

/// The longest pause between checks on whether the program has finished.
const LONGEST_POLL: Duration = Duration::from_millis(5);

/// How long a program may run and how much of its output is kept.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Limits {
    pub(crate) time: Duration,
    pub(crate) stdout_bytes: usize,
    pub(crate) stderr_bytes: usize,
}

/// A program that exited within its time limit.
#[derive(Debug)]
pub(crate) struct Finished {
    pub(crate) status: ExitStatus,
    pub(crate) stdout: Captured,
    pub(crate) stderr: Captured,
}

/// What was kept of one output stream.
#[derive(Debug)]
pub(crate) struct Captured {
    pub(crate) bytes: Vec<u8>,
    /// Whether the program printed more than the limit, so `bytes` is only its start.
    pub(crate) cut: bool,
}

#[derive(Debug)]
pub(crate) enum Failure {
    Spawn(io::Error),
    /// The program, or a process it started that holds its output open, ran past the time
    /// limit. The program was killed.
    TimedOut,
    Io(io::Error),
}

/// Takes a program's output as it arrives.
pub(crate) trait Sink: Send + 'static {
    /// Takes `bytes`, or breaks to read no more: the pipe is then closed, which ends a
    /// program that goes on printing.
    fn take(&mut self, bytes: &[u8]) -> ControlFlow<()>;
}

/// What [`stream`] got from a program.
#[derive(Debug)]
pub(crate) struct Streamed<S> {
    /// How the program exited, or `None` when it was killed at the time limit; the sink
    /// then holds what it printed until then.
    pub(crate) status: Option<ExitStatus>,
    pub(crate) stdout: S,
    pub(crate) stderr: Captured,
}

/// How long the threads reading a killed program's pipes are waited for, so that what it
/// printed before the time limit is kept.
const GRACE_AFTER_KILL: Duration = Duration::from_millis(200);

/// How long a program that Linux will not start because it is open for writing ("Text file
/// busy") is tried again for. Something writing it, such as an installer, or a process
/// forked while it was written that has not yet started its own program, is about to close
/// it.
const BUSY_FOR_AT_MOST: Duration = Duration::from_millis(100);

/// The pause between tries to start a program that is busy.
const BUSY_PAUSE: Duration = Duration::from_millis(5);

/// Starts `command`, trying again for up to [`BUSY_FOR_AT_MOST`] while the program is open
/// for writing. Every program Archer runs is started here.
pub(crate) fn spawn(command: &mut Command) -> io::Result<Child> {
    spawn_with(command, Command::spawn)
}

fn spawn_with(
    command: &mut Command,
    mut start: impl FnMut(&mut Command) -> io::Result<Child>,
) -> io::Result<Child> {
    let first_try = Instant::now();
    loop {
        match start(command) {
            Err(error)
                if error.kind() == io::ErrorKind::ExecutableFileBusy
                    && first_try.elapsed() < BUSY_FOR_AT_MOST =>
            {
                thread::sleep(BUSY_PAUSE);
            }
            started => return started,
        }
    }
}

/// Runs `command`, feeding it `input` on stdin when given, and kills it once it has run for
/// `limits.time`. Threads drain both output pipes, reading and discarding past each limit,
/// so the program never stalls on a full pipe. A process the program left behind that keeps
/// a pipe open is abandoned at the deadline, never waited for.
pub(crate) fn run(
    command: &mut Command,
    input: Option<&[u8]>,
    limits: Limits,
) -> Result<Finished, Failure> {
    run_stopping(command, input, limits, Stop::Program)
}

/// [`run`], with the program in a process group of its own, all of which is killed at the
/// time limit, so that the processes it started, such as compilers and workers, stop with it.
#[cfg(unix)]
pub(crate) fn run_as_group(
    command: &mut Command,
    input: Option<&[u8]>,
    limits: Limits,
) -> Result<Finished, Failure> {
    run_stopping(command, input, limits, Stop::Group)
}

/// Which processes the time limit stops.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Stop {
    /// The program alone.
    Program,
    /// The program and every process in the process group it leads.
    Group,
}

fn run_stopping(
    command: &mut Command,
    input: Option<&[u8]>,
    limits: Limits,
    stop: Stop,
) -> Result<Finished, Failure> {
    let stdout =
        Capped { captured: Captured { bytes: Vec::new(), cut: false }, limit: limits.stdout_bytes };
    let streamed = stream_stopping(command, input, limits.time, stdout, limits.stderr_bytes, stop)?;
    let Some(status) = streamed.status else { return Err(Failure::TimedOut) };
    Ok(Finished { status, stdout: streamed.stdout.captured, stderr: streamed.stderr })
}

/// Like [`run`], but hands stdout to `stdout` as it arrives, and keeps what it took when
/// the program is killed at `time`. Fails with [`Failure::TimedOut`] only when a process
/// the program left behind holds a pipe open.
pub(crate) fn stream<S: Sink>(
    command: &mut Command,
    input: Option<&[u8]>,
    time: Duration,
    stdout: S,
    stderr_bytes: usize,
) -> Result<Streamed<S>, Failure> {
    stream_stopping(command, input, time, stdout, stderr_bytes, Stop::Program)
}

fn stream_stopping<S: Sink>(
    command: &mut Command,
    input: Option<&[u8]>,
    time: Duration,
    stdout: S,
    stderr_bytes: usize,
    stop: Stop,
) -> Result<Streamed<S>, Failure> {
    command.stdout(Stdio::piped()).stderr(Stdio::piped());
    if input.is_some() {
        command.stdin(Stdio::piped());
    }
    #[cfg(unix)]
    if stop == Stop::Group {
        std::os::unix::process::CommandExt::process_group(command, 0);
    }
    let deadline = Instant::now().checked_add(time);
    let mut child = spawn(command).map_err(Failure::Spawn)?;
    let group = (stop == Stop::Group).then(|| child.id());
    collect(&mut child, input, deadline, stdout, stderr_bytes, group)
}

/// Feeds `input` to `child`, drains its output, and waits for it until `deadline`, when it
/// is killed, with its process `group` if it has one. `child` is reaped last: until then its
/// process ID, which is also its group's, cannot be given to another process, so the group
/// that is killed is always its own.
fn collect<S: Sink>(
    child: &mut Child,
    input: Option<&[u8]>,
    deadline: Option<Instant>,
    stdout: S,
    stderr_bytes: usize,
    group: Option<u32>,
) -> Result<Streamed<S>, Failure> {
    let written = match (child.stdin.take(), input) {
        (Some(mut stdin), Some(input)) => {
            let input = input.to_vec();
            Some(in_background(move || stdin.write_all(&input)))
        }
        _ => None,
    };
    let stdout_pipe = child.stdout.take();
    let stdout = in_background(move || drain(stdout_pipe, stdout));
    let stderr_pipe = child.stderr.take();
    let stderr =
        Capped { captured: Captured { bytes: Vec::new(), cut: false }, limit: stderr_bytes };
    let stderr = in_background(move || drain(stderr_pipe, stderr));

    let exited = wait_until(child, deadline, group);
    let readers_deadline = match exited {
        Ok(true) => deadline,
        Ok(false) | Err(_) => Instant::now().checked_add(GRACE_AFTER_KILL),
    };
    let outputs = finish(&stdout, readers_deadline)
        .and_then(|stdout| Ok((stdout, finish(&stderr, readers_deadline)?)));
    if let (Err(Failure::TimedOut), Some(group)) = (&outputs, group) {
        // Whatever still holds the pipes open is in the group.
        kill_group(group);
    }
    let status = child.wait().map_err(Failure::Io)?;
    let status = exited.map_err(Failure::Io)?.then_some(status);
    let (stdout, stderr) = outputs?;
    let stdout = stdout.map_err(Failure::Io)?;
    let stderr = stderr.map_err(Failure::Io)?.captured;
    if let (Some(written), Some(status)) = (written, status) {
        let written = finish(&written, deadline)?;
        // A program that stops early breaks the pipe; its exit status then says why.
        if status.success() {
            written.map_err(Failure::Io)?;
        }
    }
    Ok(Streamed { status, stdout, stderr })
}

/// Keeps the first `limit` bytes, and notes whether there were more.
struct Capped {
    captured: Captured,
    limit: usize,
}

impl Sink for Capped {
    fn take(&mut self, bytes: &[u8]) -> ControlFlow<()> {
        let room = self.limit.saturating_sub(self.captured.bytes.len());
        let kept = bytes.len().min(room);
        self.captured.bytes.extend_from_slice(&bytes[..kept]);
        self.captured.cut |= kept < bytes.len();
        ControlFlow::Continue(())
    }
}

fn in_background<T: Send + 'static>(work: impl FnOnce() -> T + Send + 'static) -> Receiver<T> {
    let (sender, receiver) = mpsc::sync_channel(1);
    thread::spawn(move || {
        // The receiver is gone only when the run was abandoned, so the result has no reader.
        let _ = sender.send(work());
    });
    receiver
}

fn finish<T>(receiver: &Receiver<T>, deadline: Option<Instant>) -> Result<T, Failure> {
    let result = match deadline {
        Some(deadline) => receiver.recv_timeout(deadline.saturating_duration_since(Instant::now())),
        None => receiver.recv().map_err(|_| RecvTimeoutError::Disconnected),
    };
    result.map_err(|error| match error {
        RecvTimeoutError::Timeout => Failure::TimedOut,
        RecvTimeoutError::Disconnected => {
            Failure::Io(io::Error::other("a thread handling the program's pipes panicked"))
        }
    })
}

/// Waits for `child` to exit, without reaping it, or kills it, with its process `group` if
/// it has one, at `deadline`. Returns whether it exited by itself. No deadline means waiting
/// as long as it takes.
fn wait_until(
    child: &mut Child,
    deadline: Option<Instant>,
    group: Option<u32>,
) -> io::Result<bool> {
    let Some(deadline) = deadline else {
        return has_exited(child, WaitIdOptions::empty()).inspect_err(|_| {
            let _ = child.kill();
        });
    };
    let mut pause = Duration::from_millis(1);
    loop {
        match has_exited(child, WaitIdOptions::NOHANG) {
            Ok(true) => return Ok(true),
            Ok(false) => {}
            Err(error) => {
                // The threads reading its pipes would otherwise wait for it forever.
                let _ = child.kill();
                return Err(error);
            }
        }
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            if let Some(group) = group {
                kill_group(group);
            }
            // Killing fails only when the program has just exited.
            let _ = child.kill();
            return Ok(false);
        }
        thread::sleep(pause.min(left));
        pause = (pause * 2).min(LONGEST_POLL);
    }
}

/// Whether `child` has exited, leaving it to be reaped by [`Child::wait`]. With
/// [`WaitIdOptions::NOHANG`] it answers at once, and otherwise it waits for the exit.
fn has_exited(child: &Child, options: WaitIdOptions) -> io::Result<bool> {
    let options = options | WaitIdOptions::EXITED | WaitIdOptions::NOWAIT;
    loop {
        match waitid(WaitId::Pid(Pid::from_child(child)), options) {
            Ok(status) => return Ok(status.is_some()),
            Err(Errno::INTR) => {}
            Err(error) => return Err(error.into()),
        }
    }
}

/// Kills every process in the process group `group`. It fails only when none is left.
#[cfg(unix)]
fn kill_group(group: u32) {
    if let Some(group) = i32::try_from(group).ok().and_then(rustix::process::Pid::from_raw) {
        let _ = rustix::process::kill_process_group(group, rustix::process::Signal::KILL);
    }
}

fn drain<S: Sink>(pipe: Option<impl Read>, mut sink: S) -> io::Result<S> {
    let Some(mut pipe) = pipe else { return Ok(sink) };
    let mut buffer = vec![0; 64 << 10];
    loop {
        match pipe.read(&mut buffer) {
            Ok(0) => return Ok(sink),
            Ok(read) => {
                if sink.take(&buffer[..read]).is_break() {
                    return Ok(sink);
                }
            }
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(error) => return Err(error),
        }
    }
}

/// The first executable file named `name` in [`search_folders`] of `search_path`.
pub(crate) fn find_program(name: &str, search_path: &OsStr, outside: &[&Path]) -> Option<PathBuf> {
    find_in(name, &search_folders(search_path, outside))
}

/// The absolute folders of `search_path`, resolved, that are not inside any of `outside`.
/// A relative entry such as `.` names a folder of whatever repository a program runs in, and
/// an activated `.venv/bin` or `node_modules/.bin`, or a direnv setting, can put a
/// repository's own folders on `PATH`: a program there is the repository's code. A folder
/// that cannot be resolved is skipped, and so is one whose own name, once links are followed,
/// holds the `:` that separates the entries, since [`path_of`] could not name it.
pub(crate) fn search_folders(search_path: &OsStr, outside: &[&Path]) -> Vec<PathBuf> {
    let outside: Vec<PathBuf> = outside
        .iter()
        .map(|folder| fs::canonicalize(folder).unwrap_or_else(|_| folder.to_path_buf()))
        .collect();
    std::env::split_paths(search_path)
        .filter(|folder| folder.is_absolute())
        .filter_map(|folder| fs::canonicalize(folder).ok())
        .filter(|folder| !outside.iter().any(|excluded| folder.starts_with(excluded)))
        .filter(|folder| std::env::join_paths([folder]).is_ok())
        .collect()
}

/// `folders`, from [`search_folders`], as the `PATH` of a program. It is never empty, which a
/// shell reads as the folder the program runs in.
pub(crate) fn path_of(folders: &[PathBuf]) -> OsString {
    std::env::join_paths(folders)
        .ok()
        .filter(|path| !path.is_empty())
        .unwrap_or_else(|| "/dev/null".into())
}

/// The first executable file named `name` in `folders`.
pub(crate) fn find_in(name: &str, folders: &[PathBuf]) -> Option<PathBuf> {
    folders.iter().map(|folder| folder.join(name)).find(|path| is_executable_file(path))
}

pub(crate) fn is_executable_file(path: &Path) -> bool {
    fs::metadata(path)
        .is_ok_and(|metadata| metadata.is_file() && metadata.permissions().mode() & 0o111 != 0)
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::PermissionsExt;

    use tempfile::TempDir;

    use super::*;

    fn write_program(folder: &Path, name: &str) -> PathBuf {
        let program = folder.join(name);
        fs::write(&program, "#!/bin/sh\n").unwrap();
        fs::set_permissions(&program, fs::Permissions::from_mode(0o755)).unwrap();
        program
    }

    #[test]
    fn relative_search_path_entries_are_skipped() {
        let bin = TempDir::new().unwrap();
        let program = write_program(bin.path(), "ruff");
        let here = std::env::current_dir().unwrap();
        let climb: PathBuf = here.components().skip(1).map(|_| "..").collect();
        let relative = climb.join(bin.path().strip_prefix("/").unwrap());
        assert!(relative.join("ruff").is_file(), "the relative entry would find it");

        let search_path = std::env::join_paths([relative.as_path(), Path::new(".")]).unwrap();

        assert_eq!(find_program("ruff", &search_path, &[]), None);
        let search_path = std::env::join_paths([relative.as_path(), bin.path()]).unwrap();
        let found = find_program("ruff", &search_path, &[]);
        assert_eq!(found, Some(fs::canonicalize(&program).unwrap()));
    }

    #[test]
    fn folders_inside_an_excluded_folder_are_skipped() {
        let repository = TempDir::new().unwrap();
        let inside = repository.path().join(".venv/bin");
        fs::create_dir_all(&inside).unwrap();
        write_program(&inside, "git");
        let elsewhere = TempDir::new().unwrap();
        let program = write_program(elsewhere.path(), "git");
        let search_path = std::env::join_paths([inside.as_path(), elsewhere.path()]).unwrap();

        let found = find_program("git", &search_path, &[repository.path()]);

        assert_eq!(found, Some(fs::canonicalize(program).unwrap()));
    }

    #[test]
    fn a_folder_no_search_path_can_name_is_skipped() {
        let bin = TempDir::new().unwrap();
        let odd = TempDir::new().unwrap();
        fs::create_dir(odd.path().join("a:b")).unwrap();
        let link = odd.path().join("link");
        std::os::unix::fs::symlink(odd.path().join("a:b"), &link).unwrap();
        let search_path = std::env::join_paths([link.as_path(), bin.path()]).unwrap();

        let folders = search_folders(&search_path, &[]);

        assert_eq!(folders, [fs::canonicalize(bin.path()).unwrap()]);
    }

    #[test]
    fn a_search_path_of_no_folders_is_not_the_current_folder() {
        assert_eq!(path_of(&[]), "/dev/null");
        assert_eq!(path_of(&["/bin".into(), "/usr/bin".into()]), "/bin:/usr/bin");
    }

    #[test]
    fn a_file_that_is_not_executable_is_not_a_program() {
        let bin = TempDir::new().unwrap();
        fs::write(bin.path().join("ruff"), "#!/bin/sh\n").unwrap();

        assert_eq!(find_program("ruff", bin.path().as_os_str(), &[]), None);
    }

    const LONG_ENOUGH: Limits =
        Limits { time: Duration::from_secs(60), stdout_bytes: 1024, stderr_bytes: 1024 };

    fn sh(script: &str) -> Command {
        let mut command = Command::new("sh");
        command.args(["-c", script]);
        command
    }

    #[test]
    fn output_within_the_limits_is_kept_whole() {
        let finished = run(&mut sh("printf out; printf err >&2; exit 3"), None, LONG_ENOUGH)
            .expect("finishes");

        assert_eq!(finished.status.code(), Some(3));
        assert_eq!(finished.stdout.bytes, b"out");
        assert!(!finished.stdout.cut);
        assert_eq!(finished.stderr.bytes, b"err");
        assert!(!finished.stderr.cut);
    }

    #[test]
    fn output_past_a_limit_is_cut_and_the_rest_drained() {
        let limits = Limits { stdout_bytes: 10, stderr_bytes: 4, ..LONG_ENOUGH };

        let finished =
            run(&mut sh("head -c 1000000 /dev/zero; printf 0123456789 >&2; exit 0"), None, limits)
                .expect("finishes");

        assert!(finished.status.success());
        assert_eq!(finished.stdout.bytes, [0; 10]);
        assert!(finished.stdout.cut);
        assert_eq!(finished.stderr.bytes, b"0123");
        assert!(finished.stderr.cut);
    }

    #[test]
    fn output_exactly_at_the_limit_is_not_cut() {
        let limits = Limits { stdout_bytes: 3, ..LONG_ENOUGH };

        let finished = run(&mut sh("printf abc"), None, limits).expect("finishes");

        assert_eq!(finished.stdout.bytes, b"abc");
        assert!(!finished.stdout.cut);
    }

    #[test]
    fn input_is_fed_to_stdin() {
        let input = vec![b'x'; 1 << 20];

        let finished = run(&mut sh("wc -c"), Some(&input), LONG_ENOUGH).expect("finishes");

        assert_eq!(String::from_utf8_lossy(&finished.stdout.bytes).trim(), "1048576");
    }

    #[test]
    fn a_program_that_ignores_its_input_still_reports_its_status() {
        let input = vec![b'x'; 1 << 20];

        let finished = run(&mut sh("exit 4"), Some(&input), LONG_ENOUGH).expect("finishes");

        assert_eq!(finished.status.code(), Some(4));
    }

    #[test]
    fn a_program_past_its_time_limit_is_killed_promptly() {
        let limits = Limits { time: Duration::from_millis(50), ..LONG_ENOUGH };
        let started = Instant::now();

        let failure = run(&mut sh("exec sleep 30"), None, limits).unwrap_err();

        assert!(matches!(failure, Failure::TimedOut), "{failure:?}");
        assert!(started.elapsed() < Duration::from_secs(10), "{:?}", started.elapsed());
    }

    #[test]
    fn a_process_left_holding_the_output_open_is_abandoned_at_the_deadline() {
        let limits = Limits { time: Duration::from_millis(200), ..LONG_ENOUGH };
        let started = Instant::now();

        let failure = run(&mut sh("sleep 30 & exit 0"), None, limits).unwrap_err();

        assert!(matches!(failure, Failure::TimedOut), "{failure:?}");
        assert!(started.elapsed() < Duration::from_secs(10), "{:?}", started.elapsed());
    }

    struct Collected(Vec<u8>);

    impl Sink for Collected {
        fn take(&mut self, bytes: &[u8]) -> ControlFlow<()> {
            self.0.extend_from_slice(bytes);
            ControlFlow::Continue(())
        }
    }

    #[test]
    fn a_streamed_program_killed_at_its_time_limit_keeps_what_it_printed() {
        let started = Instant::now();

        let streamed = stream(
            &mut sh("printf partial; exec sleep 30"),
            None,
            Duration::from_millis(300),
            Collected(Vec::new()),
            1024,
        )
        .expect("streams");

        assert!(streamed.status.is_none());
        assert_eq!(streamed.stdout.0, b"partial");
        assert!(started.elapsed() < Duration::from_secs(10), "{:?}", started.elapsed());
    }

    #[test]
    fn a_group_past_its_time_limit_is_killed_with_the_processes_it_started() {
        let folder = tempfile::tempdir().expect("temporary folder");
        let marker = folder.path().join("marker");
        let script = format!("(sleep 3; touch '{}') & exec sleep 30", marker.display());
        let limits = Limits { time: Duration::from_millis(1500), ..LONG_ENOUGH };

        let failure = run_as_group(&mut sh(&script), None, limits).unwrap_err();

        assert!(matches!(failure, Failure::TimedOut), "{failure:?}");
        thread::sleep(Duration::from_secs(3));
        assert!(!marker.exists(), "a process the program started outlived it");
    }

    #[test]
    fn what_an_exited_group_leader_left_holding_the_output_is_killed_at_the_deadline() {
        let folder = tempfile::tempdir().expect("temporary folder");
        let marker = folder.path().join("marker");
        let script = format!("(sleep 3; touch '{}') & exit 0", marker.display());
        let limits = Limits { time: Duration::from_millis(1500), ..LONG_ENOUGH };

        let failure = run_as_group(&mut sh(&script), None, limits).unwrap_err();

        assert!(matches!(failure, Failure::TimedOut), "{failure:?}");
        thread::sleep(Duration::from_secs(3));
        assert!(!marker.exists(), "a process the program left behind outlived the deadline");
    }

    #[test]
    fn a_program_busy_for_a_moment_is_started_once_it_is_free() {
        let mut tries = 0;

        let child = spawn_with(sh("printf ran").stdout(Stdio::piped()), |command| {
            tries += 1;
            if tries < 3 { Err(io::ErrorKind::ExecutableFileBusy.into()) } else { command.spawn() }
        })
        .expect("starts once it is free");

        assert_eq!(child.wait_with_output().unwrap().stdout, b"ran");
        assert_eq!(tries, 3);
    }

    #[test]
    fn a_program_still_open_for_writing_is_run_once_it_is_closed() {
        let bin = TempDir::new().unwrap();
        let program = bin.path().join("tool");
        let mut writing = fs::File::create(&program).unwrap();
        writing.write_all(b"#!/bin/sh\nprintf ran\n").unwrap();
        fs::set_permissions(&program, fs::Permissions::from_mode(0o755)).unwrap();
        let mut writing = Some(writing);
        let mut first_try = None;

        let child = spawn_with(Command::new(&program).stdout(Stdio::piped()), |command| {
            let started = command.spawn();
            first_try.get_or_insert_with(|| started.as_ref().map_err(io::Error::kind).err());
            drop(writing.take());
            started
        })
        .expect("runs once it is closed");

        assert_eq!(child.wait_with_output().unwrap().stdout, b"ran");
        if cfg!(target_os = "linux") {
            assert_eq!(first_try, Some(Some(io::ErrorKind::ExecutableFileBusy)));
        }
    }

    #[test]
    fn a_program_busy_for_longer_is_a_spawn_failure_that_says_so() {
        let mut tries = 0;

        let error = spawn_with(&mut sh("exit 0"), |_| {
            tries += 1;
            Err(io::ErrorKind::ExecutableFileBusy.into())
        })
        .unwrap_err();

        assert_eq!(error.kind(), io::ErrorKind::ExecutableFileBusy);
        assert!(tries > 1, "it was tried {tries} time");
    }

    #[test]
    fn a_program_that_cannot_start_for_another_reason_is_tried_once() {
        let mut tries = 0;

        let error = spawn_with(&mut sh("exit 0"), |_| {
            tries += 1;
            Err(io::ErrorKind::NotFound.into())
        })
        .unwrap_err();

        assert_eq!(error.kind(), io::ErrorKind::NotFound);
        assert_eq!(tries, 1);
    }

    #[test]
    fn a_program_that_cannot_start_is_a_spawn_failure() {
        let mut command = Command::new("/nonexistent/archer-test-program");

        let failure = run(&mut command, None, LONG_ENOUGH).unwrap_err();

        assert!(matches!(failure, Failure::Spawn(_)), "{failure:?}");
    }
}
