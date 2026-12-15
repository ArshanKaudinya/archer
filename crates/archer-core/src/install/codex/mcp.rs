//! Archer's MCP server registered with Codex, in its user scope, `$CODEX_HOME/config.toml`,
//! which applies to every project: Codex has no scope for one project and one person.
//!
//! Archer reads Codex's servers from the documented `[mcp_servers.<name>]` table of
//! `config.toml`, and never writes the file: it registers its server through `codex mcp
//! add`, and Codex has no command that removes one, so `uninstall --codex` says how to
//! remove the table by hand while it holds Archer's server.

use std::ffi::OsString;
use std::path::Path;

use super::super::agent_cli::{self, AgentCli, Program, Trouble};
use super::super::manifest::Manifest;
use super::super::{CodexTrouble, InstallError, Notice, Report, UserChange, UserUndone};
use super::CodexHome;
use super::config::CodexConfig;
use crate::agent::Agent;

const PROGRAM: &str = "codex";

/// The server's name in Codex.
const NAME: &str = "archer";

/// Registers the server that runs `archer mcp --agent codex` with the `codex` on `cli`'s
/// search path outside each of `outside`, unless `config`, Codex's `config.toml`, already
/// has a server of that name. A server that runs this `archer mcp --agent codex` is
/// Archer's, and recorded as such; any other is the user's, and left. The change is
/// recorded before `codex` makes it, and stays recorded whatever `codex` does, because a
/// `codex` that fails or is stopped may have made it all the same.
///
/// # Errors
///
/// [`InstallError::Io`] when the manifest cannot be saved. Nothing about `codex` itself is an
/// error.
pub(in crate::install) fn register(
    manifest: &mut Manifest<UserChange>,
    home: &CodexHome,
    config: &CodexConfig,
    outside: &[&Path],
    archer: &Path,
    cli: AgentCli<'_>,
    report: &mut Report<UserChange>,
) -> Result<(), InstallError> {
    let command = archer.to_string_lossy().into_owned();
    let previous = manifest.find(|change| matches!(change, UserChange::CodexMcpServer { .. }));
    let recorded = match &previous {
        Some((_, UserChange::CodexMcpServer { command, .. })) => Some(command.clone()),
        _ => None,
    };
    let codex_home = home.path().to_owned();
    let change = UserChange::CodexMcpServer { codex_home, command: command.clone() };
    if let Some(server) = &config.archer_server {
        let config = home.config_file();
        if server.runs(&command) {
            if recorded.as_deref() != Some(command.as_str()) {
                manifest.put(previous.map(|(index, _)| index), change)?;
            }
            report.notice(Notice::CodexMcpServerAlreadyRegistered);
        } else if let Some(recorded) = recorded.filter(|recorded| server.runs(recorded)) {
            report.notice(Notice::CodexMcpServerOutdated { config, command: recorded });
        } else {
            report.notice(Notice::CodexMcpServerTaken { config });
        }
        return Ok(());
    }
    let add = by_hand(&add_arguments(archer));
    let Some(program) = Program::find(PROGRAM, cli, outside) else {
        report.notice(unavailable(Trouble::NotFound, add));
        return Ok(());
    };
    manifest.put(previous.map(|(index, _)| index), change.clone())?;
    let program = program.env("CODEX_HOME", home.path().as_os_str());
    match program.change(Path::new("/"), &add_arguments(archer)) {
        Ok(()) => report.change(change),
        Err(trouble) => report.notice(unavailable(trouble, add)),
    }
    Ok(())
}

/// What keeps the record of Archer's server, recorded as running `recorded`, which Archer
/// cannot remove from `config`: a notice that says how to remove it by hand while it is
/// there, or one that says a server of that name that runs anything else is not Archer's
/// to remove; nothing once Codex has no server named `archer`.
pub(in crate::install) fn kept(
    home: &CodexHome,
    config: &CodexConfig,
    recorded: &str,
) -> Option<Notice> {
    let config_file = home.config_file();
    config.archer_server.as_ref().map(|server| {
        if server.runs(recorded) {
            Notice::CodexMcpServerKept { config: config_file }
        } else {
            Notice::CodexMcpServerNotArchers { config: config_file }
        }
    })
}

/// That Archer dropped the record of its server without asking Codex, which may still have
/// the server, and where to remove it.
pub(in crate::install) fn forgotten(home: &CodexHome) -> UserUndone {
    UserUndone::CodexMcpServerForgotten { config: home.config_file() }
}

/// The arguments of `codex` that register the server running `archer`.
fn add_arguments(archer: &Path) -> Vec<OsString> {
    let mut arguments: Vec<OsString> =
        ["mcp", "add", NAME, "--"].into_iter().map(OsString::from).collect();
    arguments.push(archer.as_os_str().to_owned());
    arguments.extend(["mcp", "--agent", Agent::Codex.as_str()].map(OsString::from));
    arguments
}

/// The notice that `trouble` kept `codex` from registering the server, which `add`
/// registers by hand.
fn unavailable(trouble: Trouble, add: String) -> Notice {
    Notice::CodexUnavailable { command: add, because: CodexTrouble::from(trouble) }
}

impl From<Trouble> for CodexTrouble {
    fn from(trouble: Trouble) -> Self {
        match trouble {
            Trouble::NotFound => Self::NoCodex,
            Trouble::TimedOut => Self::TimedOut,
            Trouble::Failed(detail) => Self::CodexFailed { detail },
        }
    }
}

fn by_hand(arguments: &[OsString]) -> String {
    agent_cli::by_hand(PROGRAM, arguments)
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::{add_arguments, by_hand};

    #[test]
    fn the_server_is_added_by_name_with_the_command_after_the_separator() {
        assert_eq!(
            by_hand(&add_arguments(Path::new("/opt/my tools/archer"))),
            "codex mcp add archer -- '/opt/my tools/archer' mcp --agent codex"
        );
    }
}
