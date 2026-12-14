//! `archer uninstall`: removes everything `archer init` added.

use archer_core::git::Repo;
use archer_core::install::{self, Deleted, Entry, Undone};

use super::init::{exclude_file_shown, settings_shown};
use crate::output::{Envelope, Failure, Message, Output};

/// The version of what `--json` prints: the uninstall report.
const UNINSTALL_REPORT_VERSION: u32 = 1;

/// Arguments of `archer uninstall`.
#[derive(Debug, clap::Args)]
pub(crate) struct Args {}

pub(crate) fn run(_args: Args, out: &mut Output) -> Result<(), Failure> {
    let cwd = std::env::current_dir()
        .map_err(|error| Message(format!("could not read the current directory: {error}")))?;
    let repo = Repo::discover(&cwd)?;
    let report = install::uninstall(&repo)?;

    if out.is_json() {
        return Ok(out.json(&Envelope::new(UNINSTALL_REPORT_VERSION, &report))?);
    }
    if !report.entries().iter().any(|entry| matches!(entry, Entry::Change(_))) {
        out.line("Nothing to remove.")?;
    }
    for entry in report.entries() {
        match entry {
            Entry::Change(Undone::Wrote { hook }) => {
                out.line(format_args!("Removed the {} hook.", hook.name()))?;
            }
            Entry::Change(Undone::Moved { hook }) => {
                out.line(format_args!("Restored your own {} hook.", hook.name()))?;
            }
            Entry::Change(Undone::ClaudeHooks { worktree, deleted }) => {
                let settings = settings_shown(worktree, &repo);
                match deleted {
                    Deleted::Nothing => {
                        out.line(format_args!("Removed Archer's hooks from {settings}."))?;
                    }
                    Deleted::File => out.line(format_args!(
                        "Deleted {settings}, which `archer init` had created."
                    ))?,
                    Deleted::FileAndDirectory => out.line(format_args!(
                        "Deleted {settings} and the .claude folder, which `archer init` had \
                         created."
                    ))?,
                }
            }
            Entry::Change(Undone::Excluded { line, deleted }) => {
                let exclude_file = exclude_file_shown(&repo);
                match deleted {
                    Deleted::Nothing => {
                        out.line(format_args!("Removed {} from {exclude_file}.", line.as_str()))?;
                    }
                    Deleted::File => out.line(format_args!(
                        "Deleted {exclude_file}, which `archer init` had created."
                    ))?,
                    Deleted::FileAndDirectory => out.line(format_args!(
                        "Deleted {exclude_file} and the info folder, which `archer init` had \
                         created."
                    ))?,
                }
            }
            Entry::Notice(notice) => out.line(notice)?,
        }
    }
    Ok(())
}
