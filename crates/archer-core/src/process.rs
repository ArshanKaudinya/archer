//! Running a program with a time limit, keeping at most a set amount of its output.

use std::io::{self, Read, Write};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::thread;
use std::time::{Duration, Instant};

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

/// Runs `command`, feeding it `input` on stdin when given, and kills it once it has run for
/// `limits.time`. Threads drain both output pipes, reading and discarding past each limit,
/// so the program never stalls on a full pipe. A process the program left behind that keeps
/// a pipe open is abandoned at the deadline, never waited for.
pub(crate) fn run(
    command: &mut Command,
    input: Option<&[u8]>,
    limits: Limits,
) -> Result<Finished, Failure> {
    command.stdout(Stdio::piped()).stderr(Stdio::piped());
    if input.is_some() {
        command.stdin(Stdio::piped());
    }
    let deadline = Instant::now().checked_add(limits.time);
    let mut child = command.spawn().map_err(Failure::Spawn)?;
    let written = match (child.stdin.take(), input) {
        (Some(mut stdin), Some(input)) => {
            let input = input.to_vec();
            Some(in_background(move || stdin.write_all(&input)))
        }
        _ => None,
    };
    let stdout = child.stdout.take();
    let stdout = in_background(move || read_capped(stdout, limits.stdout_bytes));
    let stderr = child.stderr.take();
    let stderr = in_background(move || read_capped(stderr, limits.stderr_bytes));

    let Some(status) = wait_until(&mut child, deadline).map_err(Failure::Io)? else {
        return Err(Failure::TimedOut);
    };
    let stdout = finish(&stdout, deadline)?.map_err(Failure::Io)?;
    let stderr = finish(&stderr, deadline)?.map_err(Failure::Io)?;
    if let Some(written) = written {
        let written = finish(&written, deadline)?;
        // A program that stops early breaks the pipe; its exit status then says why.
        if status.success() {
            written.map_err(Failure::Io)?;
        }
    }
    Ok(Finished { status, stdout, stderr })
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

/// Waits for `child` to exit, or kills it at `deadline` and returns `None`. No deadline
/// means waiting as long as it takes.
fn wait_until(child: &mut Child, deadline: Option<Instant>) -> io::Result<Option<ExitStatus>> {
    let Some(deadline) = deadline else {
        return child.wait().map(Some);
    };
    let mut pause = Duration::from_millis(1);
    loop {
        match child.try_wait() {
            Ok(Some(status)) => return Ok(Some(status)),
            Ok(None) => {}
            Err(error) => {
                // The threads reading its pipes would otherwise wait for it forever.
                let _ = child.kill();
                return Err(error);
            }
        }
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            // Killing fails only when the program has just exited, which the wait reaps.
            let _ = child.kill();
            child.wait()?;
            return Ok(None);
        }
        thread::sleep(pause.min(left));
        pause = (pause * 2).min(LONGEST_POLL);
    }
}

fn read_capped(pipe: Option<impl Read>, limit: usize) -> io::Result<Captured> {
    let mut bytes = Vec::new();
    let Some(mut pipe) = pipe else {
        return Ok(Captured { bytes, cut: false });
    };
    let limit = u64::try_from(limit).unwrap_or(u64::MAX);
    (&mut pipe).take(limit).read_to_end(&mut bytes)?;
    let discarded = io::copy(&mut pipe, &mut io::sink())?;
    Ok(Captured { bytes, cut: discarded > 0 })
}

#[cfg(test)]
mod tests {
    use super::*;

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

        let failure = run(&mut sh("sleep 5 & exit 0"), None, limits).unwrap_err();

        assert!(matches!(failure, Failure::TimedOut), "{failure:?}");
        assert!(started.elapsed() < Duration::from_secs(10), "{:?}", started.elapsed());
    }

    #[test]
    fn a_program_that_cannot_start_is_a_spawn_failure() {
        let mut command = Command::new("/nonexistent/archer-test-program");

        let failure = run(&mut command, None, LONG_ENOUGH).unwrap_err();

        assert!(matches!(failure, Failure::Spawn(_)), "{failure:?}");
    }
}
