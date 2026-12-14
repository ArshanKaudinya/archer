//! Changing a file of the user's faithfully: through a new file renamed over it, keeping its
//! permission bits, and only while it still holds what Archer read, so that a write by
//! another program at the same moment is never lost.

use std::fs::{self, File, OpenOptions, Permissions};
use std::io::{self, Read, Write};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};

use super::manifest::STAGED_PREFIX;
use super::{Created, Deleted, InstallError, hook};

/// Far larger than any file of the user's that Archer edits, so that reading or writing one
/// never costs much.
pub(super) const MAX_BYTES: usize = 1 << 20;

/// The owner's write bit of a file's mode.
const OWNER_WRITE: u32 = 0o200;

/// The permission bits of a file's mode, without its type.
pub(super) const MODE_BITS: u32 = 0o7777;

/// How often a file may change under Archer while it changes it before Archer gives up.
/// Each time means another program wrote it meanwhile, so this is never reached in practice.
pub(super) const ATTEMPTS: usize = 10;

/// A file of the user's that Archer edits, as read: the settings, or the instructions.
pub(super) struct TextFile {
    pub(super) text: String,
    /// Its permission bits, which a replacement keeps.
    pub(super) mode: u32,
    hard_links: u64,
}

/// Why a new file renamed over a [`TextFile`] would not be faithful to it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub(super) enum Unfaithful {
    #[error("it is read-only")]
    ReadOnly,
    #[error("it has other hard links, which a replacement would not keep")]
    HardLinked,
}

impl TextFile {
    pub(super) fn new(text: String, metadata: &fs::Metadata) -> Self {
        Self { text, mode: metadata.permissions().mode() & MODE_BITS, hard_links: metadata.nlink() }
    }

    /// Whether a new file renamed over this one would be faithful to it: one the user may
    /// write, and that no other name shares.
    pub(super) fn replaceable(&self) -> Result<(), Unfaithful> {
        if self.mode & OWNER_WRITE == 0 {
            Err(Unfaithful::ReadOnly)
        } else if self.hard_links > 1 {
            Err(Unfaithful::HardLinked)
        } else {
            Ok(())
        }
    }
}

/// The content of the file at `path`, or `None` when it is over [`MAX_BYTES`].
pub(super) fn read_capped(path: &Path) -> Result<Option<Vec<u8>>, InstallError> {
    let mut content = Vec::new();
    File::open(path)
        .and_then(|file| file.take(MAX_BYTES as u64 + 1).read_to_end(&mut content))
        .map_err(|source| InstallError::Io { action: "read", path: path.to_owned(), source })?;
    Ok((content.len() <= MAX_BYTES).then_some(content))
}

/// Whether a write happened, or another program changed the file first and nothing was
/// written.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Written {
    Done,
    Raced,
}

/// Replaces the file at `path` with `content`, keeping its permission bits `mode`, through
/// a new file renamed over it, so that a reader sees the old file or the new one. Nothing
/// is written if the file no longer holds `expected`.
pub(super) fn replace(
    staging: &Path,
    path: &Path,
    expected: &[u8],
    content: &[u8],
    mode: u32,
) -> Result<Written, InstallError> {
    let io_error = |source| InstallError::Io { action: "write", path: path.to_owned(), source };
    let temporary = write_temporary(staging, path, content, Some(mode)).map_err(io_error)?;
    let unchanged = holds(path, expected);
    if !matches!(unchanged, Ok(true)) {
        let _ = fs::remove_file(&temporary);
        return unchanged.map(|_| Written::Raced);
    }
    fs::rename(&temporary, path).map_err(|source| {
        // The new file is Archer's own and useless now; one left behind is inert.
        let _ = fs::remove_file(&temporary);
        io_error(source)
    })?;
    Ok(Written::Done)
}

/// Creates the file at `path` holding `content`, never replacing one that appeared.
pub(super) fn create(staging: &Path, path: &Path, content: &[u8]) -> Result<Written, InstallError> {
    let io_error = |source| InstallError::Io { action: "create", path: path.to_owned(), source };
    let temporary = write_temporary(staging, path, content, None).map_err(io_error)?;
    let moved = hook::move_without_replacing(&temporary, path);
    if moved.is_err() {
        let _ = fs::remove_file(&temporary);
    }
    match moved {
        Ok(()) => Ok(Written::Done),
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => Ok(Written::Raced),
        Err(source) => Err(io_error(source)),
    }
}

/// Removes the file at `path` if it still holds `expected`.
pub(super) fn remove_unchanged(path: &Path, expected: &[u8]) -> Result<Written, InstallError> {
    if !holds(path, expected)? {
        return Ok(Written::Raced);
    }
    fs::remove_file(path).map_err(|source| InstallError::Io {
        action: "remove",
        path: path.to_owned(),
        source,
    })?;
    Ok(Written::Done)
}

/// Whether the file at `path` exists and holds exactly `expected`.
fn holds(path: &Path, expected: &[u8]) -> Result<bool, InstallError> {
    let mut current = Vec::new();
    let read = File::open(path)
        .and_then(|file| file.take(expected.len() as u64 + 1).read_to_end(&mut current));
    match read {
        Ok(_) => Ok(current == expected),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(source) => Err(InstallError::Io { action: "read", path: path.to_owned(), source }),
    }
}

/// Once the file Archer created in `dir` is deleted, removes `dir` too if Archer created it
/// and it is empty, and says what was deleted.
pub(super) fn remove_dir_if_created(created: Created, dir: &Path) -> Result<Deleted, InstallError> {
    if created == Created::FileAndDirectory && remove_empty_dir(dir)? {
        return Ok(Deleted::FileAndDirectory);
    }
    Ok(Deleted::File)
}

/// Removes `dir` if it is empty, and says whether it removed it.
pub(super) fn remove_empty_dir(dir: &Path) -> Result<bool, InstallError> {
    match fs::remove_dir(dir) {
        Ok(()) => Ok(true),
        Err(error)
            if matches!(
                error.kind(),
                io::ErrorKind::NotFound | io::ErrorKind::DirectoryNotEmpty
            ) =>
        {
            Ok(false)
        }
        Err(source) => {
            Err(InstallError::Io { action: "remove the directory", path: dir.to_owned(), source })
        }
    }
}

/// How many names a new file may try before Archer gives up on finding a free one.
const MAX_NAMES: u32 = 100;

/// Writes `content`, with the permission bits `mode` if given and otherwise those any new
/// file gets, to a new file that Archer then moves to `target`, and gives its path. The file
/// is in `staging`, where git never shows it, unless `staging` is on another file system
/// than `target`, which a move cannot cross: then it is beside `target`, where a run stopped
/// before the move leaves it in sight. Its name is one no file had: a name that is taken is
/// passed over, never reused.
fn write_temporary(
    staging: &Path,
    target: &Path,
    content: &[u8],
    mode: Option<u32>,
) -> io::Result<PathBuf> {
    let beside = target.parent().ok_or_else(|| io::Error::from(io::ErrorKind::InvalidInput))?;
    let same_device = match (fs::metadata(staging), fs::metadata(beside)) {
        (Ok(staging), Ok(beside)) => staging.dev() == beside.dev(),
        _ => false,
    };
    let process = std::process::id();
    for attempt in 0..MAX_NAMES {
        let path = if same_device {
            staging.join(format!("{STAGED_PREFIX}{process}.{attempt}"))
        } else {
            let mut name = target.as_os_str().to_owned();
            name.push(format!(".archer-new.{process}.{attempt}"));
            PathBuf::from(name)
        };
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        if mode.is_some() {
            options.mode(0o600);
        }
        let mut file = match options.open(&path) {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(error),
        };
        let written = file
            .write_all(content)
            .and_then(|()| {
                mode.map_or(Ok(()), |mode| file.set_permissions(Permissions::from_mode(mode)))
            })
            .and_then(|()| file.sync_all());
        return match written {
            Ok(()) => Ok(path),
            Err(error) => {
                let _ = fs::remove_file(&path);
                Err(error)
            }
        };
    }
    Err(io::Error::new(io::ErrorKind::AlreadyExists, "every name Archer tried is taken"))
}

pub(super) fn kept_changing(path: &Path) -> InstallError {
    InstallError::Io {
        action: "change",
        path: path.to_owned(),
        source: io::Error::other("it kept changing while Archer changed it; try again"),
    }
}

#[cfg(test)]
mod tests {
    use std::fs;

    use tempfile::TempDir;

    use super::{Written, replace};
    use crate::install::manifest::STAGED_PREFIX;

    #[test]
    fn a_file_another_program_changed_meanwhile_is_not_replaced() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("settings.local.json");
        fs::write(&path, "{\"theirs\": 1}").unwrap();

        let written = replace(dir.path(), &path, b"{}", b"{\"hooks\": {}}", 0o644).unwrap();

        assert_eq!(written, Written::Raced);
        assert_eq!(fs::read_to_string(&path).unwrap(), "{\"theirs\": 1}");
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1, "a temporary file was left");
    }

    #[test]
    fn a_new_file_is_written_in_the_staging_folder_under_a_name_no_file_has() {
        let dir = TempDir::new().unwrap();
        let staging = dir.path().join("staging");
        fs::create_dir(&staging).unwrap();
        let taken = staging.join(format!("{STAGED_PREFIX}{}.0", std::process::id()));
        fs::write(&taken, "someone's").unwrap();
        let path = dir.path().join("settings.local.json");
        fs::write(&path, "{}").unwrap();

        assert_eq!(replace(&staging, &path, b"{}", b"{\"a\": 1}", 0o644).unwrap(), Written::Done);

        assert_eq!(fs::read_to_string(&path).unwrap(), "{\"a\": 1}");
        assert_eq!(fs::read_to_string(&taken).unwrap(), "someone's");
        assert_eq!(fs::read_dir(&staging).unwrap().count(), 1);
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 2);
    }
}
