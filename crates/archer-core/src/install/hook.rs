//! The git hooks `archer init` installs, and what it finds where they go.

use std::fs::{self, File, OpenOptions, Permissions};
use std::io::{self, Read, Write};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use super::{ContentHash, InstallError, metadata_if_exists};

/// The first lines of every hook Archer writes, by which it recognises its own.
const HEADER: &str =
    "#!/bin/sh\n# Installed by `archer init`; remove it with `archer uninstall`.\n";

/// Where Archer moves a hook it found, for its own hook to run after notifying Archer.
const CHAINED_SUFFIX: &str = ".archer-chained";

const HOOK_MODE: u32 = 0o755;

/// More than any hook a person or a hook manager writes; only the start of a longer one is
/// read to recognise it.
const MAX_READ_BYTES: u64 = 64 * 1024;

/// Finds Archer by the path it was installed from, or on `PATH`, because GUI git clients
/// run hooks with a minimal one.
const FIND_ARCHER: &str = "[ -x \"$archer\" ] || archer=$(command -v archer) || archer=\n";

/// Reads git's input once, keeping trailing newlines, so both hooks get the same bytes.
const READ_INPUT: &str = "input=$(cat; echo .)\ninput=${input%.}\n";

/// A git hook Archer installs, named as git names it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Hook {
    /// Runs after each commit.
    PostCommit,
    /// Runs after `git commit --amend` and `git rebase` rewrite commits.
    PostRewrite,
}

impl Hook {
    pub(super) const ALL: [Self; 2] = [Self::PostCommit, Self::PostRewrite];

    /// The hook's file name, such as `post-commit`.
    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            Self::PostCommit => "post-commit",
            Self::PostRewrite => "post-rewrite",
        }
    }

    /// The hook's path in `hooks_dir`.
    pub(super) fn path(self, hooks_dir: &Path) -> PathBuf {
        hooks_dir.join(self.name())
    }

    /// Where Archer moves someone else's hook in `hooks_dir`.
    pub(super) fn chained_path(self, hooks_dir: &Path) -> PathBuf {
        hooks_dir.join(format!("{}{CHAINED_SUFFIX}", self.name()))
    }

    /// The line to add to this hook by hand. It names `archer` on `PATH`, because such a
    /// hook is often shared with others, and does nothing for those without Archer.
    pub(super) fn manual_line(self) -> &'static str {
        match self {
            Self::PostCommit => {
                "if command -v archer >/dev/null 2>&1; then archer notify commit; fi"
            }
            Self::PostRewrite => {
                r#"if command -v archer >/dev/null 2>&1; then archer notify rewrite "$1"; fi"#
            }
        }
    }

    /// The script for this hook. It runs the `archer` at `archer`, then, if `chains`, the
    /// user's hook Archer moved aside. That is found beside the running script by the
    /// hook's own name, so it is still found after the repository moves or a hook manager
    /// renames the script.
    pub(super) fn script(self, archer: &Path, chains: bool) -> Vec<u8> {
        let mut script = format!("{HEADER}archer=").into_bytes();
        script.extend(single_quoted(archer.as_os_str().as_bytes()));
        script.push(b'\n');
        script.extend_from_slice(FIND_ARCHER.as_bytes());
        let (notify, exec) = match (self, chains) {
            (Self::PostCommit, _) => (
                "[ -z \"$archer\" ] || \"$archer\" notify commit </dev/null\n",
                "exec \"$chained\" \"$@\"\n",
            ),
            (Self::PostRewrite, false) => {
                ("[ -z \"$archer\" ] || \"$archer\" notify rewrite \"$1\"\n", "")
            }
            (Self::PostRewrite, true) => {
                script.extend_from_slice(READ_INPUT.as_bytes());
                (
                    "[ -z \"$archer\" ] || printf '%s' \"$input\" | \"$archer\" notify rewrite \"$1\"\n",
                    "printf '%s' \"$input\" | exec \"$chained\" \"$@\"\n",
                )
            }
        };
        script.extend_from_slice(notify.as_bytes());
        if chains {
            let name = self.name();
            script.extend_from_slice(
                format!(
                    "chained=\"$(dirname -- \"$0\")/{name}{CHAINED_SUFFIX}\"\n\
                     [ -x \"$chained\" ] || exit 0\n{exec}"
                )
                .as_bytes(),
            );
        }
        script
    }
}

/// A tool that generates hooks and runs the user's own from elsewhere. Moving its hook
/// aside would break it, because it finds what to run by the hook's name.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum HookManager {
    /// husky 9 and later.
    Husky,
    /// husky 4 and earlier.
    HuskyLegacy,
    /// pre-commit.
    PreCommit,
    /// lefthook.
    Lefthook,
}

impl HookManager {
    /// Where the user adds a command to `hook`, given the hooks directory git uses.
    pub(super) fn where_to_add(self, hook_path: &Path) -> String {
        let hook = hook_path.file_name().map(|name| name.to_string_lossy()).unwrap_or_default();
        match self {
            Self::Husky => match hook_path.parent().and_then(Path::parent) {
                Some(husky) => format!("{}", husky.join(&*hook).display()),
                None => format!(".husky/{hook}"),
            },
            Self::HuskyLegacy => format!("the {hook} hook of your husky config"),
            Self::PreCommit => {
                format!("a local hook with `stages: [{hook}]` in .pre-commit-config.yaml")
            }
            Self::Lefthook => format!("the {hook} commands in your lefthook config"),
        }
    }
}

/// What installing a hook takes, as found before anything is changed.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Plan {
    /// Archer's hook is there and current, or was changed by someone, or is linked to.
    Installed,
    /// Archer's own hook is there, unchanged since Archer wrote it, but different from what
    /// it would write now: replace it.
    Refresh,
    /// No hook is there: write Archer's.
    Write,
    /// Someone else's hook is there: move it to its chained path, then write Archer's.
    Chain,
    /// A hook manager owns the hook.
    Managed(HookManager),
    /// The hook there is not an executable file, so git never runs it.
    NotRunnable,
}

/// What installing `hook` in `hooks_dir` takes. `expected` is the script Archer would
/// write, and `recorded` the hash the manifest has for Archer's hook there, if any.
///
/// # Errors
///
/// [`InstallError::ChainedHookTaken`] when someone else's hook is there and its chained
/// path is taken too, and [`InstallError::Io`] when either cannot be inspected or read.
pub(super) fn plan(
    hooks_dir: &Path,
    hook: Hook,
    expected: &[u8],
    recorded: Option<&ContentHash>,
) -> Result<Plan, InstallError> {
    if is_husky_dir(hooks_dir) {
        return Ok(Plan::Managed(HookManager::Husky));
    }
    let path = hook.path(hooks_dir);
    let Some(link_metadata) = metadata_if_exists(&path)? else {
        return Ok(Plan::Write);
    };
    let runnable = match fs::metadata(&path) {
        Ok(metadata) => metadata.is_file() && metadata.permissions().mode() & 0o111 != 0,
        Err(error) if error.kind() == io::ErrorKind::NotFound => false,
        Err(source) => return Err(InstallError::Io { action: "inspect", path, source }),
    };
    let start = if runnable { read_start(&path)? } else { Vec::new() };
    if is_archers(&start) {
        let unchanged = recorded.is_some_and(|hash| ContentHash::of(&start) == *hash);
        let stale = link_metadata.is_file() && start != expected && unchanged;
        return Ok(if stale { Plan::Refresh } else { Plan::Installed });
    }
    if !runnable {
        return Ok(Plan::NotRunnable);
    }
    if let Some(manager) = manager_of(hooks_dir, &start) {
        return Ok(Plan::Managed(manager));
    }
    let chained = hook.chained_path(hooks_dir);
    if metadata_if_exists(&chained)?.is_some() {
        return Err(InstallError::ChainedHookTaken { hook: path, chained });
    }
    Ok(Plan::Chain)
}

/// Whether `script`, a hook or its start, is one Archer wrote, by its first lines.
pub(super) fn is_archers(script: &[u8]) -> bool {
    script.starts_with(HEADER.as_bytes())
}

/// Whether `hooks_dir` is husky's own, `.husky/_`, every hook in which husky writes.
fn is_husky_dir(hooks_dir: &Path) -> bool {
    hooks_dir.file_name().is_some_and(|name| name == "_")
        && hooks_dir.parent().and_then(Path::file_name).is_some_and(|name| name == ".husky")
}

fn manager_of(hooks_dir: &Path, hook: &[u8]) -> Option<HookManager> {
    let contains =
        |needle: &str| hook.windows(needle.len()).any(|window| window == needle.as_bytes());
    if contains("/h\"") && hooks_dir.join("h").is_file() {
        Some(HookManager::Husky)
    } else if contains("husky.sh") {
        Some(HookManager::HuskyLegacy)
    } else if contains("File generated by pre-commit") {
        Some(HookManager::PreCommit)
    } else if contains("lefthook") {
        Some(HookManager::Lefthook)
    } else {
        None
    }
}

/// Up to [`MAX_READ_BYTES`] of the file at `path`, following a symbolic link.
fn read_start(path: &Path) -> Result<Vec<u8>, InstallError> {
    let mut start = Vec::new();
    File::open(path).and_then(|file| file.take(MAX_READ_BYTES).read_to_end(&mut start)).map_err(
        |source| InstallError::Io { action: "read the hook", path: path.to_owned(), source },
    )?;
    Ok(start)
}

/// Creates `path` holding `script`. It becomes executable only once whole, because git
/// skips a hook that is not executable.
///
/// # Errors
///
/// [`InstallError::Io`] when the file exists already or cannot be written.
pub(super) fn write(path: &Path, script: &[u8]) -> Result<(), InstallError> {
    let io_error =
        |action| move |source| InstallError::Io { action, path: path.to_owned(), source };
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)
        .map_err(io_error("create the hook"))?;
    let written = file
        .write_all(script)
        .and_then(|()| file.set_permissions(Permissions::from_mode(HOOK_MODE)))
        .map_err(io_error("write the hook"));
    if written.is_err() {
        // The file was created just now and holds only part of the hook, so it is Archer's
        // to remove. If that fails too, uninstall keeps it as a hook that was changed.
        let _ = fs::remove_file(path);
    }
    written
}

/// Replaces Archer's own hook at `path` with `script`, through a new file renamed over it,
/// so that git runs either the old hook or the new one, never part of either.
///
/// # Errors
///
/// [`InstallError::Io`] when the new file cannot be written or renamed into place.
pub(super) fn replace(path: &Path, script: &[u8]) -> Result<(), InstallError> {
    let mut temporary = path.as_os_str().to_owned();
    temporary.push(format!(".archer-new.{}", std::process::id()));
    let temporary = PathBuf::from(temporary);
    write(&temporary, script)?;
    fs::rename(&temporary, path).map_err(|source| {
        // The new file is Archer's own and useless now; one left behind is inert.
        let _ = fs::remove_file(&temporary);
        InstallError::Io { action: "replace the hook", path: path.to_owned(), source }
    })
}

/// Moves `from` to `to` without ever replacing a file at `to`: a hard link fails when its
/// target exists, where a rename would replace it.
///
/// # Errors
///
/// An [`io::Error`] of kind [`io::ErrorKind::AlreadyExists`] when `to` exists, or another
/// when the link or the removal fails. After a failed removal both paths name the file.
pub(super) fn move_without_replacing(from: &Path, to: &Path) -> io::Result<()> {
    fs::hard_link(from, to)?;
    fs::remove_file(from)
}

/// `bytes` as one single-quoted shell word.
pub(super) fn single_quoted(bytes: &[u8]) -> Vec<u8> {
    let mut quoted = vec![b'\''];
    for &byte in bytes {
        if byte == b'\'' {
            quoted.extend_from_slice(br"'\''");
        } else {
            quoted.push(byte);
        }
    }
    quoted.push(b'\'');
    quoted
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::io;
    use std::path::Path;
    use std::process::Command;

    use tempfile::TempDir;

    use super::{HEADER, Hook, move_without_replacing, single_quoted};

    #[test]
    fn a_hook_starts_with_the_header_and_records_where_archer_and_the_chained_hook_are() {
        let script = Hook::PostCommit.script(Path::new("/opt/archer/bin/archer"), true);
        let script = String::from_utf8(script).unwrap();

        assert!(script.starts_with(HEADER), "{script}");
        assert!(script.contains("\narcher='/opt/archer/bin/archer'\n"), "{script}");
        assert!(
            script.contains("\nchained=\"$(dirname -- \"$0\")/post-commit.archer-chained\"\n"),
            "{script}"
        );
    }

    #[test]
    fn single_quoting_survives_the_shell() {
        let hostile = "/it's here/$HOME/`id`/\"x\"/\\n/\nnext";
        let mut script = b"printf '%s' ".to_vec();
        script.extend(single_quoted(hostile.as_bytes()));

        let output = Command::new("/bin/sh")
            .arg("-c")
            .arg(String::from_utf8(script).unwrap())
            .output()
            .unwrap();

        assert!(output.status.success());
        assert_eq!(String::from_utf8(output.stdout).unwrap(), hostile);
    }

    #[test]
    fn a_move_never_replaces_a_file() {
        let dir = TempDir::new().unwrap();
        let (from, to) = (dir.path().join("from"), dir.path().join("to"));
        fs::write(&from, "moving").unwrap();
        fs::write(&to, "precious").unwrap();

        let error = move_without_replacing(&from, &to).unwrap_err();

        assert_eq!(error.kind(), io::ErrorKind::AlreadyExists);
        assert_eq!(fs::read_to_string(&from).unwrap(), "moving");
        assert_eq!(fs::read_to_string(&to).unwrap(), "precious");
    }

    #[test]
    fn a_moved_symbolic_link_stays_a_link() {
        let dir = TempDir::new().unwrap();
        let (from, to) = (dir.path().join("from"), dir.path().join("to"));
        std::os::unix::fs::symlink("../elsewhere/hook", &from).unwrap();

        move_without_replacing(&from, &to).unwrap();

        assert!(fs::symlink_metadata(&from).is_err());
        assert_eq!(fs::read_link(&to).unwrap(), Path::new("../elsewhere/hook"));
    }
}
