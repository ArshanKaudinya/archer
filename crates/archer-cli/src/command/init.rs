//! `archer init`: sets Archer up in this repository.

use std::ffi::OsStr;
use std::fs::{self, File};
use std::io::Read;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;

use archer_core::context::analyzers::Analyzer;
use archer_core::escape;
use archer_core::git::Repo;
use archer_core::install::{self, Change, Entry, Notice, WorktreeId};
use serde::Deserialize;
use serde::de::IgnoredAny;
use serde_json::json;

use super::{open_existing_store, repository_code_analyzers, trusted_since};
use crate::output::{Failure, Message, Output};

/// Arguments of `archer init`.
#[derive(Debug, clap::Args)]
pub(crate) struct Args {}

const NOT_ON_PATH: &str = "There is no `archer` on your PATH, so Claude Code cannot run \
                           Archer's hooks until there is. Install Archer on your PATH, or add \
                           its directory to PATH.";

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

pub(crate) fn run(_args: Args, out: &mut Output) -> Result<(), Failure> {
    let cwd = std::env::current_dir()
        .map_err(|error| Message(format!("could not read the current directory: {error}")))?;
    let archer = std::env::current_exe().map_err(|error| {
        Message(format!("could not find where this `archer` is installed: {error}"))
    })?;
    let repo = Repo::discover(&cwd)?;
    let untrusted_tools = untrusted_tools(&repo)?;
    let report = install::init(&repo, &archer)?;
    let on_path = archer_on_path(std::env::var_os("PATH").as_deref());

    if out.is_json() {
        let mut json = serde_json::to_value(&report)
            .map_err(|error| Message(format!("could not write the report as JSON: {error}")))?;
        if let (false, Some(notices)) = (on_path, json["notices"].as_array_mut()) {
            notices.push(json!({ "kind": "archer_not_on_path" }));
        }
        json["untrusted_tools"] =
            json!(untrusted_tools.iter().map(|tool| tool.name()).collect::<Vec<_>>());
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
    if let Some(hint) = trust_hint(&untrusted_tools) {
        out.line(hint)?;
    }
    Ok(())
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
        Some(store) => trusted_since(&store, repo)?.is_some(),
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
    let names: Vec<&str> = tools.iter().map(|tool| tool.name()).collect();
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
