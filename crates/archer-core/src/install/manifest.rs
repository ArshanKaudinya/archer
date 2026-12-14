//! The record of every change `archer init` made, which `archer uninstall` reads, and the
//! lock that lets one of them at a time use it.

use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use super::{Change, ContentHash, InstallError};
use crate::paths;

const VERSION: u8 = 1;

/// How a new file Archer writes in its folder before moving it into place is named, after
/// which comes what makes the name its own.
pub(super) const STAGED_PREFIX: &str = "new.";

/// Far more than any real manifest, so that reading one never costs much.
const MAX_BYTES: u64 = 1 << 20;

/// How often taking the lock may find its file removed by the holder before giving up.
/// Each time means another run finished meanwhile, so this is never reached in practice.
const LOCK_ATTEMPTS: usize = 100;

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Stored {
    v: u8,
    changes: Vec<Change>,
}

/// The manifest, read while holding an exclusive lock that is released when this is
/// dropped. Every change to it is saved at once.
#[derive(Debug)]
pub(super) struct Manifest {
    path: PathBuf,
    lock_path: PathBuf,
    _lock: File,
    changes: Vec<Change>,
}

impl Manifest {
    /// Takes the install lock of the repository whose git directory is `git_dir`, waiting
    /// for another run to finish, and then reads its manifest. A missing one has no changes.
    ///
    /// # Errors
    ///
    /// [`InstallError::BadManifest`] when it is not a regular file, is too large, or does not
    /// parse, and [`InstallError::Io`] when it cannot be read or the lock cannot be taken.
    pub(super) fn open(git_dir: &Path) -> Result<Self, InstallError> {
        let lock_path = paths::install_lock(git_dir);
        let lock = lock(&lock_path)?;
        let path = paths::install_manifest(git_dir);
        let changes = load(&path)?;
        Ok(Self { path, lock_path, _lock: lock, changes })
    }

    pub(super) fn changes(&self) -> &[Change] {
        &self.changes
    }

    /// Adds `change` and saves.
    pub(super) fn record(&mut self, change: Change) -> Result<(), InstallError> {
        self.changes.push(change);
        self.save()
    }

    /// Removes the change recorded last and saves.
    pub(super) fn forget_last(&mut self) -> Result<(), InstallError> {
        self.changes.pop();
        self.save()
    }

    /// Removes the change at `index` and saves.
    pub(super) fn remove(&mut self, index: usize) -> Result<(), InstallError> {
        self.changes.remove(index);
        self.save()
    }

    /// Records `change` in place of the change at `index`, or after the others without one,
    /// and saves.
    pub(super) fn put(&mut self, index: Option<usize>, change: Change) -> Result<(), InstallError> {
        match index {
            Some(index) => self.replace(index, change),
            None => self.record(change),
        }
    }

    /// Replaces the change at `index` with `change` and saves.
    pub(super) fn replace(&mut self, index: usize, change: Change) -> Result<(), InstallError> {
        if let Some(recorded) = self.changes.get_mut(index) {
            *recorded = change;
        }
        self.save()
    }

    /// Records `blake3` as what Archer wrote at `index`, which must be a `wrote` change, and
    /// saves.
    pub(super) fn set_hash(&mut self, index: usize, hash: ContentHash) -> Result<(), InstallError> {
        if let Some(Change::Wrote { blake3, .. }) = self.changes.get_mut(index) {
            *blake3 = hash;
        }
        self.save()
    }

    /// Releases the lock. With no changes left, the lock file and the directory go too, so
    /// nothing of Archer is left in the repository.
    pub(super) fn close(self) -> Result<(), InstallError> {
        if !self.changes.is_empty() {
            return Ok(());
        }
        let Some(dir) = self.path.parent() else {
            return Ok(());
        };
        remove_staged(dir)?;
        // Removed while held: a run waiting on it notices it is gone and takes a new one.
        remove_if_exists(&self.lock_path)?;
        match fs::remove_dir(dir) {
            Ok(()) => Ok(()),
            Err(error)
                if matches!(
                    error.kind(),
                    io::ErrorKind::NotFound | io::ErrorKind::DirectoryNotEmpty
                ) =>
            {
                Ok(())
            }
            Err(source) => Err(InstallError::Io {
                action: "remove the directory",
                path: dir.to_owned(),
                source,
            }),
        }
    }

    /// Writes the manifest to a temporary file beside it and renames that into place, so
    /// that a reader sees the old manifest or the new one, never part of either. With no
    /// changes, the manifest is removed instead.
    fn save(&self) -> Result<(), InstallError> {
        if self.changes.is_empty() {
            return remove_if_exists(&self.path);
        }
        let io_error =
            |source| InstallError::Io { action: "write", path: self.path.clone(), source };
        let mut json = serde_json::to_vec(&Stored { v: VERSION, changes: self.changes.clone() })
            .map_err(|error| io_error(io::Error::other(error)))?;
        json.push(b'\n');
        let mut temporary = self.path.clone().into_os_string();
        temporary.push(format!(".{}.tmp", std::process::id()));
        let temporary = PathBuf::from(temporary);
        let written = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .open(&temporary)
            .and_then(|mut file| file.write_all(&json).and_then(|()| file.sync_all()))
            .and_then(|()| fs::rename(&temporary, &self.path))
            .map_err(io_error);
        if written.is_err() {
            // The temporary file is Archer's own and useless now; one left behind is inert.
            let _ = fs::remove_file(&temporary);
        }
        written
    }
}

/// Removes the new files a run that was stopped left in `dir`, Archer's own folder, before
/// it could move them into place.
fn remove_staged(dir: &Path) -> Result<(), InstallError> {
    let io_error = |source| InstallError::Io { action: "read", path: dir.to_owned(), source };
    let entries = match fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(source) => return Err(io_error(source)),
    };
    for entry in entries {
        let entry = entry.map_err(io_error)?;
        if entry.file_name().to_string_lossy().starts_with(STAGED_PREFIX) {
            remove_if_exists(&entry.path())?;
        }
    }
    Ok(())
}

/// Whether the manifest at `path` records any change, read without the lock: it is only
/// ever replaced whole, so a reader sees one complete version of it.
///
/// # Errors
///
/// As for [`Manifest::open`], when it cannot be read or used.
pub(super) fn records_any_change(path: &Path) -> Result<bool, InstallError> {
    Ok(!load(path)?.is_empty())
}

/// Takes the exclusive lock on the file at `path`, creating it and its directory. A holder
/// may remove the file before releasing it, so the lock only counts once the file at
/// `path` is still the one locked.
fn lock(path: &Path) -> Result<File, InstallError> {
    let io_error = |source| InstallError::Io { action: "lock", path: path.to_owned(), source };
    for _ in 0..LOCK_ATTEMPTS {
        if let Some(dir) = path.parent() {
            fs::create_dir_all(dir).map_err(|source| InstallError::Io {
                action: "create the directory",
                path: dir.to_owned(),
                source,
            })?;
        }
        let file = match OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o600)
            .open(path)
        {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
            Err(source) => return Err(io_error(source)),
        };
        file.lock().map_err(io_error)?;
        let locked = file.metadata().map_err(io_error)?;
        match fs::metadata(path) {
            Ok(current) if current.dev() == locked.dev() && current.ino() == locked.ino() => {
                return Ok(file);
            }
            Ok(_) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(source) => return Err(io_error(source)),
        }
    }
    Err(io_error(io::Error::other("another Archer kept removing it; try again")))
}

fn load(path: &Path) -> Result<Vec<Change>, InstallError> {
    let bad = |detail: String| InstallError::BadManifest { path: path.to_owned(), detail };
    let io_error = |source| InstallError::Io { action: "read", path: path.to_owned(), source };
    let metadata = match fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(source) => return Err(io_error(source)),
    };
    if !metadata.is_file() {
        return Err(bad("it is not a regular file".to_owned()));
    }
    let mut bytes = Vec::new();
    File::open(path)
        .and_then(|file| file.take(MAX_BYTES + 1).read_to_end(&mut bytes))
        .map_err(io_error)?;
    if bytes.len() as u64 > MAX_BYTES {
        return Err(bad(format!("it is over {MAX_BYTES} bytes")));
    }
    let value: serde_json::Value =
        serde_json::from_slice(&bytes).map_err(|error| bad(error.to_string()))?;
    if value.get("v") != Some(&serde_json::Value::from(VERSION)) {
        return Err(bad(format!("its version is not {VERSION}; it may come from a newer Archer")));
    }
    let stored: Stored = serde_json::from_value(value).map_err(|error| bad(error.to_string()))?;
    Ok(stored.changes)
}

fn remove_if_exists(path: &Path) -> Result<(), InstallError> {
    match fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(source) => Err(InstallError::Io { action: "remove", path: path.to_owned(), source }),
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::os::unix::fs::MetadataExt;
    use std::sync::mpsc;
    use std::thread;
    use std::time::Duration;

    use tempfile::TempDir;

    use super::lock;

    fn inode(file: &fs::File) -> u64 {
        file.metadata().unwrap().ino()
    }

    #[test]
    fn a_lock_whose_file_was_replaced_is_taken_again_on_the_new_file() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("install.lock");
        let held = lock(&path).unwrap();
        let old = inode(&held);
        let (sender, receiver) = mpsc::channel();
        let waiter = {
            let path = path.clone();
            thread::spawn(move || {
                let file = lock(&path).unwrap();
                sender.send(inode(&file)).unwrap();
                // Holds the lock until the test has checked that no one else got it.
                thread::sleep(Duration::from_millis(200));
            })
        };
        // Gives the waiter time to open the old file and block on it.
        thread::sleep(Duration::from_millis(100));

        fs::remove_file(&path).unwrap();
        let replacement = lock(&path).unwrap();
        let new = inode(&replacement);
        drop(held);
        let waited_on = receiver.recv_timeout(Duration::from_millis(100));
        drop(replacement);
        let got = receiver.recv_timeout(Duration::from_secs(5)).or(waited_on).unwrap();
        waiter.join().unwrap();

        assert_ne!(old, new);
        assert_eq!(got, new, "the waiter took a lock on the removed file");
        assert!(waited_on.is_err(), "the waiter held the lock while the replacement did");
    }
}
