use std::fs::{self, File, OpenOptions, TryLockError};
use std::io::{self, BufRead, BufReader, Seek, SeekFrom, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::thread;
use std::time::{Duration, Instant};

use super::{DrainError, EngineLock, IpcError, PRIVATE_FILE_MODE};
use crate::event::{Event, EventError, MAX_LINE_BYTES};
use crate::paths::Paths;

const LOCK_POLL_INTERVAL: Duration = Duration::from_millis(1);

/// Whether a drain could take what the spool held.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Drained {
    /// Every spooled event was handed over.
    All,
    /// A writer held the spool's lock, so the events in the spool wait for the next drain.
    SpoolLocked,
}

/// Appends `event` to the spool as one whole line, creating the file with mode `0600`.
/// Many writers may append at once. A drain holds the lock only while it moves the spool's
/// content aside; this waits for it at most `deadline`, but always tries once.
///
/// The line is written as `\n` + line + `\n`, so a partial line left by a failed write is
/// always ended before the next event, and costs only itself.
///
/// # Errors
///
/// [`IpcError::SpoolBusy`] when a drain held the lock past `deadline`, and
/// [`IpcError::SpoolAppend`] when the spool cannot be opened, locked or written.
pub(crate) fn spool_append(path: &Path, event: &Event, deadline: Duration) -> Result<(), IpcError> {
    let give_up = Instant::now() + deadline;
    let append_error = |source| IpcError::SpoolAppend { path: path.to_path_buf(), source };
    let line = format!("\n{}\n", event.to_line());
    let mut file = OpenOptions::new()
        .append(true)
        .create(true)
        .mode(PRIVATE_FILE_MODE)
        .open(path)
        .map_err(append_error)?;
    loop {
        match file.try_lock_shared() {
            Ok(()) => break,
            Err(TryLockError::WouldBlock) => {
                let left = give_up.saturating_duration_since(Instant::now());
                if left.is_zero() {
                    return Err(IpcError::SpoolBusy { path: path.to_path_buf() });
                }
                thread::sleep(left.min(LOCK_POLL_INTERVAL));
            }
            Err(TryLockError::Error(source)) => return Err(append_error(source)),
        }
    }
    let written = file.write_all(line.as_bytes()).map_err(append_error);
    // A process spawned meanwhile by another thread holds a copy of this descriptor until it
    // execs, and a lock left behind through it would make a drain skip the spool.
    let _ = file.unlock();
    written
}

/// Passes every spooled event to `handle`.
///
/// First, a draining file left by a crash or a failed `handle` is handled. Then, if no
/// writer holds the spool's lock, the spool's content is appended to the draining file and
/// the spool is truncated, never removed, so a writer waiting for the lock appends to the
/// same file afterwards. When a writer holds the lock, the spool is left for the next
/// drain, and this returns [`Drained::SpoolLocked`]. Last, without the lock, each line of
/// the draining file is handled and the file is removed. A crash part way handles some
/// events twice, which is harmless.
///
/// Empty lines are skipped. A line that is not a valid event, including one over
/// [`MAX_LINE_BYTES`], is passed as an error and the drain goes on.
///
/// # Errors
///
/// [`DrainError::Handle`] when `handle` fails. The drain stops there and keeps the draining
/// file, so the next drain hands all of its events over again.
/// [`DrainError::Spool`] when the spool or the draining file cannot be opened, read,
/// written, truncated or removed.
pub(crate) fn spool_drain<E>(
    _lock: &mut EngineLock,
    paths: &Paths,
    mut handle: impl FnMut(Result<Event, EventError>) -> Result<(), E>,
) -> Result<Drained, DrainError<E>> {
    let draining = paths.spool_draining();
    handle_draining(&draining, &mut handle)?;
    let drained = move_aside(&paths.spool(), &draining)?;
    handle_draining(&draining, &mut handle)?;
    Ok(drained)
}

/// How many events wait for the engine to take them, which it does at once while it runs. It
/// only reads and takes no lock, so events a drain is moving meanwhile may count twice or not
/// at all.
///
/// # Errors
///
/// [`IpcError::SpoolRead`] when the spool or the draining file exists and cannot be read.
pub fn events_waiting(paths: &Paths) -> Result<usize, IpcError> {
    let count =
        |path: PathBuf| count_lines(&path).map_err(|source| IpcError::SpoolRead { path, source });
    Ok(count(paths.spool_draining())? + count(paths.spool())?)
}

/// The number of lines in the file at `path` that are not empty, or 0 without the file.
fn count_lines(path: &Path) -> io::Result<usize> {
    let mut reader = match File::open(path) {
        Ok(file) => BufReader::new(file),
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(0),
        Err(error) => return Err(error),
    };
    let mut line = Vec::new();
    let mut count = 0;
    while let Some(length) = read_capped_line(&mut reader, &mut line)? {
        count += usize::from(length > 0);
    }
    Ok(count)
}

/// Moves the spool's content, if any, to the end of `draining` under the spool's exclusive
/// lock.
fn move_aside(spool: &Path, draining: &Path) -> Result<Drained, IpcError> {
    let spool_error = |source| IpcError::SpoolDrain { path: spool.to_path_buf(), source };
    let draining_error = |source| IpcError::SpoolDrain { path: draining.to_path_buf(), source };
    let mut source = match OpenOptions::new().read(true).write(true).open(spool) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Drained::All),
        Err(error) => return Err(spool_error(error)),
    };
    match source.try_lock() {
        Ok(()) => {}
        Err(TryLockError::WouldBlock) => return Ok(Drained::SpoolLocked),
        Err(TryLockError::Error(error)) => return Err(spool_error(error)),
    }
    if source.metadata().map_err(spool_error)?.len() == 0 {
        return Ok(Drained::All);
    }
    let mut target = OpenOptions::new()
        .append(true)
        .create(true)
        .mode(PRIVATE_FILE_MODE)
        .open(draining)
        .map_err(draining_error)?;
    io::copy(&mut source, &mut target).map_err(draining_error)?;
    source.set_len(0).map_err(spool_error)?;
    // A process the engine is spawning holds a copy of this descriptor until it execs, and
    // closing ours alone would keep writers waiting until then. A failed unlock still ends
    // at the close.
    let _ = source.unlock();
    Ok(Drained::All)
}

/// Passes each line of `draining` to `handle`, then removes the file. Stops at the first
/// error from `handle`, keeping in the file only that line and those after it.
fn handle_draining<E>(
    draining: &Path,
    handle: &mut impl FnMut(Result<Event, EventError>) -> Result<(), E>,
) -> Result<(), DrainError<E>> {
    let draining_error = |source| IpcError::SpoolDrain { path: draining.to_path_buf(), source };
    let file = match File::open(draining) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(draining_error(error).into()),
    };
    let mut reader = BufReader::new(file);
    let mut line = Vec::new();
    let mut handled_bytes = 0;
    while let Some(length) = read_capped_line(&mut reader, &mut line).map_err(draining_error)? {
        if length > 0 {
            let decoded = if length > MAX_LINE_BYTES {
                Err(EventError::TooLong { bytes: length })
            } else {
                decode(&line)
            };
            if let Err(source) = handle(decoded) {
                if handled_bytes > 0 {
                    // Should this fail, the whole file stays, and the next drain hands its
                    // handled events over again, which is harmless.
                    let _ = keep_from(draining, handled_bytes);
                }
                return Err(DrainError::Handle { path: draining.to_path_buf(), source });
            }
        }
        handled_bytes += length as u64 + 1;
    }
    fs::remove_file(draining).map_err(draining_error)?;
    Ok(())
}

/// Replaces `draining` with its content from byte `offset` on. The new content is written
/// to a temporary file beside it and renamed over it, so a crash leaves one whole version.
fn keep_from(draining: &Path, offset: u64) -> io::Result<()> {
    let mut temporary = draining.as_os_str().to_owned();
    temporary.push(".tmp");
    let temporary = PathBuf::from(temporary);
    let mut source = File::open(draining)?;
    source.seek(SeekFrom::Start(offset))?;
    let mut target = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(PRIVATE_FILE_MODE)
        .open(&temporary)?;
    let kept = io::copy(&mut source, &mut target).and_then(|_| fs::rename(&temporary, draining));
    if kept.is_err() {
        let _ = fs::remove_file(&temporary);
    }
    kept
}

/// Decodes one line of the spool, without its `\n`.
fn decode(line: &[u8]) -> Result<Event, EventError> {
    let text = std::str::from_utf8(line)
        .map_err(|error| EventError::Json { detail: format!("the line is not UTF-8: {error}") })?;
    Event::from_line(text)
}

/// Reads the next line into `line` without its `\n`, keeping at most `MAX_LINE_BYTES + 1`
/// bytes of it so a huge line cannot exhaust memory. Returns the line's full length, or
/// `None` at the end of the file.
fn read_capped_line(reader: &mut impl BufRead, line: &mut Vec<u8>) -> io::Result<Option<usize>> {
    line.clear();
    let mut length = 0;
    loop {
        let available = match reader.fill_buf() {
            Ok(available) => available,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(error) => return Err(error),
        };
        if available.is_empty() {
            return Ok((length > 0).then_some(length));
        }
        let newline = available.iter().position(|&byte| byte == b'\n');
        let content = &available[..newline.unwrap_or(available.len())];
        let room = (MAX_LINE_BYTES + 1).saturating_sub(line.len());
        line.extend_from_slice(&content[..content.len().min(room)]);
        length += content.len();
        let consumed = newline.map_or(available.len(), |newline| newline + 1);
        reader.consume(consumed);
        if newline.is_some() {
            return Ok(Some(length));
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;
    use std::ffi::OsString;
    use std::fs;
    use std::os::unix::fs::PermissionsExt;
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::thread;
    use std::time::Duration;

    use super::{Drained, events_waiting, spool_append, spool_drain};
    use crate::event::{Event, EventError, EventKind, MAX_LINE_BYTES};
    use crate::ipc::EngineLock;
    use crate::ipc::{DrainError, IpcError};
    use crate::paths::Paths;
    use crate::time::Timestamp;
    use std::convert::Infallible;
    use std::fs::File;
    use std::time::Instant;

    const PATIENT: Duration = Duration::from_secs(5);

    fn paths_in(dir: &Path) -> Paths {
        let dir = OsString::from(dir);
        let paths = Paths::from_vars(move |name| {
            matches!(name, "HOME" | "XDG_STATE_HOME").then(|| dir.clone())
        })
        .unwrap();
        paths.create_state_dir().unwrap();
        paths
    }

    fn event(at: i64) -> Event {
        Event::new(
            PathBuf::from("/home/ana/src/shop"),
            EventKind::TurnEnd,
            Timestamp::from_millis(at),
        )
        .unwrap()
    }

    fn drain_all(paths: &Paths) -> (Drained, Vec<Result<Event, EventError>>) {
        let mut handled = Vec::new();
        let mut lock = EngineLock::try_acquire(paths).unwrap().unwrap();
        let drained = spool_drain(&mut lock, paths, |result| {
            handled.push(result);
            Ok::<(), Infallible>(())
        })
        .unwrap();
        (drained, handled)
    }

    #[test]
    fn append_writes_each_event_between_newlines_to_a_file_only_the_user_can_read() {
        let dir = tempfile::tempdir().unwrap();
        let spool = dir.path().join("spool.jsonl");

        spool_append(&spool, &event(1), PATIENT).unwrap();
        spool_append(&spool, &event(2), PATIENT).unwrap();

        let expected = format!("\n{}\n\n{}\n", event(1).to_line(), event(2).to_line());
        assert_eq!(fs::read_to_string(&spool).unwrap(), expected);
        assert_eq!(fs::metadata(&spool).unwrap().permissions().mode() & 0o777, 0o600);
    }

    #[test]
    fn draining_a_missing_spool_handles_nothing_and_creates_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let paths = paths_in(dir.path());

        let (drained, handled) = drain_all(&paths);

        assert_eq!(drained, Drained::All);
        assert!(handled.is_empty());
        assert!(!paths.spool().exists());
        assert!(!paths.spool_draining().exists());
    }

    #[test]
    fn a_drain_hands_over_every_event_in_order_then_empties_the_spool_without_removing_it() {
        let dir = tempfile::tempdir().unwrap();
        let paths = paths_in(dir.path());
        spool_append(&paths.spool(), &event(1), PATIENT).unwrap();
        spool_append(&paths.spool(), &event(2), PATIENT).unwrap();

        let (drained, handled) = drain_all(&paths);

        assert_eq!(drained, Drained::All);
        assert_eq!(handled, vec![Ok(event(1)), Ok(event(2))]);
        assert_eq!(fs::read(paths.spool()).unwrap(), b"");
        assert!(!paths.spool_draining().exists());
        assert_eq!(drain_all(&paths).1, vec![]);
    }

    #[test]
    fn events_waiting_counts_those_in_the_spool_and_those_a_drain_left_and_moves_none() {
        let dir = tempfile::tempdir().unwrap();
        let paths = paths_in(dir.path());
        assert_eq!(events_waiting(&paths).unwrap(), 0);
        assert!(!paths.spool().exists());

        spool_append(&paths.spool_draining(), &event(1), PATIENT).unwrap();
        spool_append(&paths.spool(), &event(2), PATIENT).unwrap();
        spool_append(&paths.spool(), &event(3), PATIENT).unwrap();

        assert_eq!(events_waiting(&paths).unwrap(), 3);
        assert_eq!(drain_all(&paths).1, vec![Ok(event(1)), Ok(event(2)), Ok(event(3))]);
        assert_eq!(events_waiting(&paths).unwrap(), 0);
    }

    #[test]
    fn malformed_and_overlong_lines_are_handed_over_as_errors_and_the_drain_goes_on() {
        let dir = tempfile::tempdir().unwrap();
        let paths = paths_in(dir.path());
        let (first, second, third) = (event(1).to_line(), event(2).to_line(), event(3).to_line());
        let overlong = vec![b'a'; MAX_LINE_BYTES + 10];
        let lines: [&[u8]; 6] = [
            first.as_bytes(),
            b"not an event",
            &overlong,
            second.as_bytes(),
            b"\xff",
            third.as_bytes(),
        ];
        fs::write(paths.spool(), lines.join(&b'\n')).unwrap();

        let (_, handled) = drain_all(&paths);

        assert_eq!(handled.len(), 6);
        assert_eq!(handled[0], Ok(event(1)));
        assert!(matches!(handled[1], Err(EventError::Json { .. })));
        assert_eq!(handled[2], Err(EventError::TooLong { bytes: MAX_LINE_BYTES + 10 }));
        assert_eq!(handled[3], Ok(event(2)));
        assert!(matches!(handled[4], Err(EventError::Json { .. })));
        assert_eq!(handled[5], Ok(event(3)));
        assert_eq!(fs::read(paths.spool()).unwrap(), b"");
    }

    #[test]
    fn a_partial_line_left_by_a_failed_append_costs_only_itself() {
        let dir = tempfile::tempdir().unwrap();
        let paths = paths_in(dir.path());
        fs::write(paths.spool(), r#"{"v":1,"kind":"turn_e"#).unwrap();

        spool_append(&paths.spool(), &event(1), PATIENT).unwrap();
        let (_, handled) = drain_all(&paths);

        assert_eq!(handled.len(), 2);
        assert!(matches!(handled[0], Err(EventError::Json { .. })));
        assert_eq!(handled[1], Ok(event(1)));
    }

    #[test]
    fn a_draining_file_left_by_a_crash_is_handled_first_then_removed() {
        let dir = tempfile::tempdir().unwrap();
        let paths = paths_in(dir.path());
        spool_append(&paths.spool_draining(), &event(1), PATIENT).unwrap();
        spool_append(&paths.spool(), &event(2), PATIENT).unwrap();

        let (_, handled) = drain_all(&paths);

        assert_eq!(handled, vec![Ok(event(1)), Ok(event(2))]);
        assert!(!paths.spool_draining().exists());
        assert_eq!(fs::read(paths.spool()).unwrap(), b"");
    }

    #[test]
    fn an_append_gives_up_when_a_drain_holds_the_lock_past_its_deadline() {
        let dir = tempfile::tempdir().unwrap();
        let paths = paths_in(dir.path());
        let stuck_drain = File::create(paths.spool()).unwrap();
        stuck_drain.lock().unwrap();

        let start = Instant::now();
        let result = spool_append(&paths.spool(), &event(1), Duration::from_millis(20));
        let elapsed = start.elapsed();

        assert!(matches!(result, Err(IpcError::SpoolBusy { path }) if path == paths.spool()));
        assert!(elapsed < Duration::from_millis(500), "append took {elapsed:?}");
        assert_eq!(fs::read(paths.spool()).unwrap(), b"");
    }

    #[test]
    fn a_failed_handler_keeps_only_the_events_not_yet_handled_for_the_next_drain() {
        let dir = tempfile::tempdir().unwrap();
        let paths = paths_in(dir.path());
        let lines = [event(1).to_line(), "not an event".to_owned(), event(2).to_line()];
        fs::write(paths.spool(), format!("\n{}\n", lines.join("\n\n"))).unwrap();
        spool_append(&paths.spool(), &event(3), PATIENT).unwrap();
        let mut lock = EngineLock::try_acquire(&paths).unwrap().unwrap();

        let mut attempted = Vec::new();
        let result = spool_drain(&mut lock, &paths, |result| {
            let Ok(event) = result else { return Ok(()) };
            attempted.push(event.clone());
            if event == self::event(2) { Err("database is locked") } else { Ok(()) }
        });

        assert!(matches!(
            result,
            Err(DrainError::Handle { ref path, source: "database is locked" })
                if *path == paths.spool_draining()
        ));
        assert_eq!(attempted, vec![event(1), event(2)]);
        assert!(paths.spool_draining().exists());
        drop(lock);
        let (_, handled) = drain_all(&paths);
        assert_eq!(handled, vec![Ok(event(2)), Ok(event(3))]);
        let left: Vec<_> =
            fs::read_dir(dir.path()).unwrap().map(|e| e.unwrap().file_name()).collect();
        assert!(!left.iter().any(|name| name.to_string_lossy().contains("draining")), "{left:?}");
    }

    #[test]
    fn a_drain_skips_a_spool_a_writer_holds_says_so_and_still_handles_a_leftover_draining_file() {
        let dir = tempfile::tempdir().unwrap();
        let paths = paths_in(dir.path());
        spool_append(&paths.spool_draining(), &event(1), PATIENT).unwrap();
        spool_append(&paths.spool(), &event(2), PATIENT).unwrap();
        let stuck_writer = File::open(paths.spool()).unwrap();
        stuck_writer.lock_shared().unwrap();

        let (drained, handled) = drain_all(&paths);

        assert_eq!(drained, Drained::SpoolLocked);
        assert_eq!(handled, vec![Ok(event(1))]);
        assert!(!paths.spool_draining().exists());
        stuck_writer.unlock().unwrap();
        assert_eq!(drain_all(&paths), (Drained::All, vec![Ok(event(2))]));
    }

    #[test]
    fn concurrent_appends_and_drains_hand_over_every_event_exactly_once() {
        const WRITERS: i64 = 8;
        const APPENDS: i64 = 200;
        let dir = tempfile::tempdir().unwrap();
        let paths = paths_in(dir.path());
        let spool = paths.spool();
        let writers_done = AtomicBool::new(false);
        let mut lock = EngineLock::try_acquire(&paths).unwrap().unwrap();

        let drained = thread::scope(|scope| {
            let drainer = scope.spawn(|| {
                let mut drained = Vec::new();
                loop {
                    let last = writers_done.load(Ordering::SeqCst);
                    spool_drain(&mut lock, &paths, |result| {
                        drained.push(result.unwrap().at());
                        Ok::<(), Infallible>(())
                    })
                    .unwrap();
                    if last {
                        return drained;
                    }
                    thread::sleep(Duration::from_millis(1));
                }
            });
            let writers: Vec<_> = (0..WRITERS)
                .map(|writer| {
                    let spool = &spool;
                    scope.spawn(move || {
                        for append in 0..APPENDS {
                            spool_append(spool, &event(writer * APPENDS + append), PATIENT)
                                .unwrap();
                        }
                    })
                })
                .collect();
            for writer in writers {
                writer.join().unwrap();
            }
            writers_done.store(true, Ordering::SeqCst);
            drainer.join().unwrap()
        });

        let unique: BTreeSet<_> = drained.iter().copied().collect();
        assert_eq!(drained.len(), unique.len());
        let expected: BTreeSet<_> = (0..WRITERS * APPENDS).map(Timestamp::from_millis).collect();
        assert_eq!(unique, expected);
    }
}
