//! `archer init`: sets Archer up in this repository.

use std::ffi::OsStr;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;

use archer_core::escape;
use archer_core::git::Repo;
use archer_core::install::{self, Change, Entry, Notice, WorktreeId};
use serde_json::json;

use crate::output::{Failure, Message, Output};

/// Arguments of `archer init`.
#[derive(Debug, clap::Args)]
pub(crate) struct Args {}

const NOT_ON_PATH: &str = "There is no `archer` on your PATH, so Claude Code cannot run \
                           Archer's hooks until there is. Install Archer on your PATH, or add \
                           its directory to PATH.";

pub(crate) fn run(_args: Args, out: &mut Output) -> Result<(), Failure> {
    let cwd = std::env::current_dir()
        .map_err(|error| Message(format!("could not read the current directory: {error}")))?;
    let archer = std::env::current_exe().map_err(|error| {
        Message(format!("could not find where this `archer` is installed: {error}"))
    })?;
    let repo = Repo::discover(&cwd)?;
    let report = install::init(&repo, &archer)?;
    let on_path = archer_on_path(std::env::var_os("PATH").as_deref());

    if out.is_json() {
        let mut json = serde_json::to_value(&report)
            .map_err(|error| Message(format!("could not write the report as JSON: {error}")))?;
        if let (false, Some(notices)) = (on_path, json["notices"].as_array_mut()) {
            notices.push(json!({ "kind": "archer_not_on_path" }));
        }
        return Ok(out.json(&json)?);
    }
    let entries = report.entries();
    let mut ready = false;
    for entry in entries {
        match entry {
            Entry::Change(Change::Moved { .. }) => {}
            Entry::Change(Change::Wrote { hook, .. }) => {
                ready = true;
                let moved = Entry::Change(Change::Moved { hook: *hook });
                let after = if entries.contains(&moved) {
                    " (your existing hook still runs after it)"
                } else {
                    ""
                };
                out.line(format_args!("Installed the {} hook{after}.", hook.name()))?;
            }
            Entry::Change(Change::ClaudeHooks { worktree, .. }) => {
                out.line(format_args!(
                    "Added Archer's hooks to {}.",
                    settings_shown(worktree, &repo)
                ))?;
            }
            Entry::Change(Change::Excluded { line, .. }) => {
                out.line(format_args!(
                    "Added {} to {}.",
                    line.as_str(),
                    exclude_file_shown(&repo)
                ))?;
            }
            Entry::Notice(notice) => {
                ready |= matches!(notice, Notice::Updated { .. });
                out.line(notice)?;
            }
        }
    }
    if !on_path {
        out.line(NOT_ON_PATH)?;
    }
    if ready {
        out.line("Next: run `archer` in a terminal and commit as usual.")?;
    }
    Ok(())
}

/// Whether an executable `archer` is in one of the absolute directories of `search_path`,
/// as Claude Code looks for the command its hooks run.
fn archer_on_path(search_path: Option<&OsStr>) -> bool {
    search_path.is_some_and(|search_path| {
        std::env::split_paths(search_path).filter(|dir| dir.is_absolute()).any(|dir| {
            fs::metadata(dir.join("archer"))
                .is_ok_and(|found| found.is_file() && found.permissions().mode() & 0o111 != 0)
        })
    })
}

/// The Claude Code settings file of worktree `id`: relative when it is the worktree the
/// command runs in, and otherwise named by the worktree, which may have moved.
pub(super) fn settings_shown(id: &WorktreeId, repo: &Repo) -> String {
    if WorktreeId::of(repo).is_ok_and(|current| current == *id) {
        let settings = install::claude_settings(repo.worktree());
        return shown_from(repo, &settings);
    }
    format!("{} in {id}", shown_from(repo, &install::claude_settings(Path::new(""))))
}

/// The repository's `info/exclude`.
pub(super) fn exclude_file_shown(repo: &Repo) -> String {
    shown_from(repo, &install::exclude_file(repo))
}

/// `path`, relative to `repo`'s worktree when it is inside it.
fn shown_from(repo: &Repo, path: &Path) -> String {
    let shown = path.strip_prefix(repo.worktree()).unwrap_or(path);
    escape::for_display(&shown.to_string_lossy()).into_owned()
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::os::unix::fs::PermissionsExt;

    use super::archer_on_path;

    #[test]
    fn archer_is_on_path_only_as_an_executable_file_in_an_absolute_directory() {
        let dir = std::env::temp_dir().join(format!("archer-path-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let archer = dir.join("archer");
        fs::write(&archer, "").unwrap();

        fs::set_permissions(&archer, fs::Permissions::from_mode(0o644)).unwrap();
        let not_executable = archer_on_path(Some(dir.as_os_str()));
        fs::set_permissions(&archer, fs::Permissions::from_mode(0o755)).unwrap();
        let executable = archer_on_path(Some(dir.as_os_str()));
        fs::remove_dir_all(&dir).unwrap();

        assert!(!not_executable);
        assert!(executable);
        assert!(!archer_on_path(Some("relative".as_ref())));
        assert!(!archer_on_path(None));
    }
}
