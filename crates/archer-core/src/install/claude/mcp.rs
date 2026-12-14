//! Archer's MCP server registered with Claude Code in local scope: for one worktree, and
//! only for you.
//!
//! Claude Code keeps its MCP servers in files of its own, which Archer never edits. Archer
//! runs `claude mcp` to read, add and remove its entry, with an argument vector rather than
//! a shell, in the worktree, and stops it at a time limit. Whatever goes wrong with `claude`
//! becomes a notice with the command to run by hand, never an error.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

use super::super::hook::single_quoted;
use super::super::manifest::Manifest;
use super::super::{
    Change, Claude, InstallError, Notice, PerWorktree, Report, Undo, Undone, Unverified,
    WorktreeId, recorded,
};
use crate::agent::Agent;
use crate::git::Repo;
use crate::process::{self, Failure, Limits};
use crate::truncate;

/// The server's name in Claude Code, which its tools are named after: `mcp__archer__…`.
const NAME: &str = "archer";

/// How long one `claude` command may run. Claude Code starts in about a second, and `get`
/// also starts the server to check it, which answers at once.
pub(in crate::install) const TIME_LIMIT: Duration = Duration::from_secs(10);

/// More than `claude mcp get` prints for one server.
const MAX_OUTPUT_BYTES: usize = 64 * 1024;

/// How much of what a failing `claude` said a notice keeps.
const MAX_DETAIL_BYTES: usize = 300;

/// Registers the server that runs `archer mcp --agent claude` for `repo`'s worktree, unless
/// Claude Code has a server of that name already. A server Archer registered for an `archer`
/// that has moved since is registered again, for this one. The change is recorded before
/// `claude` makes it, and stays recorded whatever `claude` does, because a `claude` that
/// fails or is stopped may have made it all the same: `uninstall` asks before it removes.
///
/// # Errors
///
/// [`InstallError::Git`] when the worktree cannot be named, and [`InstallError::Io`] when
/// the manifest cannot be saved. Nothing about `claude` itself is an error.
pub(in crate::install) fn register(
    manifest: &mut Manifest,
    repo: &Repo,
    archer: &Path,
    claude: Claude<'_>,
    report: &mut Report<Change>,
) -> Result<(), InstallError> {
    let dir = repo.worktree();
    let add = add_arguments(archer);
    let Some(program) = Program::find(repo, dir, claude) else {
        report.notice(Trouble::NotFound.notice(dir, &[&add]));
        return Ok(());
    };
    let command = archer.to_string_lossy().into_owned();
    let id = WorktreeId::of(repo)?;
    let previous = recorded(manifest.changes(), PerWorktree::McpServer, &id);
    match program.get(dir) {
        // Claude Code tells a server it does not have from any other failure only in words,
        // so `add` is left to say what is wrong, if anything is.
        Err(Trouble::Failed(_)) => {}
        Err(trouble) => {
            report.notice(trouble.notice(dir, &[&add]));
            return Ok(());
        }
        Ok(server) if server.runs_archer(&command) => {
            // A record left naming another `archer`, as by a `remove` that ran past its
            // time limit before an `add`, would make `uninstall` keep the server.
            if let Some((index, recorded)) = previous
                && !server.is_recorded(&recorded)
            {
                manifest.put(Some(index), Change::McpServer { worktree: id, command })?;
            }
            report.notice(Notice::McpServerAlreadyRegistered { dir: dir.to_owned() });
            return Ok(());
        }
        Ok(server)
            if previous.as_ref().is_some_and(|(_, recorded)| server.is_recorded(recorded)) =>
        {
            let remove = remove_arguments();
            if let Err(trouble) = program.change(dir, &remove) {
                report.notice(trouble.notice(dir, &[&remove, &add]));
                return Ok(());
            }
        }
        Ok(server) => {
            report.notice(Notice::McpServerTaken { dir: dir.to_owned(), command: server.shown() });
            return Ok(());
        }
    }
    let change = Change::McpServer { worktree: id, command };
    manifest.put(previous.map(|(index, _)| index), change.clone())?;
    match program.change(dir, &add) {
        Ok(()) => report.change(change),
        Err(trouble) => report.notice(trouble.notice(dir, &[&add])),
    }
    Ok(())
}

/// Removes the server Archer registered in the worktree at `dir`, while it still runs
/// `command`, the `archer` Archer registered. Anything that keeps Archer from knowing that
/// it does keeps the server, and its record.
pub(in crate::install) fn unregister(
    repo: &Repo,
    dir: &Path,
    command: &str,
    claude: Claude<'_>,
) -> Undo<()> {
    let remove = remove_arguments();
    let by_hand = |trouble: Trouble| {
        let because = match trouble {
            Trouble::NotFound => Unverified::NoClaude,
            Trouble::TimedOut => Unverified::TimedOut,
            Trouble::Failed(detail) => Unverified::ClaudeFailed { detail },
        };
        Undo::Kept(Notice::McpServerUnverified {
            dir: dir.to_owned(),
            command: by_hand(&remove),
            because,
        })
    };
    let Some(program) = Program::find(repo, dir, claude) else {
        return by_hand(Trouble::NotFound);
    };
    match program.get(dir) {
        Err(trouble) => by_hand(trouble),
        Ok(server) if !server.runs_archer(command) => {
            Undo::Kept(Notice::McpServerChanged { dir: dir.to_owned(), command: server.shown() })
        }
        Ok(_) => match program.change(dir, &remove) {
            Ok(()) => Undo::Done(()),
            Err(trouble) => by_hand(trouble),
        },
    }
}

/// That Archer dropped the record of its server for `worktree` without asking Claude Code,
/// which may still have the server, and how to remove it.
pub(in crate::install) fn forgotten(worktree: &WorktreeId) -> Undone {
    Undone::McpServerForgotten { worktree: worktree.clone(), command: by_hand(&remove_arguments()) }
}

/// The arguments of `claude` that remove Archer's server.
fn remove_arguments() -> Vec<OsString> {
    ["mcp", "remove", "--scope", "local", NAME].into_iter().map(OsString::from).collect()
}

/// The arguments of `claude` that register the server running `archer`.
fn add_arguments(archer: &Path) -> Vec<OsString> {
    let mut arguments: Vec<OsString> =
        ["mcp", "add", "--scope", "local", NAME, "--"].into_iter().map(OsString::from).collect();
    arguments.push(archer.as_os_str().to_owned());
    arguments.extend(server_arguments().map(OsString::from));
    arguments
}

/// What the server runs after `archer`.
fn server_arguments() -> [&'static str; 3] {
    ["mcp", "--agent", Agent::Claude.as_str()]
}

/// A `claude` found on `PATH`, and the `PATH` it runs with.
struct Program {
    path: PathBuf,
    /// The folders Archer searched, so that the program finds what it runs, such as `node`,
    /// where Archer found it, never in the repository.
    search_path: OsString,
    time_limit: Duration,
}

impl Program {
    /// The `claude` in the folders of `claude.search_path` that are outside the repository,
    /// its main worktree and the worktree at `dir`, where a repository could plant one.
    fn find(repo: &Repo, dir: &Path, claude: Claude<'_>) -> Option<Self> {
        let common = repo.common_dir();
        let main_worktree = common.parent().filter(|_| common.ends_with(".git"));
        let mut outside = vec![dir, repo.worktree(), common];
        outside.extend(main_worktree);
        let folders = process::search_folders(claude.search_path, &outside);
        let path = process::find_in("claude", &folders)?;
        // Only a folder whose name holds the separator cannot be joined, and it cannot be
        // on a `PATH` either.
        let search_path = std::env::join_paths(&folders).unwrap_or_default();
        Some(Self { path, search_path, time_limit: claude.time_limit })
    }

    /// The server Claude Code has named `archer` for the worktree at `dir`, of any scope. It
    /// fails for a name Claude Code does not know as for any other trouble.
    fn get(&self, dir: &Path) -> Result<Server, Trouble> {
        let ran = self.run(dir, &["mcp", "get", NAME].map(OsString::from))?;
        if ran.succeeded {
            Ok(Server::parse(&ran.output))
        } else {
            Err(Trouble::Failed(ran.detail))
        }
    }

    /// Runs `claude` with `arguments`, which change Claude Code's servers, and says why it
    /// failed if it did.
    fn change(&self, dir: &Path, arguments: &[OsString]) -> Result<(), Trouble> {
        let ran = self.run(dir, arguments)?;
        if ran.succeeded { Ok(()) } else { Err(Trouble::Failed(ran.detail)) }
    }

    /// Runs `claude` with `arguments` in `dir`, with no input, and stops it with everything
    /// it started once it has run for its time limit.
    fn run(&self, dir: &Path, arguments: &[OsString]) -> Result<Ran, Trouble> {
        let mut command = Command::new(&self.path);
        command
            .args(arguments)
            .current_dir(dir)
            .env("PATH", &self.search_path)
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

/// An MCP server as `claude mcp get` shows it.
#[derive(Debug, PartialEq, Eq)]
struct Server {
    /// The program it runs, empty when it runs none, as a remote server does.
    command: String,
    /// Its arguments, joined by spaces.
    arguments: String,
}

impl Server {
    /// Whether it runs `archer mcp --agent claude` with `archer` at `command`.
    fn runs_archer(&self, command: &str) -> bool {
        self.command == command && self.arguments == server_arguments().join(" ")
    }

    /// Whether it runs what `recorded`, Archer's record of the server it registered, says.
    fn is_recorded(&self, recorded: &Change) -> bool {
        matches!(recorded, Change::McpServer { command, .. } if self.runs_archer(command))
    }

    fn shown(&self) -> String {
        format!("{} {}", self.command, self.arguments).trim().to_owned()
    }

    /// The server `claude mcp get` describes in `output`, one `Key: value` line per field.
    fn parse(output: &str) -> Self {
        let field = |key: &str| {
            output
                .lines()
                .find_map(|line| line.trim_start().strip_prefix(key))
                .map_or_else(String::new, |value| value.trim().to_owned())
        };
        Self { command: field("Command:"), arguments: field("Args:") }
    }
}

/// Why a `claude` command did not do its job.
#[derive(Debug, PartialEq, Eq)]
enum Trouble {
    NotFound,
    TimedOut,
    Failed(String),
}

impl Trouble {
    /// The notice that says so, and that the user should run `claude` with each of `steps`,
    /// in turn, in `dir`.
    fn notice(self, dir: &Path, steps: &[&[OsString]]) -> Notice {
        let dir = dir.to_owned();
        let command =
            steps.iter().map(|arguments| by_hand(arguments)).collect::<Vec<_>>().join(" && ");
        match self {
            Self::NotFound => Notice::ClaudeNotFound { dir, command },
            Self::TimedOut => Notice::ClaudeTimedOut { dir, command },
            Self::Failed(detail) => Notice::ClaudeFailed { dir, command, detail },
        }
    }
}

/// What a `claude` command that exited printed.
struct Ran {
    succeeded: bool,
    /// Its stdout, then its stderr, so that a field is found on either.
    output: String,
    /// The first line it printed on stderr, or else on stdout, or else its exit status.
    detail: String,
}

/// The command line that runs `claude` with `arguments`, each quoted where a shell needs it.
fn by_hand(arguments: &[OsString]) -> String {
    let mut line = String::from("claude");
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
    use std::path::Path;

    use super::{Server, add_arguments, by_hand};

    #[test]
    fn the_command_to_run_by_hand_quotes_only_what_the_shell_would_split() {
        assert_eq!(
            by_hand(&add_arguments(Path::new("/opt/archer/bin/archer"))),
            "claude mcp add --scope local archer -- /opt/archer/bin/archer mcp --agent claude"
        );
        assert_eq!(
            by_hand(&[OsString::from("/Users/ana/my tools/it's/archer")]),
            r"claude '/Users/ana/my tools/it'\''s/archer'"
        );
    }

    #[test]
    fn a_server_is_read_from_what_claude_mcp_get_prints() {
        let output = "archer:\n  Scope: Local config (private to you in this project)\n  \
                      Status: ✓ Connected\n  Type: stdio\n  Command: /opt/my tools/archer\n  \
                      Args: mcp --agent claude\n  Environment:\n\nTo remove this server, run: \
                      claude mcp remove \"archer\" -s local\n";

        let server = Server::parse(output);

        assert_eq!(
            server,
            Server {
                command: "/opt/my tools/archer".to_owned(),
                arguments: "mcp --agent claude".to_owned()
            }
        );
        assert!(server.runs_archer("/opt/my tools/archer"));
        assert!(!server.runs_archer("/usr/local/bin/archer"));
    }

    #[test]
    fn a_remote_server_runs_no_command_and_is_not_archers() {
        let server = Server::parse("archer:\n  Type: http\n  URL: https://example.com/mcp\n");

        assert_eq!(server.shown(), "");
        assert!(!server.runs_archer(""));
    }
}
