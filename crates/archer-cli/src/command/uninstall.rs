//! `archer uninstall`: removes everything `archer init` added.

use archer_core::escape;
use archer_core::git::Repo;
use archer_core::install::{self, Deleted, Entry, Undone, WorktreeId};

use super::init::{exclude_file_shown, is_current, worktree_file_shown};
use super::required_repo;
use crate::output::{Envelope, Failure, Output};

/// The version of what `--json` prints: the uninstall report.
const UNINSTALL_REPORT_VERSION: u32 = 1;

/// Arguments of `archer uninstall`.
#[derive(Debug, Clone, Copy, clap::Args)]
pub(crate) struct Args {
    /// Drop the record of Archer's MCP server without running `claude`, for a server that is
    /// already gone or a repository that has moved.
    #[arg(long)]
    forget_mcp: bool,
}

pub(crate) fn run(args: Args, out: &mut Output) -> Result<(), Failure> {
    let repo = required_repo()?;
    let search_path = std::env::var_os("PATH").unwrap_or_default();
    let mcp = (!args.forget_mcp).then_some(search_path.as_os_str());
    let report = install::uninstall(&repo, mcp)?;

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
                let settings = worktree_file_shown(worktree, &repo, install::claude_settings);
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
            Entry::Change(Undone::McpServer { worktree }) => out.line(format_args!(
                "Removed Archer's MCP server from Claude Code{}.",
                elsewhere(worktree, &repo)
            ))?,
            Entry::Change(Undone::McpServerForgotten { worktree, command }) => {
                let command = escape::for_display(command);
                if is_current(worktree, &repo) {
                    out.line(format_args!(
                        "Forgot Archer's MCP server without running `claude`. Claude Code may \
                         still list a server named `archer` for this worktree; to remove it, \
                         run this here, or where the worktree was when Archer registered it:\n    \
                         {command}"
                    ))?;
                } else {
                    out.line(format_args!(
                        "Forgot Archer's MCP server for {worktree} without running `claude`. \
                         Claude Code may still list a server named `archer` for it; to remove \
                         it, run this there, or where it was when Archer registered it:\n    \
                         {command}"
                    ))?;
                }
            }
            Entry::Change(Undone::ClaudeInstructions { worktree, deleted }) => {
                let file = worktree_file_shown(worktree, &repo, install::claude_instructions);
                match deleted {
                    Deleted::Nothing => {
                        out.line(format_args!("Removed Archer's instructions from {file}."))?;
                    }
                    Deleted::File | Deleted::FileAndDirectory => {
                        out.line(format_args!("Deleted {file}, which `archer init` had created."))?;
                    }
                }
            }
            Entry::Notice(notice) => out.line(notice)?,
        }
    }
    Ok(())
}

/// ` for <worktree>` when `id` is not the worktree the command runs in, and otherwise
/// nothing.
fn elsewhere(id: &WorktreeId, repo: &Repo) -> String {
    if is_current(id, repo) { String::new() } else { format!(" for {id}") }
}
