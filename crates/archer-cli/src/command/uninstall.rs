//! `archer uninstall`: removes everything `archer init` added.

use archer_core::git::Repo;
use archer_core::install::{self, Change, Entry};

use crate::output::{Failure, Message, Output};

/// Arguments of `archer uninstall`.
#[derive(Debug, clap::Args)]
pub(crate) struct Args {}

pub(crate) fn run(_args: Args, out: &mut Output) -> Result<(), Failure> {
    let cwd = std::env::current_dir()
        .map_err(|error| Message(format!("could not read the current directory: {error}")))?;
    let report = install::uninstall(&Repo::discover(&cwd)?)?;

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
            Entry::Notice(notice) => out.line(notice)?,
        }
    }
    Ok(())
}
