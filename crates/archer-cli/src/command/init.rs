//! `archer init`: sets Archer up in this repository.

use std::ffi::OsStr;
use std::fs::{self, File};
use std::io::{self, BufRead, IsTerminal, Read, Write};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use archer_core::context::analyzers::Analyzer;
use archer_core::escape;
use archer_core::git::Repo;
use archer_core::install::{self, Change, Entry, Instructions, Notice, Report, WorktreeId};
use serde::de::IgnoredAny;
use serde::{Deserialize, Serialize};

use super::{open_existing_store, repository_code_analyzers, required_repo, trust_of};
use crate::output::{Envelope, Failure, Message, Output};

/// The files that configure eslint, besides `eslintConfig` in `package.json`.
const ESLINT_CONFIGS: [&str; 12] = [
    "eslint.config.js",
    "eslint.config.mjs",
    "eslint.config.cjs",
    "eslint.config.ts",
    "eslint.config.mts",
    "eslint.config.cts",
    ".eslintrc",
    ".eslintrc.js",
    ".eslintrc.cjs",
    ".eslintrc.json",
    ".eslintrc.yaml",
    ".eslintrc.yml",
];

/// A `package.json` larger than this is not read for its `eslintConfig`.
const MAX_PACKAGE_JSON_BYTES: u64 = 1 << 20;

/// Arguments of `archer init`.
#[derive(Debug, Clone, Copy, clap::Args)]
pub(crate) struct Args {
    /// Add Archer's instructions for Claude Code to CLAUDE.local.md without asking.
    #[arg(long, conflicts_with = "no_instructions")]
    instructions: bool,
    /// Leave Archer's instructions for Claude Code out without asking.
    #[arg(long)]
    no_instructions: bool,
    /// Leave Claude Code's MCP servers alone: register no Archer server, and run no `claude`.
    #[arg(long)]
    no_mcp: bool,
}

/// The question `init` asks, on a terminal, before it writes Archer's instructions.
const INSTRUCTIONS_QUESTION: &str =
    "Add Archer's instructions for Claude Code to CLAUDE.local.md? [y/N] ";

pub(crate) fn run(args: Args, out: &mut Output) -> Result<(), Failure> {
    let archer = std::env::current_exe().map_err(|error| {
        Message(format!("could not find where this `archer` is installed: {error}"))
    })?;
    let repo = required_repo()?;
    let untrusted_tools = untrusted_tools(&repo)?;
    let instructions = instructions(args, &repo, out.is_json())?;
    let search_path = std::env::var_os("PATH").unwrap_or_default();
    let mcp = (!args.no_mcp).then_some(search_path.as_os_str());
    let mut report = install::init(&repo, &archer, mcp, instructions)?;
    if !archer_on_path(Some(&search_path)) {
        report.notice(Notice::ArcherNotOnPath);
    }

    if out.is_json() {
        let names = untrusted_tools.iter().map(|tool| tool.as_str()).collect();
        let init_report = InitReport { install: &report, untrusted_tools: names };
        return Ok(out.json(&Envelope::new(INIT_REPORT_VERSION, init_report))?);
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
                    worktree_file_shown(worktree, &repo, install::claude_settings)
                ))?;
            }
            Entry::Change(Change::Excluded { line, .. }) => {
                out.line(format_args!(
                    "Added {} to {}.",
                    line.as_str(),
                    exclude_file_shown(&repo)
                ))?;
            }
            Entry::Change(Change::McpServer { .. }) => {
                out.line("Registered Archer's MCP server with Claude Code.")?;
            }
            Entry::Change(Change::ClaudeInstructions { worktree, .. }) => {
                out.line(format_args!(
                    "Added Archer's instructions for Claude Code to {}.",
                    worktree_file_shown(worktree, &repo, install::claude_instructions)
                ))?;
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
    if let Some(hint) = trust_hint(&untrusted_tools) {
        out.line(hint)?;
    }
    Ok(())
}

/// Whether to add Archer's instructions for Claude Code: as a flag says, or else as the user
/// answers on a terminal, asked only when there is something to write. Without a flag or a
/// terminal, or with `--json`, nobody is asked.
fn instructions(args: Args, repo: &Repo, json: bool) -> Result<Instructions, Failure> {
    if args.instructions {
        return Ok(Instructions::Add);
    }
    if args.no_instructions {
        return Ok(Instructions::Decline);
    }
    let can_ask = !json && io::stdin().is_terminal() && io::stdout().is_terminal();
    if !can_ask || !install::would_add_instructions(repo)? {
        return Ok(Instructions::Unasked);
    }
    let mut stdout = io::stdout().lock();
    stdout.write_all(INSTRUCTIONS_QUESTION.as_bytes())?;
    stdout.flush()?;
    let mut answer = String::new();
    io::stdin().lock().read_line(&mut answer)?;
    Ok(if matches!(answer.trim().to_lowercase().as_str(), "y" | "yes") {
        Instructions::Add
    } else {
        Instructions::Decline
    })
}

/// The version of [`InitReport`].
const INIT_REPORT_VERSION: u32 = 1;

/// What `archer init --json` prints: the install report, and the tools Archer would run once
/// the repository is trusted.
#[derive(Serialize)]
struct InitReport<'a> {
    #[serde(flatten)]
    install: &'a Report<Change>,
    untrusted_tools: Vec<&'static str>,
}

/// The tools set up in `repo`'s worktree that Archer would run if the repository were
/// trusted, and does not run because it is not. Creates no database.
fn untrusted_tools(repo: &Repo) -> Result<Vec<Analyzer>, Failure> {
    let set_up: Vec<Analyzer> =
        repository_code_analyzers().filter(|tool| is_set_up(*tool, repo.worktree())).collect();
    if set_up.is_empty() {
        return Ok(set_up);
    }
    let trusted = match open_existing_store()? {
        Some(store) => trust_of(&store, repo)?.since().is_some(),
        None => false,
    };
    Ok(if trusted { Vec::new() } else { set_up })
}

/// Whether `worktree` holds the configuration `tool` runs from. Links are not followed.
fn is_set_up(tool: Analyzer, worktree: &Path) -> bool {
    let has =
        |name: &str| fs::symlink_metadata(worktree.join(name)).is_ok_and(|found| !found.is_dir());
    match tool {
        Analyzer::Eslint => {
            ESLINT_CONFIGS.into_iter().any(has) || package_json_configures_eslint(worktree)
        }
        Analyzer::Tsc => has("tsconfig.json"),
        Analyzer::Clippy => has("Cargo.toml"),
        Analyzer::Ruff | Analyzer::Gitleaks | Analyzer::Semgrep => false,
    }
}

/// Whether `package.json` in `worktree` is a regular file of at most 1 MiB of JSON with a
/// top-level `eslintConfig`.
fn package_json_configures_eslint(worktree: &Path) -> bool {
    #[derive(Deserialize)]
    struct PackageJson {
        #[serde(rename = "eslintConfig")]
        eslint_config: Option<IgnoredAny>,
    }

    let path = worktree.join("package.json");
    if !fs::symlink_metadata(&path).is_ok_and(|found| found.is_file()) {
        return false;
    }
    let mut text = Vec::new();
    let read = File::open(&path)
        .and_then(|file| file.take(MAX_PACKAGE_JSON_BYTES + 1).read_to_end(&mut text));
    if read.is_err() || text.len() as u64 > MAX_PACKAGE_JSON_BYTES {
        return false;
    }
    serde_json::from_slice::<PackageJson>(&text)
        .is_ok_and(|package| package.eslint_config.is_some())
}

/// The line that says which of the repository's tools Archer could run once trusted.
fn trust_hint(tools: &[Analyzer]) -> Option<String> {
    let names: Vec<&str> = tools.iter().map(|tool| tool.as_str()).collect();
    let (listed, them, they_run) = match names.as_slice() {
        [] => return None,
        [only] => ((*only).to_owned(), "it", "it runs"),
        [rest @ .., last] => (format!("{} and {last}", rest.join(", ")), "them", "they run"),
    };
    Some(format!(
        "This repository uses {listed}. Run `archer trust` to let Archer run {them}; \
         {they_run} code from the repository."
    ))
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

/// The file `file` gives for worktree `id`, such as [`install::claude_settings`]: relative
/// when it is the worktree the command runs in, and otherwise named by the worktree, which
/// may have moved.
pub(super) fn worktree_file_shown(
    id: &WorktreeId,
    repo: &Repo,
    file: fn(&Path) -> PathBuf,
) -> String {
    if is_current(id, repo) {
        return shown_from(repo, &file(repo.worktree()));
    }
    format!("{} in {id}", shown_from(repo, &file(Path::new(""))))
}

/// Whether `id` is the worktree `repo` is, where the command runs.
pub(super) fn is_current(id: &WorktreeId, repo: &Repo) -> bool {
    WorktreeId::of(repo).is_ok_and(|current| current == *id)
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

    use archer_core::context::analyzers::Analyzer;

    use super::{archer_on_path, trust_hint};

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

    #[test]
    fn the_trust_hint_names_only_the_tools_found() {
        assert_eq!(trust_hint(&[]), None);
        assert_eq!(
            trust_hint(&[Analyzer::Clippy]).unwrap(),
            "This repository uses clippy. Run `archer trust` to let Archer run it; it runs code \
             from the repository."
        );
        assert_eq!(
            trust_hint(&[Analyzer::Eslint, Analyzer::Tsc]).unwrap(),
            "This repository uses eslint and tsc. Run `archer trust` to let Archer run them; they \
             run code from the repository."
        );
        assert_eq!(
            trust_hint(&[Analyzer::Eslint, Analyzer::Tsc, Analyzer::Clippy]).unwrap(),
            "This repository uses eslint, tsc and clippy. Run `archer trust` to let Archer run \
             them; they run code from the repository."
        );
    }
}
