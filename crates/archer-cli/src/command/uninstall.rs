//! `archer uninstall`: removes everything `archer init` added.

use archer_core::git::Repo;
use archer_core::install::{self, Change, Entry};

use super::init::{exclude_file_shown, settings_shown};
use crate::output::{Failure, Message, Output};

/// Arguments of `archer uninstall`.
#[derive(Debug, clap::Args)]
pub(crate) struct Args {}

pub(crate) fn run(_args: Args, out: &mut Output) -> Result<(), Failure> {
    let cwd = std::env::current_dir()
        .map_err(|error| Message(format!("could not read the current directory: {error}")))?;
    let repo = Repo::discover(&cwd)?;
    let report = install::uninstall(&repo)?;

    if out.is_json() {
        return Ok(out.json(&report)?);
    }
    if !report.entries().iter().any(|entry| matches!(entry, Entry::Change(_))) {
        out.line("Nothing to remove.")?;
    }
    for entry in report.entries() {
        match entry {
            Entry::Change(Change::Wrote { hook, .. }) => {
                out.line(format_args!("Removed the {} hook.", hook.name()))?;
            }
            Entry::Change(Change::Moved { hook }) => {
                out.line(format_args!("Restored your own {} hook.", hook.name()))?;
            }
            Entry::Change(Change::ClaudeHooks { worktree, .. }) => {
                out.line(format_args!(
                    "Removed Archer's hooks from {}.",
                    settings_shown(worktree, &repo)
                ))?;
            }
            Entry::Change(Change::Excluded { line, .. }) => {
                out.line(format_args!(
                    "Removed {} from {}.",
                    line.as_str(),
                    exclude_file_shown(&repo)
                ))?;
            }
            Entry::Notice(notice) => out.line(notice)?,
        }
    }
    Ok(())
}
