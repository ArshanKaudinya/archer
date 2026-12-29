use std::fs::{self, Permissions};
use std::io;
use std::os::unix::fs::{FileTypeExt, PermissionsExt};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::slice;
use std::sync::mpsc::{self, Receiver, SyncSender, TrySendError};
use std::thread;
use std::time::{Duration, Instant};

use super::{EngineLock, IpcError, PRIVATE_FILE_MODE, spool_append};
use crate::event::Event;
use crate::paths::Paths;

/// The whole time a hook gives [`send`], leaving 10 ms of its 50 ms budget for starting and
/// exiting.
pub const SEND_DEADLINE: Duration = Duration::from_millis(40);

/// The part of [`send`]'s deadline kept for waking the engine. The kernel completes a
/// connection to a listening socket without waiting for the engine to accept it, in tens of
/// microseconds, so this leaves a loaded machine a hundred times that. Only an engine whose
/// backlog is full takes longer, and the event is in the spool by then.
const WAKE_DEADLINE: Duration = Duration::from_millis(5);

/// Accept errors such as running out of file descriptors persist for a while, so retrying
/// at once would spin.
const ACCEPT_RETRY_DELAY: Duration = Duration::from_millis(100);

/// The size of `sockaddr_un.sun_path`, which also holds a terminating NUL.
#[cfg(target_os = "linux")]
const SUN_PATH_BYTES: usize = 108;
#[cfg(not(target_os = "linux"))]
const SUN_PATH_BYTES: usize = 104;

/// Whether [`send`] or [`send_all`] woke a running engine. Either way the event is in the spool.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Wake {
    /// A running engine was woken, and drains the spool at once.
    Woken,
    /// No engine took the wake-up in time. Either none is running, and the next to start
    /// drains the spool, or a busy one is slow to answer, and drains it at its next tick.
    NoAnswer,
}

/// The engine's socket, bound and not yet accepting.
#[derive(Debug)]
pub(crate) struct Listener {
    socket: UnixListener,
    path: PathBuf,
}

impl Listener {
    /// Binds the engine socket with mode `0600`, first removing a stale socket left by an
    /// engine that crashed. Only the holder of the engine lock may do this. From then on a
    /// client's connection waits in the socket's backlog until [`Listener::spawn`].
    ///
    /// # Errors
    ///
    /// [`IpcError::SocketPathTooLong`] when the path does not fit in a socket address,
    /// [`IpcError::NotASocket`] when something other than a socket is at the path, and
    /// [`IpcError::Bind`] when the socket cannot be removed, created or restricted.
    pub(crate) fn bind(_lock: &EngineLock, paths: &Paths) -> Result<Self, IpcError> {
        let path = paths.socket();
        let length = path.as_os_str().len();
        let limit = SUN_PATH_BYTES - 1;
        if length > limit {
            return Err(IpcError::SocketPathTooLong { path, length, limit });
        }
        remove_stale_socket(&path)?;
        let bind_error = |source| IpcError::Bind { path: path.clone(), source };
        let socket = UnixListener::bind(&path).map_err(bind_error)?;
        fs::set_permissions(&path, Permissions::from_mode(PRIVATE_FILE_MODE))
            .map_err(bind_error)?;
        Ok(Self { socket, path })
    }

    /// Accepts connections on a thread of its own. Each connection is a wake-up, closed at
    /// once and passed to the returned channel. The channel holds one wake-up, so any that
    /// arrive before it is taken merge into it. The thread ends at the first connection
    /// after the receiver is dropped.
    ///
    /// # Errors
    ///
    /// [`IpcError::Spawn`] when the thread cannot be started.
    pub(crate) fn spawn(self) -> Result<Receiver<()>, IpcError> {
        let Self { socket, path } = self;
        let (sender, receiver) = mpsc::sync_channel(1);
        thread::Builder::new()
            .name("archer-ipc".to_owned())
            .spawn(move || accept_loop(&socket, &sender))
            .map_err(|source| IpcError::Spawn { path, source })?;
        Ok(receiver)
    }
}

/// Appends `event` to the spool, then wakes a running engine to drain it, as
/// [`send_all`] does for one event.
///
/// # Errors
///
/// As [`send_all`].
pub fn send(paths: &Paths, event: &Event, deadline: Duration) -> Result<Wake, IpcError> {
    send_all(paths, slice::from_ref(event), deadline)
}

/// Appends each of `events` to the spool in order, then wakes a running engine once to
/// drain them. The appends may take all of `deadline` but 5 ms, which are kept for the
/// wake-up, so the whole call returns within about `deadline`.
///
/// The wake-up connects to the socket and closes without writing. A connection attempt
/// still waiting at its deadline is left to finish on a thread of its own, which ends with
/// the process at the latest.
///
/// # Errors
///
/// [`IpcError::StateDir`], [`IpcError::SpoolAppend`] or [`IpcError::SpoolBusy`] when an
/// event could not be spooled. The events before it stay in the spool, no engine is woken,
/// and a running engine drains them at its next tick.
pub fn send_all(paths: &Paths, events: &[Event], deadline: Duration) -> Result<Wake, IpcError> {
    send_all_within(paths, events, deadline, WAKE_DEADLINE)
}

/// [`send_all`], keeping `wake_deadline` of `deadline` for the wake-up.
pub(crate) fn send_all_within(
    paths: &Paths,
    events: &[Event],
    deadline: Duration,
    wake_deadline: Duration,
) -> Result<Wake, IpcError> {
    let start = Instant::now();
    paths.create_state_dir()?;
    for event in events {
        let left = deadline.saturating_sub(wake_deadline + start.elapsed());
        spool_append(&paths.spool(), event, left)?;
    }
    let left = deadline.saturating_sub(start.elapsed());
    Ok(match connect(&paths.socket(), left.min(wake_deadline)) {
        Ok(_) => Wake::Woken,
        Err(_) => Wake::NoAnswer,
    })
}

/// Whether an engine accepts connections on `socket` within `timeout`.
#[must_use]
pub fn listening(socket: &Path, timeout: Duration) -> bool {
    connect(socket, timeout).is_ok()
}

/// On Linux, `connect` sleeps with no timeout while the engine's backlog is full, so it
/// runs on a thread of its own that the caller stops waiting for after `timeout`.
fn connect(socket: &Path, timeout: Duration) -> io::Result<UnixStream> {
    let (sender, receiver) = mpsc::sync_channel(1);
    let socket = socket.to_path_buf();
    thread::Builder::new().name("archer-connect".to_owned()).spawn(move || {
        let _ = sender.send(UnixStream::connect(socket));
    })?;
    receiver.recv_timeout(timeout).map_err(|_| io::ErrorKind::TimedOut)?
}

fn remove_stale_socket(path: &Path) -> Result<(), IpcError> {
    let bind_error = |source| IpcError::Bind { path: path.to_path_buf(), source };
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.file_type().is_socket() => {
            fs::remove_file(path).map_err(bind_error)
        }
        Ok(_) => Err(IpcError::NotASocket { path: path.to_path_buf() }),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(source) => Err(bind_error(source)),
    }
}

fn accept_loop(socket: &UnixListener, wakeups: &SyncSender<()>) {
    for connection in socket.incoming() {
        match connection {
            Ok(client) => {
                drop(client);
                match wakeups.try_send(()) {
                    Ok(()) | Err(TrySendError::Full(())) => {}
                    Err(TrySendError::Disconnected(())) => return,
                }
            }
            Err(_) => thread::sleep(ACCEPT_RETRY_DELAY),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::convert::Infallible;
    use std::ffi::OsString;
    use std::fs;
    use std::os::unix::fs::PermissionsExt;
    use std::os::unix::net::{UnixListener, UnixStream};
    use std::path::{Path, PathBuf};
    use std::sync::mpsc::Receiver;
    use std::thread;
    use std::time::{Duration, Instant};

    use super::{Listener, SEND_DEADLINE, Wake, listening, send, send_all_within};
    use crate::event::{Event, EventKind};
    use crate::ipc::{EngineLock, IpcError, spool_drain};
    use crate::paths::Paths;
    use crate::time::Timestamp;

    const PATIENT: Duration = Duration::from_secs(5);

    /// Sends as a hook does, but with a wake-up deadline that a loaded machine cannot miss.
    fn send_patiently(paths: &Paths, events: &[Event]) -> Result<Wake, IpcError> {
        send_all_within(paths, events, 2 * PATIENT, PATIENT)
    }

    fn paths_in(dir: &Path) -> Paths {
        let dir = OsString::from(dir);
        Paths::from_vars(move |name| matches!(name, "HOME" | "XDG_STATE_HOME").then(|| dir.clone()))
            .unwrap()
    }

    fn event(at: i64) -> Event {
        Event::new(
            PathBuf::from("/home/ana/src/shop"),
            EventKind::TurnEnd,
            Timestamp::from_millis(at),
        )
        .unwrap()
    }

    fn engine(paths: &Paths) -> (EngineLock, Receiver<()>) {
        let lock = EngineLock::try_acquire(paths).unwrap().unwrap();
        let wakeups = Listener::bind(&lock, paths).unwrap().spawn().unwrap();
        (lock, wakeups)
    }

    fn spooled(lock: &mut EngineLock, paths: &Paths) -> Vec<Event> {
        let mut events = Vec::new();
        spool_drain(lock, paths, |result| {
            events.push(result.unwrap());
            Ok::<(), Infallible>(())
        })
        .unwrap();
        events
    }

    #[test]
    fn a_sent_event_is_spooled_and_wakes_a_running_engine() {
        let dir = tempfile::tempdir().unwrap();
        let paths = paths_in(dir.path());
        let (mut lock, wakeups) = engine(&paths);

        let sent = send_patiently(&paths, &[event(1)]).unwrap();

        assert_eq!(sent, Wake::Woken);
        wakeups.recv_timeout(PATIENT).unwrap();
        assert_eq!(spooled(&mut lock, &paths), vec![event(1)]);
    }

    #[test]
    fn a_hook_send_succeeds_and_wakes_a_running_engine_even_when_it_answers_too_late() {
        let dir = tempfile::tempdir().unwrap();
        let paths = paths_in(dir.path());
        let (mut lock, wakeups) = engine(&paths);

        // A loaded machine can miss the hook's few milliseconds, so either answer is right.
        send(&paths, &event(1), SEND_DEADLINE).unwrap();

        wakeups.recv_timeout(PATIENT).unwrap();
        assert_eq!(spooled(&mut lock, &paths), vec![event(1)]);
    }

    #[test]
    fn several_events_are_spooled_in_order_with_one_wake_up() {
        let dir = tempfile::tempdir().unwrap();
        let paths = paths_in(dir.path());
        let (mut lock, wakeups) = engine(&paths);

        let sent = send_patiently(&paths, &[event(1), event(2), event(3)]).unwrap();

        assert_eq!(sent, Wake::Woken);
        wakeups.recv_timeout(PATIENT).unwrap();
        assert_eq!(spooled(&mut lock, &paths), vec![event(1), event(2), event(3)]);
    }

    #[test]
    fn without_an_engine_the_event_is_spooled_in_a_new_state_directory() {
        let dir = tempfile::tempdir().unwrap();
        let paths = paths_in(dir.path());

        let sent = send(&paths, &event(1), SEND_DEADLINE).unwrap();

        assert_eq!(sent, Wake::NoAnswer);
        let mut lock = EngineLock::try_acquire(&paths).unwrap().unwrap();
        assert_eq!(spooled(&mut lock, &paths), vec![event(1)]);
    }

    #[test]
    fn a_socket_left_by_a_crashed_engine_gets_no_answer_and_costs_no_wait() {
        let dir = tempfile::tempdir().unwrap();
        let paths = paths_in(dir.path());
        paths.create_state_dir().unwrap();
        drop(UnixListener::bind(paths.socket()).unwrap());

        let start = Instant::now();
        let sent = send(&paths, &event(1), SEND_DEADLINE).unwrap();
        let elapsed = start.elapsed();

        assert_eq!(sent, Wake::NoAnswer);
        assert!(elapsed < Duration::from_millis(500), "send took {elapsed:?}");
    }

    #[test]
    fn send_keeps_to_its_deadline_when_a_drain_holds_the_spool() {
        let dir = tempfile::tempdir().unwrap();
        let paths = paths_in(dir.path());
        paths.create_state_dir().unwrap();
        let stuck_drain = fs::File::create(paths.spool()).unwrap();
        stuck_drain.lock().unwrap();

        let start = Instant::now();
        let result = send(&paths, &event(1), SEND_DEADLINE);
        let elapsed = start.elapsed();

        assert!(matches!(result, Err(IpcError::SpoolBusy { .. })));
        assert!(elapsed < Duration::from_millis(500), "send took {elapsed:?}");
    }

    #[test]
    fn listening_is_false_when_nothing_is_bound_and_true_when_the_engine_is() {
        let dir = tempfile::tempdir().unwrap();
        let paths = paths_in(dir.path());
        paths.create_state_dir().unwrap();

        assert!(!listening(&paths.socket(), Duration::from_millis(50)));

        let (_lock, _wakeups) = engine(&paths);
        assert!(listening(&paths.socket(), Duration::from_millis(50)));
    }

    #[test]
    fn wake_ups_that_arrive_before_the_engine_takes_one_merge_into_it() {
        let dir = tempfile::tempdir().unwrap();
        let paths = paths_in(dir.path());
        let (_lock, wakeups) = engine(&paths);

        for _ in 0..10 {
            drop(UnixStream::connect(paths.socket()).unwrap());
        }

        wakeups.recv_timeout(PATIENT).unwrap();
        thread::sleep(Duration::from_millis(100));
        assert!(wakeups.try_iter().count() <= 1);
    }

    #[test]
    fn bind_replaces_a_stale_socket_and_restricts_it_to_the_user() {
        let dir = tempfile::tempdir().unwrap();
        let paths = paths_in(dir.path());
        let lock = EngineLock::try_acquire(&paths).unwrap().unwrap();
        drop(UnixListener::bind(paths.socket()).unwrap());

        let wakeups = Listener::bind(&lock, &paths).unwrap().spawn().unwrap();

        assert_eq!(send_patiently(&paths, &[event(1)]).unwrap(), Wake::Woken);
        wakeups.recv_timeout(PATIENT).unwrap();
        let mode = fs::metadata(paths.socket()).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
    }

    #[test]
    fn bind_refuses_to_remove_a_regular_file_or_a_directory() {
        let dir = tempfile::tempdir().unwrap();
        let paths = paths_in(dir.path());
        let lock = EngineLock::try_acquire(&paths).unwrap().unwrap();

        fs::write(paths.socket(), "keep me").unwrap();
        let file_result = Listener::bind(&lock, &paths);
        assert!(
            matches!(file_result, Err(IpcError::NotASocket { ref path }) if *path == paths.socket())
        );
        assert_eq!(fs::read_to_string(paths.socket()).unwrap(), "keep me");

        fs::remove_file(paths.socket()).unwrap();
        fs::create_dir(paths.socket()).unwrap();
        assert!(matches!(Listener::bind(&lock, &paths), Err(IpcError::NotASocket { .. })));
        assert!(paths.socket().is_dir());
    }

    #[test]
    fn bind_rejects_a_socket_path_too_long_for_the_platform() {
        let dir = tempfile::tempdir().unwrap();
        let paths = paths_in(&dir.path().join("d".repeat(120)));
        let lock = EngineLock::try_acquire(&paths).unwrap().unwrap();

        let error = Listener::bind(&lock, &paths).unwrap_err();

        assert!(matches!(error, IpcError::SocketPathTooLong { .. }));
        assert!(error.to_string().contains("XDG_STATE_HOME"));
        assert!(!paths.socket().exists());
    }
}
