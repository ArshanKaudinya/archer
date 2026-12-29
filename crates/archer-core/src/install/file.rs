//! Changing a file of the user's faithfully: through a new file renamed over it, keeping its
//! permission bits, and only while it still holds what Archer read, so that a write by
//! another program at the same moment is never lost.

use std::ffi::OsStr;
use std::fs::{self, File, OpenOptions, Permissions};
use std::io::{self, Read, Write};
use std::os::fd::OwnedFd;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};

use rustix::fs::{AtFlags, Mode, OFlags};
use rustix::io::Errno;

use super::manifest::STAGED_PREFIX;
use super::{Created, Deleted, InstallError};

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

/// Opens `path`'s parent and gives the parent and the file name. A link is followed only
/// when `follow` is true, as Codex's folder may be a link to a folder of dotfiles.
fn open_parent(path: &Path, follow: bool) -> Result<(OwnedFd, &OsStr), InstallError> {
    let io_error = |source| InstallError::Io { action: "open", path: path.to_owned(), source };
    let parent =
        path.parent().filter(|parent| !parent.as_os_str().is_empty()).unwrap_or(Path::new("."));
    let name =
        path.file_name().ok_or_else(|| io_error(io::Error::from(io::ErrorKind::InvalidInput)))?;
    let mut flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC;
    if !follow {
        flags |= OFlags::NOFOLLOW;
    }
    let fd =
        rustix::fs::open(parent, flags, Mode::empty()).map_err(|errno| io_error(errno.into()))?;
    Ok((fd, name))
}

/// The regular file `name` in `parent`, never a link.
fn open_file(parent: &OwnedFd, name: &OsStr) -> Result<File, Errno> {
    let flags = OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    rustix::fs::openat(parent, name, flags, Mode::empty()).map(File::from)
}

/// The content of the file at `path`, or `None` when it is over [`MAX_BYTES`].
pub(super) fn read_capped(path: &Path) -> Result<Option<Vec<u8>>, InstallError> {
    read_capped_in(path, false)
}

/// As [`read_capped`], following a link at `path`'s parent, as Codex's folder may be one.
pub(super) fn read_capped_following(path: &Path) -> Result<Option<Vec<u8>>, InstallError> {
    read_capped_in(path, true)
}

fn read_capped_in(path: &Path, follow: bool) -> Result<Option<Vec<u8>>, InstallError> {
    let io_error = |source| InstallError::Io { action: "read", path: path.to_owned(), source };
    let (parent, name) = open_parent(path, follow)?;
    let mut content = Vec::new();
    open_file(&parent, name).map_err(|errno| io_error(errno.into())).and_then(|file| {
        file.take(MAX_BYTES as u64 + 1).read_to_end(&mut content).map_err(io_error)
    })?;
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
    replace_in(staging, path, expected, content, mode, false)
}

/// As [`replace`], following a link at `path`'s parent.
pub(super) fn replace_following(
    staging: &Path,
    path: &Path,
    expected: &[u8],
    content: &[u8],
    mode: u32,
) -> Result<Written, InstallError> {
    replace_in(staging, path, expected, content, mode, true)
}

fn replace_in(
    staging: &Path,
    path: &Path,
    expected: &[u8],
    content: &[u8],
    mode: u32,
    follow: bool,
) -> Result<Written, InstallError> {
    let io_error = |source| InstallError::Io { action: "write", path: path.to_owned(), source };
    let (parent, name) = open_parent(path, follow)?;
    let unchanged = holds_in(&parent, name, path, expected);
    if !matches!(unchanged, Ok(true)) {
        return unchanged.map(|_| Written::Raced);
    }
    let identity = identity_in(&parent, name, path)?;
    let temporary = write_temporary(staging, path, content, Some(mode)).map_err(io_error)?;
    let still = holds_in(&parent, name, path, expected)
        .and_then(|held| Ok(held && identity_in(&parent, name, path)? == identity));
    if !matches!(still, Ok(true)) {
        let _ = fs::remove_file(&temporary);
        return still.map(|_| Written::Raced);
    }
    rename_into(&temporary, &parent, name).map_err(|source| {
        // The new file is Archer's own and useless now; one left behind is inert.
        let _ = fs::remove_file(&temporary);
        io_error(source)
    })?;
    Ok(Written::Done)
}

/// Device and inode of `name` in `parent`.
fn identity_in(parent: &OwnedFd, name: &OsStr, path: &Path) -> Result<(i128, u128), InstallError> {
    let stat = rustix::fs::statat(parent, name, AtFlags::SYMLINK_NOFOLLOW).map_err(|errno| {
        InstallError::Io { action: "inspect", path: path.to_owned(), source: errno.into() }
    })?;
    Ok((i128::from(stat.st_dev), u128::from(stat.st_ino)))
}

/// Renames `temporary` over `name` in `parent`, so a parent swapped for a link is not followed.
fn rename_into(temporary: &Path, parent: &OwnedFd, name: &OsStr) -> io::Result<()> {
    let from_dir =
        temporary.parent().ok_or_else(|| io::Error::from(io::ErrorKind::InvalidInput))?;
    let from_name =
        temporary.file_name().ok_or_else(|| io::Error::from(io::ErrorKind::InvalidInput))?;
    let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    let from = rustix::fs::open(from_dir, flags, Mode::empty())?;
    rustix::fs::renameat(&from, from_name, parent, name).map_err(Into::into)
}

/// Creates the file at `path` holding `content`, never replacing one that appeared.
pub(super) fn create(staging: &Path, path: &Path, content: &[u8]) -> Result<Written, InstallError> {
    create_in(staging, path, content, false)
}

/// As [`create`], following a link at `path`'s parent.
pub(super) fn create_following(
    staging: &Path,
    path: &Path,
    content: &[u8],
) -> Result<Written, InstallError> {
    create_in(staging, path, content, true)
}

fn create_in(
    staging: &Path,
    path: &Path,
    content: &[u8],
    follow: bool,
) -> Result<Written, InstallError> {
    let io_error = |source| InstallError::Io { action: "create", path: path.to_owned(), source };
    let (parent, name) = open_parent(path, follow)?;
    let temporary = write_temporary(staging, path, content, None).map_err(io_error)?;
    let moved = link_into(&temporary, &parent, name);
    if moved.is_err() {
        let _ = fs::remove_file(&temporary);
    }
    match moved {
        Ok(()) => Ok(Written::Done),
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => Ok(Written::Raced),
        Err(source) => Err(io_error(source)),
    }
}

/// Hard-links `temporary` to `name` in `parent` without replacing, then removes `temporary`.
fn link_into(temporary: &Path, parent: &OwnedFd, name: &OsStr) -> io::Result<()> {
    let from_dir =
        temporary.parent().ok_or_else(|| io::Error::from(io::ErrorKind::InvalidInput))?;
    let from_name =
        temporary.file_name().ok_or_else(|| io::Error::from(io::ErrorKind::InvalidInput))?;
    let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    let from = rustix::fs::open(from_dir, flags, Mode::empty())?;
    rustix::fs::linkat(&from, from_name, parent, name, AtFlags::empty())?;
    rustix::fs::unlinkat(&from, from_name, AtFlags::empty()).map_err(Into::into)
}

/// Removes the file at `path` if it still holds `expected`.
pub(super) fn remove_unchanged(path: &Path, expected: &[u8]) -> Result<Written, InstallError> {
    remove_unchanged_in(path, expected, false)
}

/// As [`remove_unchanged`], following a link at `path`'s parent.
pub(super) fn remove_unchanged_following(
    path: &Path,
    expected: &[u8],
) -> Result<Written, InstallError> {
    remove_unchanged_in(path, expected, true)
}

fn remove_unchanged_in(
    path: &Path,
    expected: &[u8],
    follow: bool,
) -> Result<Written, InstallError> {
    let (parent, name) = match open_parent(path, follow) {
        Ok(opened) => opened,
        Err(InstallError::Io { source, .. }) if source.kind() == io::ErrorKind::NotFound => {
            return Ok(Written::Raced);
        }
        Err(error) => return Err(error),
    };
    if !holds_in(&parent, name, path, expected)? {
        return Ok(Written::Raced);
    }
    rustix::fs::unlinkat(&parent, name, AtFlags::empty()).map_err(|errno| InstallError::Io {
        action: "remove",
        path: path.to_owned(),
        source: errno.into(),
    })?;
    Ok(Written::Done)
}

fn holds_in(
    parent: &OwnedFd,
    name: &OsStr,
    path: &Path,
    expected: &[u8],
) -> Result<bool, InstallError> {
    let mut current = Vec::new();
    let read = open_file(parent, name)
        .map_err(io::Error::from)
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
    fn a_parent_folder_swapped_for_a_link_is_not_written_through() {
        let dir = TempDir::new().unwrap();
        let real = dir.path().join("real");
        fs::create_dir(&real).unwrap();
        let path = real.join("settings.local.json");
        fs::write(&path, "{}").unwrap();
        let linked = dir.path().join("linked");
        std::os::unix::fs::symlink(&real, &linked).unwrap();
        let through_link = linked.join("settings.local.json");

        let written = replace(dir.path(), &through_link, b"{}", b"{\"hooks\": {}}", 0o644);

        assert!(written.is_err(), "{written:?}");
        assert_eq!(fs::read_to_string(&path).unwrap(), "{}");
    }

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
