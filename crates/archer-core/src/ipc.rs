//! Getting events to the engine: the engine lock, the socket and the spool.

mod socket;
mod spool;

use std::fs::{File, OpenOptions, TryLockError};
use std::io;
use std::os::unix::fs::OpenOptionsExt;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use crate::event::{Event, EventError, MAX_LINE_BYTES};
use crate::paths::{Paths, PathsError};

pub use socket::{Incoming, Listener, SEND_DEADLINE, Sent, send};
pub use spool::{spool_append, spool_drain};

const PRIVATE_FILE_MODE: u32 = 0o600;

/// Why the engine lock, the socket or the spool could not be used.
#[derive(Debug, thiserror::Error)]
pub enum IpcError {
    /// The state directory could not be created.
    #[error(transparent)]
    StateDir(#[from] PathsError),
    /// The engine lock file could not be opened or locked.
    #[error(
        "could not open or lock the engine lock {}; check that you can write to its directory",
        path.display()
    )]
    EngineLock {
        /// The lock file.
        path: PathBuf,
        /// The underlying I/O error.
        #[source]
        source: io::Error,
    },
    /// The socket path does not fit in a Unix socket address.
    #[error(
        "the socket path {} is {length} bytes, over this system's limit of {limit}; \
         set XDG_STATE_HOME to a shorter directory",
        path.display()
    )]
    SocketPathTooLong {
        /// The socket path.
        path: PathBuf,
        /// Its length in bytes.
        length: usize,
        /// The longest path this system accepts.
        limit: usize,
    },
    /// Something other than a socket sits where the socket must be.
    #[error(
        "{} exists but is not a socket; move it aside so the engine can create its socket there",
        path.display()
    )]
    NotASocket {
        /// The socket path.
        path: PathBuf,
    },
    /// The socket could not be created, or a stale one could not be removed first.
    #[error(
        "could not create the engine socket {}; check that you can write to its directory",
        path.display()
    )]
    Bind {
        /// The socket path.
        path: PathBuf,
        /// The underlying I/O error.
        #[source]
        source: io::Error,
    },
    /// The thread that accepts connections could not be started.
    #[error(
        "could not start the thread that accepts connections on {}; \
         the system may be out of threads or memory",
        path.display()
    )]
    Spawn {
        /// The socket path.
        path: PathBuf,
        /// The underlying I/O error.
        #[source]
        source: io::Error,
    },
    /// An event could not be appended to the spool.
    #[error(
        "could not append an event to the spool {}; check that you can write to it and that \
         the disk is not full",
        path.display()
    )]
    SpoolAppend {
        /// The spool file.
        path: PathBuf,
        /// The underlying I/O error.
        #[source]
        source: io::Error,
    },
    /// A drain held the spool's lock for the whole time allowed, so the event was dropped
    /// rather than block a commit.
    #[error(
        "the spool {} stayed locked by a drain, so this event was not recorded; if the engine \
         is stopped part way through a drain, resume or restart it",
        path.display()
    )]
    SpoolBusy {
        /// The spool file.
        path: PathBuf,
    },
    /// The spool or the draining file could not be read, written, truncated or removed.
    #[error(
        "could not drain the spool through {}; check that you can read and write it",
        path.display()
    )]
    SpoolDrain {
        /// The spool or the draining file.
        path: PathBuf,
        /// The underlying I/O error.
        #[source]
        source: io::Error,
    },
}

/// Why [`spool_drain`] stopped.
#[derive(Debug, thiserror::Error)]
pub enum DrainError<E> {
    /// The spool or the draining file could not be used.
    #[error(transparent)]
    Spool(#[from] IpcError),
    /// The handler failed. The events stay in the draining file, and the next drain hands
    /// all of them over again.
    #[error(
        "could not handle a spooled event; the events stay in {} for the next drain",
        path.display()
    )]
    Handle {
        /// The draining file.
        path: PathBuf,
        /// The handler's error.
        #[source]
        source: E,
    },
}

/// Proof that this process is the one running engine: an exclusive lock on `engine.lock`,
/// released when dropped or when the process exits, even after a crash.
#[derive(Debug)]
pub struct EngineLock {
    file: File,
}

impl EngineLock {
    /// Creates the state directory, then takes the engine lock without waiting.
    /// `Ok(None)` means another engine holds it.
    ///
    /// # Errors
    ///
    /// [`IpcError::StateDir`] when the state directory cannot be created, and
    /// [`IpcError::EngineLock`] when the lock file cannot be opened or locked.
    pub fn try_acquire(paths: &Paths) -> Result<Option<Self>, IpcError> {
        paths.create_state_dir()?;
        let path = paths.engine_lock();
        let file = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(false)
            .mode(PRIVATE_FILE_MODE)
            .open(&path)
            .map_err(|source| IpcError::EngineLock { path: path.clone(), source })?;
        match file.try_lock() {
            Ok(()) => Ok(Some(Self { file })),
            Err(TryLockError::WouldBlock) => Ok(None),
            Err(TryLockError::Error(source)) => Err(IpcError::EngineLock { path, source }),
        }
    }
}

impl Drop for EngineLock {
    fn drop(&mut self) {
        // A child process spawned by any thread holds a copy of this descriptor until it
        // execs, so closing ours alone can leave the lock held. Unlocking releases it now.
        let _ = self.file.unlock();
    }
}

/// A total time limit for a sequence of steps, each of which would otherwise get the whole
/// timeout to itself.
struct Deadline {
    start: Instant,
    budget: Duration,
}

impl Deadline {
    fn after(budget: Duration) -> Self {
        Self { start: Instant::now(), budget }
    }

    fn remaining(&self) -> io::Result<Duration> {
        self.budget
            .checked_sub(self.start.elapsed())
            .filter(|remaining| !remaining.is_zero())
            .ok_or_else(|| io::ErrorKind::TimedOut.into())
    }
}

/// Decodes one line, without its `\n`, from the socket or the spool.
fn decode(line: &[u8]) -> Result<Event, EventError> {
    if line.len() > MAX_LINE_BYTES {
        return Err(EventError::TooLong { bytes: line.len() });
    }
    let text = std::str::from_utf8(line)
        .map_err(|error| EventError::Json { detail: format!("the line is not UTF-8: {error}") })?;
    Event::from_line(text)
}

#[cfg(test)]
mod tests {
    use std::ffi::OsString;
    use std::fs;
    use std::os::unix::fs::PermissionsExt;
    use std::path::Path;
    use std::process::Command;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::thread;

    use super::{EngineLock, decode};
    use crate::event::{EventError, MAX_LINE_BYTES};
    use crate::paths::Paths;

    fn paths_in(dir: &Path) -> Paths {
        let dir = OsString::from(dir);
        Paths::from_vars(move |name| matches!(name, "HOME" | "XDG_STATE_HOME").then(|| dir.clone()))
            .unwrap()
    }

    #[test]
    fn a_second_engine_cannot_take_the_lock_until_the_first_releases_it() {
        let dir = tempfile::tempdir().unwrap();
        let paths = paths_in(dir.path());

        let first = EngineLock::try_acquire(&paths).unwrap();
        assert!(first.is_some());
        assert!(EngineLock::try_acquire(&paths).unwrap().is_none());

        drop(first);
        assert!(EngineLock::try_acquire(&paths).unwrap().is_some());
    }

    #[test]
    fn dropping_the_lock_releases_it_while_other_threads_spawn_processes() {
        let dir = tempfile::tempdir().unwrap();
        let paths = paths_in(dir.path());
        let stop = AtomicBool::new(false);

        let always_reacquired = thread::scope(|scope| {
            for _ in 0..4 {
                scope.spawn(|| {
                    while !stop.load(Ordering::Relaxed) {
                        Command::new("true").status().unwrap();
                    }
                });
            }
            let always_reacquired =
                (0..2000).all(|_| EngineLock::try_acquire(&paths).unwrap().is_some());
            stop.store(true, Ordering::Relaxed);
            always_reacquired
        });

        assert!(always_reacquired);
    }

    #[test]
    fn the_lock_file_is_created_with_mode_0600_in_a_new_state_directory() {
        let dir = tempfile::tempdir().unwrap();
        let paths = paths_in(dir.path());

        let _lock = EngineLock::try_acquire(&paths).unwrap().unwrap();

        let mode = fs::metadata(paths.engine_lock()).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
    }

    #[test]
    fn decode_rejects_non_utf8_and_overlong_lines() {
        assert!(matches!(decode(b"{\"v\":1,\xff}"), Err(EventError::Json { .. })));
        assert_eq!(
            decode(&vec![b'a'; MAX_LINE_BYTES + 1]),
            Err(EventError::TooLong { bytes: MAX_LINE_BYTES + 1 })
        );
    }
}
