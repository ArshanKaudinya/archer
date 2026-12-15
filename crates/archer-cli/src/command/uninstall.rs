//! `archer uninstall`: removes everything `archer init` added, and with `--codex` what
//! `archer init --codex` added to Codex.

use archer_core::escape;
use archer_core::git::Repo;
use archer_core::install::{
    self, CodexHome, Deleted, Entry, Notice, Report, Undone, UserUndone, WorktreeId,
};
use archer_core::paths::Paths;

use super::init::{Combined, exclude_file_shown, is_current, shown, worktree_file_shown};
use super::{current_repo, required_repo};
use crate::output::{Envelope, Failure, Message, Output};

/// The version of what `--json` prints: the uninstall report.
const UNINSTALL_REPORT_VERSION: u32 = 1;

/// Arguments of `archer uninstall`.
#[derive(Debug, Clone, Copy, clap::Args)]
pub(crate) struct Args {
    /// Drop the record of Archer's MCP server without running `claude` or `codex`, for a
    /// server that is already gone or a repository that has moved.
    #[arg(long)]
    forget_mcp: bool,
    /// Also remove what `archer init --codex` added to Codex, for every repository. Outside a
    /// repository, remove only that.
    #[arg(long)]
    codex: bool,
}

pub(crate) fn run(args: Args, out: &mut Output) -> Result<(), Failure> {
    // Everything about Codex that can fail without changing anything is checked before the
    // repository changes.
    let codex = if args.codex {
        let paths = Paths::from_env()?;
        let home = CodexHome::from_env()?;
        install::check_codex_home(&paths, &home)?;
        Some((paths, home))
    } else {
        None
    };
    let repo = if args.codex { current_repo()? } else { Some(required_repo()?) };
    let search_path = std::env::var_os("PATH").unwrap_or_default();
    let mcp = (!args.forget_mcp).then_some(search_path.as_os_str());
    let mut report = match &repo {
        Some(repo) => Some(install::uninstall(repo, mcp)?),
        None => None,
    };
    if let Some(report) = &mut report
        && !args.codex
        && Paths::from_env().is_ok_and(|paths| install::codex_installed(&paths).unwrap_or(true))
    {
        report.notice(Notice::CodexKept);
    }
    let codex_report = match &codex {
        Some((paths, home)) => match install::uninstall_codex(paths, home, args.forget_mcp) {
            Ok(codex_report) => Some((home, codex_report)),
            Err(error) => {
                let Some(report) = &report else {
                    return Err(error.into());
                };
                show(out, repo.as_ref(), Some(report), None)?;
                return Err(Message(format!(
                    "Archer is removed from this repository, as reported, but not from Codex: \
                     {error}"
                ))
                .into());
            }
        },
        None => None,
    };
    let codex_report = codex_report.as_ref().map(|(home, report)| (*home, report));
    show(out, repo.as_ref(), report.as_ref(), codex_report)
}

/// Prints what `uninstall` removed from `repo`, and from Codex if it was asked to, as text
/// or JSON.
fn show(
    out: &mut Output,
    repo: Option<&Repo>,
    report: Option<&Report<Undone>>,
    codex: Option<(&CodexHome, &Report<UserUndone>)>,
) -> Result<(), Failure> {
    if out.is_json() {
        let combined = Combined::new(report, codex.map(|(_, report)| report));
        return Ok(out.json(&Envelope::new(UNINSTALL_REPORT_VERSION, &combined))?);
    }
    let removed_any = report
        .iter()
        .flat_map(|report| report.entries())
        .any(|entry| matches!(entry, Entry::Change(_)))
        || codex
            .iter()
            .flat_map(|(_, report)| report.entries())
            .any(|entry| matches!(entry, Entry::Change(_)));
    if !removed_any {
        out.line("Nothing to remove.")?;
    }
    if let (Some(repo), Some(report)) = (repo, report) {
        print_repository(report, repo, out)?;
    }
    if let Some((home, codex_report)) = codex {
        print_codex(codex_report, home, out)?;
    }
    Ok(())
}

/// The lines that say what `uninstall` removed from `repo`, then what it has to say.
fn print_repository(report: &Report<Undone>, repo: &Repo, out: &mut Output) -> Result<(), Failure> {
    for entry in report.entries() {
        match entry {
            Entry::Change(Undone::Wrote { hook }) => {
                out.line(format_args!("Removed the {} hook.", hook.name()))?;
            }
            Entry::Change(Undone::Moved { hook }) => {
                out.line(format_args!("Restored your own {} hook.", hook.name()))?;
            }
            Entry::Change(Undone::ClaudeHooks { worktree, deleted }) => {
                let settings = worktree_file_shown(worktree, repo, install::claude_settings);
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
                let exclude_file = exclude_file_shown(repo);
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
                elsewhere(worktree, repo)
            ))?,
            Entry::Change(Undone::McpServerForgotten { worktree, command }) => {
                let command = escape::for_display(command);
                if is_current(worktree, repo) {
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
                let file = worktree_file_shown(worktree, repo, install::claude_instructions);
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

/// The lines that say what `uninstall --codex` removed from Codex, then what it has to say.
fn print_codex(
    report: &Report<UserUndone>,
    home: &CodexHome,
    out: &mut Output,
) -> Result<(), Failure> {
    for entry in report.entries() {
        match entry {
            Entry::Change(UserUndone::CodexHooks { deleted }) => {
                let hooks = shown(&home.hooks_file());
                match deleted {
                    Deleted::Nothing => {
                        out.line(format_args!("Removed Archer's hooks from {hooks}."))?;
                    }
                    Deleted::File => out.line(format_args!(
                        "Deleted {hooks}, which `archer init --codex` had created."
                    ))?,
                    Deleted::FileAndDirectory => out.line(format_args!(
                        "Deleted {hooks} and {}, which `archer init --codex` had created.",
                        shown(home.path())
                    ))?,
                }
            }
            Entry::Change(UserUndone::CodexMcpServerForgotten { config }) => {
                out.line(format_args!(
                    "Forgot Archer's MCP server without looking for it. If {} still has an \
                     [mcp_servers.archer] table that runs Archer, remove it yourself.",
                    shown(config)
                ))?;
            }
            Entry::Change(UserUndone::CodexInstructions { deleted }) => {
                let file = shown(&home.instructions_file());
                match deleted {
                    Deleted::Nothing => {
                        out.line(format_args!("Removed Archer's instructions from {file}."))?;
                    }
                    Deleted::File | Deleted::FileAndDirectory => out.line(format_args!(
                        "Deleted {file}, which `archer init --codex` had created."
                    ))?,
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
