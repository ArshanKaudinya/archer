//! `archer init`: sets Archer up in this repository.

use archer_core::git::Repo;
use archer_core::install::{self, Change, Entry, Notice};

use crate::output::{Failure, Message, Output};

/// Arguments of `archer init`.
#[derive(Debug, clap::Args)]
pub(crate) struct Args {}

pub(crate) fn run(_args: Args, out: &mut Output) -> Result<(), Failure> {
    let cwd = std::env::current_dir()
        .map_err(|error| Message(format!("could not read the current directory: {error}")))?;
    let archer = std::env::current_exe().map_err(|error| {
        Message(format!("could not find where this `archer` is installed: {error}"))
    })?;
    let report = install::init(&Repo::discover(&cwd)?, &archer)?;

    if out.is_json() {
        return Ok(out.json(&report)?);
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
            Entry::Notice(notice) => {
                ready |= matches!(notice, Notice::Updated { .. });
                out.line(notice)?;
            }
        }
    }
    if ready {
        out.line("Next: run `archer` in a terminal and commit as usual.")?;
    }
    Ok(())
}
