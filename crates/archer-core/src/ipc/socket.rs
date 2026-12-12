use std::fs::{self, Permissions};
use std::io::{self, Read, Write};
use std::os::unix::fs::{FileTypeExt, PermissionsExt};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, SyncSender};
use std::thread;
use std::time::{Duration, Instant};

use super::{Deadline, EngineLock, IpcError, PRIVATE_FILE_MODE, decode, spool_append};
use crate::event::{Event, MAX_LINE_BYTES};
use crate::paths::Paths;

/// The whole time a hook gives [`send`], leaving 10 ms of its 50 ms budget for starting and
/// exiting.
pub const SEND_DEADLINE: Duration = Duration::from_millis(40);

/// The part of [`send`]'s deadline kept for the spool, so a drain that holds the spool's
/// lock for a moment does not cost the event.
const SPOOL_RESERVE: Duration = Duration::from_millis(10);

/// How many received events may wait for the engine. When they all wait, the accept thread
/// waits too, and new clients spool instead of using up file descriptors.
const INCOMING_CAPACITY: usize = 32;

/// How long the engine gives one client to send its line. The engine reads one client at a
/// time, so this bounds how long a stuck client can hold up the others.
const RECEIVE_DEADLINE: Duration = Duration::from_secs(1);

/// Accept errors such as running out of file descriptors persist for a while, so retrying
/// at once would spin.
const ACCEPT_RETRY_DELAY: Duration = Duration::from_millis(100);

const ACK: &[u8] = b"ok\n";

/// The size of `sockaddr_un.sun_path`, which also holds a terminating NUL.
#[cfg(target_os = "linux")]
const SUN_PATH_BYTES: usize = 108;
#[cfg(not(target_os = "linux"))]
const SUN_PATH_BYTES: usize = 104;

/// Where an event ended up.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Sent {
    /// The engine acknowledged it: its job is committed.
    Engine,
    /// It was appended to the spool, for the engine's next drain.
    Spooled,
}

/// The engine's socket, bound and not yet accepting.
#[derive(Debug)]
pub struct Listener {
    socket: UnixListener,
    path: PathBuf,
}

/// An event received on the socket, whose sender is waiting for [`Incoming::ack`].
#[derive(Debug)]
pub struct Incoming {
    /// The event the client sent.
    pub event: Event,
    stream: UnixStream,
}

impl Listener {
    /// Binds the engine socket with mode `0600`, first removing a stale socket left by an
    /// engine that crashed. Only the holder of the engine lock may do this.
    ///
    /// # Errors
    ///
    /// [`IpcError::SocketPathTooLong`] when the path does not fit in a socket address,
    /// [`IpcError::NotASocket`] when something other than a socket is at the path, and
    /// [`IpcError::Bind`] when the socket cannot be removed, created or restricted.
    pub fn bind(_lock: &EngineLock, paths: &Paths) -> Result<Self, IpcError> {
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

    /// Accepts connections on a thread of its own and passes each event received to the
    /// returned channel, which holds at most 32 events. The thread ends at the first event
    /// after the receiver is dropped.
    ///
    /// # Errors
    ///
    /// [`IpcError::Spawn`] when the thread cannot be started.
    pub fn spawn(self) -> Result<Receiver<Incoming>, IpcError> {
        let Self { socket, path } = self;
        let (sender, receiver) = mpsc::sync_channel(INCOMING_CAPACITY);
        thread::Builder::new()
            .name("archer-ipc".to_owned())
            .spawn(move || accept_loop(&socket, &sender))
            .map_err(|source| IpcError::Spawn { path, source })?;
        Ok(receiver)
    }
}

impl Incoming {
    /// Tells the sender that the event is safe, so it does not spool it. Call this only
    /// after the event's job is committed.
    pub fn ack(mut self) {
        // A sender that is gone has already spooled the event, so a failed write needs no
        // handling.
        let _ = self.stream.write_all(ACK);
    }
}

/// Sends `event` to the engine and waits for its acknowledgement. On any failure, or when
/// only 10 ms of `deadline` are left, the event is appended to the spool instead, with
/// whatever time is left. The whole call returns within about `deadline`.
///
/// A connection attempt that is still waiting at the deadline is left to finish on a thread
/// of its own, which ends with the process at the latest.
///
/// # Errors
///
/// [`IpcError::StateDir`], [`IpcError::SpoolAppend`] or [`IpcError::SpoolBusy`] when the
/// engine did not take the event and it could not be spooled either.
pub fn send(paths: &Paths, event: &Event, deadline: Duration) -> Result<Sent, IpcError> {
    let start = Instant::now();
    let engine_deadline = Deadline::after(deadline.saturating_sub(SPOOL_RESERVE));
    if deliver(&paths.socket(), event, &engine_deadline).is_ok_and(|acked| acked) {
        return Ok(Sent::Engine);
    }
    paths.create_state_dir()?;
    spool_append(&paths.spool(), event, deadline.saturating_sub(start.elapsed()))?;
    Ok(Sent::Spooled)
}

/// Returns whether the engine acknowledged the event.
fn deliver(socket: &Path, event: &Event, deadline: &Deadline) -> io::Result<bool> {
    let mut line = event.to_line().into_bytes();
    line.push(b'\n');
    let mut stream = connect(socket, deadline)?;
    write_all(&mut stream, &line, deadline)?;
    Ok(read_line(&mut stream, ACK.len(), deadline)? == ACK)
}

/// On Linux, `connect` sleeps with no timeout while the engine's backlog is full, so it
/// runs on a thread of its own that the caller stops waiting for at the deadline.
fn connect(socket: &Path, deadline: &Deadline) -> io::Result<UnixStream> {
    let (sender, receiver) = mpsc::sync_channel(1);
    let socket = socket.to_path_buf();
    thread::Builder::new().name("archer-connect".to_owned()).spawn(move || {
        let _ = sender.send(UnixStream::connect(socket));
    })?;
    receiver.recv_timeout(deadline.remaining()?).map_err(|_| io::ErrorKind::TimedOut)?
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

fn accept_loop(socket: &UnixListener, sender: &SyncSender<Incoming>) {
    for connection in socket.incoming() {
        match connection {
            Ok(stream) => {
                if let Some(incoming) = receive(stream)
                    && sender.send(incoming).is_err()
                {
                    return;
                }
            }
            Err(_) => thread::sleep(ACCEPT_RETRY_DELAY),
        }
    }
}

/// Reads one event from a client. A client that sends nothing, or stalls, is dropped; one
/// that sends something else gets an `error` reply. Either way it spools its event.
fn receive(mut stream: UnixStream) -> Option<Incoming> {
    let deadline = Deadline::after(RECEIVE_DEADLINE);
    let mut line = read_line(&mut stream, MAX_LINE_BYTES + 1, &deadline).ok()?;
    if line.is_empty() {
        return None;
    }
    if line.last() == Some(&b'\n') {
        line.pop();
    }
    // Replies are a few bytes, so this only guards against a broken peer.
    let _ = stream.set_write_timeout(Some(RECEIVE_DEADLINE));
    match decode(&line) {
        Ok(event) => Some(Incoming { event, stream }),
        Err(error) => {
            let reply = format!("error {}\n", escape_controls(&error.to_string()));
            let _ = stream.write_all(reply.as_bytes());
            None
        }
    }
}

fn write_all(stream: &mut UnixStream, mut bytes: &[u8], deadline: &Deadline) -> io::Result<()> {
    while !bytes.is_empty() {
        stream.set_write_timeout(Some(deadline.remaining()?))?;
        match stream.write(bytes) {
            Ok(0) => return Err(io::ErrorKind::WriteZero.into()),
            Ok(written) => bytes = &bytes[written..],
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(error) => return Err(error),
        }
    }
    Ok(())
}

/// Reads up to and including the first `\n`, stopping early at `limit` bytes or the end of
/// the stream. Anything after the `\n` is discarded: each connection carries one line.
fn read_line(stream: &mut UnixStream, limit: usize, deadline: &Deadline) -> io::Result<Vec<u8>> {
    let mut buffer = vec![0; limit];
    let mut filled = 0;
    while filled < limit {
        stream.set_read_timeout(Some(deadline.remaining()?))?;
        let read = match stream.read(&mut buffer[filled..]) {
            Ok(0) => break,
            Ok(read) => read,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(error) => return Err(error),
        };
        if let Some(newline) = buffer[filled..filled + read].iter().position(|&byte| byte == b'\n')
        {
            filled += newline + 1;
            break;
        }
        filled += read;
    }
    buffer.truncate(filled);
    Ok(buffer)
}

/// The reply is one line, so the error text, which quotes the client, must not break it.
fn escape_controls(text: &str) -> String {
    let mut escaped = String::with_capacity(text.len());
    for character in text.chars() {
        if character.is_control() {
            escaped.extend(character.escape_default());
        } else {
            escaped.push(character);
        }
    }
    escaped
}

#[cfg(test)]
mod tests {
    use std::ffi::OsString;
    use std::fs;
    use std::io::{BufRead, BufReader, Read, Write};
    use std::os::unix::fs::PermissionsExt;
    use std::os::unix::net::{UnixListener, UnixStream};
    use std::path::{Path, PathBuf};
    use std::sync::mpsc::Receiver;
    use std::thread;
    use std::time::{Duration, Instant};

    use super::{Incoming, Listener, SEND_DEADLINE, Sent, send};
    use crate::event::{Event, EventKind, MAX_LINE_BYTES};
    use crate::ipc::spool_drain;
    use crate::ipc::{EngineLock, IpcError};
    use crate::paths::Paths;
    use crate::time::Timestamp;
    use std::convert::Infallible;

    const PATIENT: Duration = Duration::from_secs(5);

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

    fn engine(paths: &Paths) -> (EngineLock, Receiver<Incoming>) {
        let lock = EngineLock::try_acquire(paths).unwrap().unwrap();
        let receiver = Listener::bind(&lock, paths).unwrap().spawn().unwrap();
        (lock, receiver)
    }

    fn ack_one(receiver: Receiver<Incoming>) -> thread::JoinHandle<(Event, Receiver<Incoming>)> {
        thread::spawn(move || {
            let incoming = receiver.recv().unwrap();
            let event = incoming.event.clone();
            incoming.ack();
            (event, receiver)
        })
    }

    fn reply_to(socket: &Path, request: &[u8]) -> String {
        let mut stream = UnixStream::connect(socket).unwrap();
        stream.write_all(request).unwrap();
        let mut reply = String::new();
        stream.read_to_string(&mut reply).unwrap();
        reply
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
    fn an_acknowledged_event_reaches_the_engine_unchanged_and_is_not_spooled() {
        let dir = tempfile::tempdir().unwrap();
        let paths = paths_in(dir.path());
        let (_lock, receiver) = engine(&paths);
        let engine = ack_one(receiver);

        let sent = send(&paths, &event(1), PATIENT).unwrap();

        assert_eq!(sent, Sent::Engine);
        assert_eq!(engine.join().unwrap().0, event(1));
        assert!(!paths.spool().exists());
    }

    #[test]
    fn without_an_engine_the_event_is_spooled_in_a_new_state_directory() {
        let dir = tempfile::tempdir().unwrap();
        let paths = paths_in(dir.path());

        let sent = send(&paths, &event(1), SEND_DEADLINE).unwrap();

        assert_eq!(sent, Sent::Spooled);
        let mut lock = EngineLock::try_acquire(&paths).unwrap().unwrap();
        assert_eq!(spooled(&mut lock, &paths), vec![event(1)]);
    }

    #[test]
    fn an_engine_that_never_acknowledges_gets_the_event_spooled_within_the_deadline() {
        let dir = tempfile::tempdir().unwrap();
        let paths = paths_in(dir.path());
        let (mut lock, receiver) = engine(&paths);

        let start = Instant::now();
        let sent = send(&paths, &event(1), SEND_DEADLINE).unwrap();
        let elapsed = start.elapsed();

        assert_eq!(sent, Sent::Spooled);
        assert!(elapsed < Duration::from_millis(500), "send took {elapsed:?}");
        assert_eq!(spooled(&mut lock, &paths), vec![event(1)]);
        assert_eq!(receiver.recv().unwrap().event, event(1));
    }

    #[test]
    fn an_error_reply_gets_the_event_spooled() {
        let dir = tempfile::tempdir().unwrap();
        let paths = paths_in(dir.path());
        paths.create_state_dir().unwrap();
        let socket = UnixListener::bind(paths.socket()).unwrap();
        let fake_engine = thread::spawn(move || {
            let (stream, _) = socket.accept().unwrap();
            BufReader::new(&stream).read_line(&mut String::new()).unwrap();
            (&stream).write_all(b"error invalid event: nope\n").unwrap();
        });

        let sent = send(&paths, &event(1), PATIENT).unwrap();

        fake_engine.join().unwrap();
        assert_eq!(sent, Sent::Spooled);
        let mut lock = EngineLock::try_acquire(&paths).unwrap().unwrap();
        assert_eq!(spooled(&mut lock, &paths), vec![event(1)]);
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
    fn an_engine_whose_receiver_is_gone_gets_the_event_spooled() {
        let dir = tempfile::tempdir().unwrap();
        let paths = paths_in(dir.path());
        let (_lock, receiver) = engine(&paths);
        drop(receiver);

        let sent = send(&paths, &event(1), PATIENT).unwrap();

        assert_eq!(sent, Sent::Spooled);
    }

    #[test]
    fn bind_replaces_a_stale_socket_and_restricts_it_to_the_user() {
        let dir = tempfile::tempdir().unwrap();
        let paths = paths_in(dir.path());
        let lock = EngineLock::try_acquire(&paths).unwrap().unwrap();
        drop(UnixListener::bind(paths.socket()).unwrap());

        let receiver = Listener::bind(&lock, &paths).unwrap().spawn().unwrap();
        let engine = ack_one(receiver);

        assert_eq!(send(&paths, &event(1), PATIENT).unwrap(), Sent::Engine);
        engine.join().unwrap();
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

    #[test]
    fn a_malformed_line_gets_one_escaped_error_line() {
        let dir = tempfile::tempdir().unwrap();
        let paths = paths_in(dir.path());
        let (_lock, receiver) = engine(&paths);

        let garbage = reply_to(&paths.socket(), b"not json\n");
        let hostile = reply_to(&paths.socket(), b"\"\x1b[31m\\n\\u0007\"\n");
        let not_utf8 = reply_to(&paths.socket(), b"\xff\xfe\n");

        for reply in [garbage, hostile, not_utf8] {
            assert!(reply.starts_with("error "), "{reply:?}");
            assert!(reply.ends_with('\n'), "{reply:?}");
            assert_eq!(reply.matches('\n').count(), 1, "{reply:?}");
            assert!(!reply.trim_end().chars().any(char::is_control), "{reply:?}");
        }
        assert!(receiver.try_recv().is_err());
    }

    #[test]
    fn the_listener_survives_hostile_clients_and_serves_the_next_one() {
        let dir = tempfile::tempdir().unwrap();
        let paths = paths_in(dir.path());
        let (_lock, receiver) = engine(&paths);
        let socket = paths.socket();

        drop(UnixStream::connect(&socket).unwrap());
        let mut overlong = UnixStream::connect(&socket).unwrap();
        let overlong_writer = thread::spawn(move || {
            let _ = overlong.write_all(&vec![b'a'; MAX_LINE_BYTES + 100]);
        });
        let mut stalled = UnixStream::connect(&socket).unwrap();
        stalled.write_all(br#"{"v":1"#).unwrap();
        let mut trickler = UnixStream::connect(&socket).unwrap();
        let trickle_writer = thread::spawn(move || {
            let start = Instant::now();
            while start.elapsed() < PATIENT && trickler.write_all(b" ").is_ok() {
                thread::sleep(Duration::from_millis(50));
            }
        });
        let engine = ack_one(receiver);

        let sent = send(&paths, &event(1), PATIENT).unwrap();

        assert_eq!(sent, Sent::Engine);
        let (arrived, receiver) = engine.join().unwrap();
        assert_eq!(arrived, event(1));
        assert!(receiver.try_recv().is_err());
        overlong_writer.join().unwrap();
        trickle_writer.join().unwrap();
        drop(stalled);
    }
}
