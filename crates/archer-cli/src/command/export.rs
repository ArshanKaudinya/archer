//! `archer export`: writes this repository's findings in a format other tools read.

mod sarif;

use std::ffi::{OsStr, OsString};
use std::fs::{self, File, OpenOptions, Permissions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process;

use archer_core::escape;
use archer_core::finding::Finding;
use archer_core::number::grouped;
use archer_core::queue;
use archer_core::time::Timestamp;
use serde::Serialize;

use super::findings::{self, StateSelection};
use super::{current_repo, open_existing_store};
use crate::output::{Envelope, Failure, Message, Output};

/// How many names a temporary file may try before giving up, should earlier ones be taken.
const TEMPORARY_NAME_ATTEMPTS: u32 = 100;

/// Arguments of `archer export`.
#[derive(Debug, clap::Args)]
pub(crate) struct Args {
    #[command(flatten)]
    format: FormatFlag,

    #[command(flatten)]
    selection: StateSelection,

    /// Write to FILE, replacing it whole, instead of to stdout.
    #[arg(long, value_name = "FILE")]
    output: Option<PathBuf>,
}

/// The format to export in. Exactly one is required.
#[derive(Debug, clap::Args)]
#[group(id = "format", required = true, multiple = false)]
struct FormatFlag {
    /// Write SARIF 2.1.0, for editors' SARIF viewers and GitHub code scanning.
    #[arg(long)]
    sarif: bool,
}

/// The version of [`Written`].
const WRITTEN_VERSION: u32 = 1;

/// What `--json` prints after writing a file.
#[derive(Serialize)]
struct Written {
    path: String,
    results: usize,
}

pub(crate) fn run(args: Args, out: &mut Output) -> Result<(), Failure> {
    // SARIF is the only format, and clap makes sure it was asked for.
    let Args { format: FormatFlag { sarif: _ }, selection, output } = args;
    let findings = load(selection, Timestamp::now())?;
    let mut document = serde_json::to_string_pretty(&sarif::log(&findings))?;

    // The document is JSON already, so `--json` without `--output` prints it unchanged.
    let Some(target) = output else {
        return Ok(out.line(document)?);
    };
    document.push('\n');
    write_replacing(&target, document.as_bytes())?;
    if out.is_json() {
        let path = target.to_string_lossy().into_owned();
        return Ok(
            out.json(&Envelope::new(WRITTEN_VERSION, Written { path, results: findings.len() }))?
        );
    }
    let noun = if findings.len() == 1 { "finding" } else { "findings" };
    let count = grouped(u64::try_from(findings.len()).unwrap_or(u64::MAX));
    Ok(out.line(format!(
        "Wrote {count} {noun} to {}",
        escape::for_display(&target.to_string_lossy())
    ))?)
}

/// The findings of the repository the current directory is in, as `archer findings` picks
/// them.
fn load(selection: StateSelection, now: Timestamp) -> Result<Vec<Finding>, Failure> {
    let repo = current_repo()?.ok_or_else(|| {
        Message(
            "this directory is not in a git repository; cd into one to export its findings"
                .to_owned(),
        )
    })?;
    let Some(store) = open_existing_store()? else {
        return Ok(Vec::new());
    };
    let Some(id) = queue::find_repo(&store, repo.common_dir())? else {
        return Ok(Vec::new());
    };
    Ok(findings::select(&store, Some(id), selection, None, now)?)
}

/// Writes `bytes` to a new file beside `target` and renames it over `target`, so a reader
/// sees the old file or the new one, never half of one. The new file keeps the permission
/// bits of the file it replaces. Refuses a `target` that is a link, a folder or anything
/// else but a regular file; `rename` replaces a link rather than follow it, so one put there
/// after the check is replaced too.
fn write_replacing(target: &Path, bytes: &[u8]) -> Result<(), Failure> {
    let shown = escape::for_display(&target.to_string_lossy()).into_owned();
    let Some(file_name) = target.file_name() else {
        return Err(Box::new(Message(format!("--output needs a file name, not {shown}"))));
    };
    let replaced = match fs::symlink_metadata(target) {
        Ok(metadata) if metadata.is_symlink() => {
            return Err(Box::new(Message(format!(
                "{shown} is a symbolic link; Archer does not write through links. Give --output \
                 the file itself, or a new name"
            ))));
        }
        Ok(metadata) if metadata.is_dir() => {
            return Err(Box::new(Message(format!(
                "{shown} is a directory; give --output a file name, such as {}",
                escape::for_display(&target.join("archer.sarif").to_string_lossy())
            ))));
        }
        Ok(metadata) if !metadata.is_file() => {
            return Err(Box::new(Message(format!(
                "{shown} is not a regular file; give --output a file name"
            ))));
        }
        Ok(metadata) => Some(metadata.permissions()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => None,
        Err(error) => {
            return Err(Box::new(Message(format!("could not check {shown}: {error}"))));
        }
    };

    let folder = match target.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent,
        _ => Path::new("."),
    };
    let (temporary, file) = create_temporary(folder, file_name)
        .map_err(|error| Message(format!("could not create a file beside {shown}: {error}")))?;
    let written = fill(file, bytes, replaced).and_then(|()| fs::rename(&temporary, target));
    if let Err(error) = written {
        // The temporary file is ours, made a moment ago, and would only be litter.
        let _ = fs::remove_file(&temporary);
        return Err(Box::new(Message(format!("could not write {shown}: {error}"))));
    }
    // The file is replaced already; syncing the folder only makes the rename outlast a
    // crash sooner, and a folder that cannot be opened for it must not undo that success.
    let _ = File::open(folder).and_then(|folder| folder.sync_all());
    Ok(())
}

/// A new, hidden file in `folder` named after `file_name`, created only if no file of that
/// name exists, so it never opens someone else's file or follows a link.
fn create_temporary(folder: &Path, file_name: &OsStr) -> io::Result<(PathBuf, File)> {
    let mut last_error = io::Error::other("no temporary name was tried");
    for attempt in 0..TEMPORARY_NAME_ATTEMPTS {
        let mut name = OsString::from(".");
        name.push(file_name);
        name.push(format!(".{}-{attempt}.tmp", process::id()));
        let path = folder.join(name);
        match OpenOptions::new().write(true).create_new(true).open(&path) {
            Ok(file) => return Ok((path, file)),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => last_error = error,
            Err(error) => return Err(error),
        }
    }
    Err(last_error)
}

fn fill(mut file: File, bytes: &[u8], permissions: Option<Permissions>) -> io::Result<()> {
    if let Some(permissions) = permissions {
        file.set_permissions(permissions)?;
    }
    file.write_all(bytes)?;
    file.sync_all()
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::os::unix::fs::PermissionsExt;
    use std::path::{Path, PathBuf};

    use super::write_replacing;

    /// Gives `folder` back its owner's read, write and search permission when dropped, so a
    /// failing test still leaves a folder its temporary directory can remove.
    struct Restore(PathBuf);

    impl Drop for Restore {
        fn drop(&mut self) {
            let _ = fs::set_permissions(&self.0, fs::Permissions::from_mode(0o700));
        }
    }

    fn restricted(folder: &Path, mode: u32) -> Restore {
        fs::set_permissions(folder, fs::Permissions::from_mode(mode)).unwrap();
        Restore(folder.to_path_buf())
    }

    #[test]
    fn a_folder_that_cannot_be_opened_to_sync_still_gets_the_file_written() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("out");
        fs::create_dir(&folder).unwrap();
        let target = folder.join("archer.sarif");
        fs::write(&target, "old\n").unwrap();
        let restore = restricted(&folder, 0o333);

        let written = write_replacing(&target, b"new\n");

        drop(restore);
        assert!(written.is_ok(), "{:?}", written.err().map(|failure| failure.to_string()));
        assert_eq!(fs::read_to_string(&target).unwrap(), "new\n");
        let left: Vec<_> =
            fs::read_dir(&folder).unwrap().map(|entry| entry.unwrap().file_name()).collect();
        assert_eq!(left, ["archer.sarif"]);
    }
}
