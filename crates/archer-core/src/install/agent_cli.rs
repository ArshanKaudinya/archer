//! Running an agent's own command-line program, `claude` or `codex`, to read and change the
//! MCP servers it keeps in files of its own, which Archer never edits.
//!
//! The program is found only in the folders of `PATH` outside the repository, and runs with
//! only those folders on its `PATH`, an argument vector rather than a shell, no input, and a
//! time limit that stops it with everything it started. Whatever goes wrong with it is a
//! [`Trouble`], which becomes a notice with the command to run by hand, never an error.

use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

use super::hook::single_quoted;
use crate::process::{self, Failure, Limits};
use crate::truncate;

/// How long one command may run. Claude Code starts in about a second, and `claude mcp get`
/// also starts the server to check it, which answers at once.
pub(super) const TIME_LIMIT: Duration = Duration::from_secs(10);

/// More than an agent prints about its MCP servers.
const MAX_OUTPUT_BYTES: usize = 64 * 1024;

/// How much of what a failing program said a notice keeps.
const MAX_DETAIL_BYTES: usize = 300;

/// Where to find an agent's program, and how long each of its commands may run.
#[derive(Debug, Clone, Copy)]
pub(super) struct AgentCli<'a> {
    pub(super) search_path: &'a OsStr,
    pub(super) time_limit: Duration,
}

impl<'a> AgentCli<'a> {
    /// The program on `search_path`, with the usual time limit.
    pub(super) fn on(search_path: &'a OsStr) -> Self {
        Self { search_path, time_limit: TIME_LIMIT }
    }
}

/// An agent's program found on `PATH`, and the `PATH` it runs with.
pub(super) struct Program {
    path: PathBuf,
    /// The folders Archer searched, so that the program finds what it runs, such as `node`,
    /// where Archer found it, never in the repository.
    search_path: OsString,
    time_limit: Duration,
    /// Variables the program gets besides those Archer has.
    env: Vec<(&'static str, OsString)>,
}

impl Program {
    /// The program `name` in the folders of `cli.search_path` that are outside each of
    /// `outside`, the folders of the repository, where it could plant one.
    pub(super) fn find(name: &str, cli: AgentCli<'_>, outside: &[&Path]) -> Option<Self> {
        let folders = process::search_folders(cli.search_path, outside);
        let path = process::find_in(name, &folders)?;
        // Only a folder whose name holds the separator cannot be joined, and it cannot be
        // on a `PATH` either.
        let search_path = std::env::join_paths(&folders).unwrap_or_default();
        Some(Self { path, search_path, time_limit: cli.time_limit, env: Vec::new() })
    }

    /// The program, run with `name` set to `value`.
    pub(super) fn env(mut self, name: &'static str, value: &OsStr) -> Self {
        self.env.push((name, value.to_owned()));
        self
    }

    /// Runs the program with `arguments`, which change the agent's servers, and says why it
    /// failed if it did.
    pub(super) fn change(&self, dir: &Path, arguments: &[OsString]) -> Result<(), Trouble> {
        let ran = self.run(dir, arguments)?;
        if ran.succeeded { Ok(()) } else { Err(Trouble::Failed(ran.detail)) }
    }

    /// Runs the program with `arguments` in `dir`, with no input, and stops it with
    /// everything it started once it has run for its time limit.
    pub(super) fn run(&self, dir: &Path, arguments: &[OsString]) -> Result<Ran, Trouble> {
        let mut command = Command::new(&self.path);
        command
            .args(arguments)
            .current_dir(dir)
            .env("PATH", &self.search_path)
            .envs(self.env.iter().map(|(name, value)| (name, value)))
            .stdin(Stdio::null());
        let limits = Limits {
            time: self.time_limit,
            stdout_bytes: MAX_OUTPUT_BYTES,
            stderr_bytes: MAX_OUTPUT_BYTES,
        };
        let finished = match process::run_as_group(&mut command, None, limits) {
            Ok(finished) => finished,
            Err(Failure::TimedOut) => return Err(Trouble::TimedOut),
            Err(Failure::Spawn(error) | Failure::Io(error)) => {
                return Err(Trouble::Failed(error.to_string()));
            }
        };
        let stdout = String::from_utf8_lossy(&finished.stdout.bytes).into_owned();
        let stderr = String::from_utf8_lossy(&finished.stderr.bytes);
        let first_line = |text: &str| {
            text.lines().map(str::trim).find(|line| !line.is_empty()).map(str::to_owned)
        };
        let detail = first_line(&stderr)
            .or_else(|| first_line(&stdout))
            .unwrap_or_else(|| finished.status.to_string());
        let detail = truncate::to_bytes(&detail, MAX_DETAIL_BYTES).to_owned();
        let output = format!("{stdout}\n{stderr}");
        Ok(Ran { succeeded: finished.status.success(), output, detail })
    }
}

/// What a program that exited printed.
pub(super) struct Ran {
    pub(super) succeeded: bool,
    /// Its stdout, then its stderr, so that a field is found on either.
    pub(super) output: String,
    /// The first line it printed on stderr, or else on stdout, or else its exit status.
    pub(super) detail: String,
}

/// Why a program did not do its job.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Trouble {
    NotFound,
    TimedOut,
    Failed(String),
}

/// The command line that runs `program` with `arguments`, each quoted where a shell needs
/// it.
pub(super) fn by_hand(program: &str, arguments: &[OsString]) -> String {
    let mut line = String::from(program);
    for argument in arguments {
        line.push(' ');
        let plain = !argument.is_empty()
            && argument.as_encoded_bytes().iter().all(|byte| {
                byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'/' | b':')
            });
        if plain {
            line.push_str(&argument.to_string_lossy());
        } else {
            line.push_str(&String::from_utf8_lossy(&single_quoted(argument.as_encoded_bytes())));
        }
    }
    line
}

#[cfg(test)]
mod tests {
    use std::ffi::OsString;

    use super::by_hand;

    #[test]
    fn the_command_to_run_by_hand_quotes_only_what_the_shell_would_split() {
        assert_eq!(by_hand("codex", &["mcp", "list"].map(OsString::from)), "codex mcp list");
        assert_eq!(
            by_hand("claude", &[OsString::from("/Users/ana/my tools/it's/archer")]),
            r"claude '/Users/ana/my tools/it'\''s/archer'"
        );
    }
}
