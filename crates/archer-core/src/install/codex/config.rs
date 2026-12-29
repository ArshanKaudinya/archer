//! What Archer reads of Codex's `config.toml`, which it never writes: Codex's MCP server
//! named `archer`, from the documented `[mcp_servers.<name>]` table, and whether hooks are
//! also set inline or turned off.

use std::fs;
use std::io;

use toml::{Table, Value};

use super::super::file::read_capped_following;
use super::CodexHome;
use crate::agent::Agent;

/// The arguments of Archer's server, after the `archer` that runs it.
const SERVER_ARGS: [&str; 3] = ["mcp", "--agent", Agent::Codex.as_str()];

/// Every hook event Codex documents. Inline hooks are `[[hooks.<event>]]` arrays, beside
/// keys of `[hooks]` that are not hooks, such as the trust records in `[hooks.state]`.
const HOOK_EVENTS: [&str; 14] = [
    "SessionStart",
    "SessionEnd",
    "SubagentStart",
    "SubagentStop",
    "UserPromptSubmit",
    "PreToolUse",
    "PermissionRequest",
    "PostToolUse",
    "PreModelRequest",
    "PostModelRequest",
    "PreCompact",
    "PostCompact",
    "Stop",
    "Interrupt",
];

/// What Archer reads of Codex's `config.toml`. A missing file holds nothing.
#[derive(Debug, Default, PartialEq, Eq)]
pub(in crate::install) struct CodexConfig {
    /// The server named `archer`, if Codex has one.
    pub(in crate::install) archer_server: Option<Server>,
    /// Whether the file sets hooks of its own, in `[[hooks.<event>]]` tables, which Codex
    /// loads beside `hooks.json`, with a warning.
    pub(in crate::install) inline_hooks: bool,
    /// Whether `[features] hooks = false` turns every hook off.
    pub(in crate::install) hooks_disabled: bool,
}

/// An MCP server as `config.toml` gives it. A field of an unexpected type reads as `None`,
/// which is never Archer's.
#[derive(Debug, PartialEq, Eq)]
pub(in crate::install) struct Server {
    command: Option<String>,
    args: Option<Vec<String>>,
}

impl Server {
    /// Whether the server runs Archer's MCP server for Codex with the `archer` at `archer`.
    pub(in crate::install) fn runs(&self, archer: &str) -> bool {
        self.command.as_deref() == Some(archer)
            && self.args.as_ref().is_some_and(|args| args.iter().eq(SERVER_ARGS.iter()))
    }
}

/// Why Archer could not read `config.toml`.
#[derive(Debug, PartialEq, Eq)]
pub(in crate::install) struct Unreadable(pub(in crate::install) String);

/// Codex's `config.toml` in `home`, read and never changed.
pub(in crate::install) fn read(home: &CodexHome) -> Result<CodexConfig, Unreadable> {
    let path = home.config_file();
    match fs::metadata(&path) {
        Ok(metadata) if metadata.is_file() => {}
        Ok(_) => return Err(Unreadable("it is not a regular file".to_owned())),
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            return Ok(CodexConfig::default());
        }
        Err(error) => return Err(Unreadable(error.to_string())),
    }
    let content = read_capped_following(&path)
        .map_err(|error| Unreadable(error.to_string()))?
        .ok_or_else(|| Unreadable("it is over 1 MiB".to_owned()))?;
    let text = String::from_utf8(content).map_err(|_| Unreadable("it is not UTF-8".to_owned()))?;
    let table: Table =
        text.parse().map_err(|error: toml::de::Error| Unreadable(error.message().to_owned()))?;
    Ok(parse(&table))
}

fn parse(table: &Table) -> CodexConfig {
    let archer_server = table
        .get("mcp_servers")
        .and_then(Value::as_table)
        .and_then(|servers| servers.get("archer"))
        .map(|server| {
            let field = |name| server.as_table().and_then(|server| server.get(name));
            let command = field("command").and_then(Value::as_str).map(str::to_owned);
            let args = match field("args") {
                None => Some(Vec::new()),
                Some(args) => args.as_array().and_then(|args| {
                    args.iter().map(|arg| arg.as_str().map(str::to_owned)).collect()
                }),
            };
            Server { command, args }
        });
    let hooks_disabled = table
        .get("features")
        .and_then(Value::as_table)
        .and_then(|features| features.get("hooks"))
        .and_then(Value::as_bool)
        == Some(false);
    let inline_hooks = table
        .get("hooks")
        .and_then(Value::as_table)
        .is_some_and(|hooks| HOOK_EVENTS.iter().any(|event| hooks.contains_key(*event)));
    CodexConfig { archer_server, inline_hooks, hooks_disabled }
}

#[cfg(test)]
mod tests {
    use super::{CodexConfig, Server, parse};

    fn parsed(text: &str) -> CodexConfig {
        parse(&text.parse().unwrap())
    }

    #[test]
    fn archers_server_runs_this_archer_with_its_arguments_and_nothing_else_does() {
        let config = parsed(
            "[mcp_servers.archer]\ncommand = \"/bin/archer\"\nargs = [\"mcp\", \"--agent\", \
             \"codex\"]\n",
        );

        let server = config.archer_server.unwrap();
        assert!(server.runs("/bin/archer"));
        assert!(!server.runs("/opt/archer"));
        for other in [
            "[mcp_servers.archer]\ncommand = \"/bin/archer\"\n",
            "[mcp_servers.archer]\ncommand = \"/bin/archer\"\nargs = [\"mcp\"]\n",
            "[mcp_servers.archer]\ncommand = \"/bin/archer\"\nargs = \"mcp --agent codex\"\n",
            "[mcp_servers.archer]\nurl = \"http://localhost:1\"\n",
        ] {
            assert!(!parsed(other).archer_server.unwrap().runs("/bin/archer"), "{other}");
        }
    }

    #[test]
    fn other_servers_are_not_archers() {
        let config = parsed("[mcp_servers.archers-tools]\ncommand = \"/bin/archer\"\n");

        assert_eq!(config.archer_server, None);
    }

    #[test]
    fn inline_hooks_and_hooks_turned_off_are_noticed() {
        assert_eq!(
            parsed("[[hooks.Stop]]\n[[hooks.Stop.hooks]]\ntype = \"command\"\ncommand = \"x\"\n"),
            CodexConfig { archer_server: None, inline_hooks: true, hooks_disabled: false }
        );
        assert!(parsed("[features]\nhooks = false\n").hooks_disabled);
        assert!(!parsed("[features]\nhooks = true\n").hooks_disabled);
        assert_eq!(parsed(""), CodexConfig::default());
    }

    #[test]
    fn hook_trust_records_are_not_inline_hooks() {
        let config = parsed(
            "[hooks.state.\"/x/hooks.json:session_start:0:0\"]\ntrusted_hash = \"sha256:00\"\n",
        );

        assert_eq!(config, CodexConfig::default());
    }

    #[test]
    fn a_server_without_arguments_has_none() {
        let server = Server { command: Some("/bin/archer".to_owned()), args: Some(Vec::new()) };

        assert!(!server.runs("/bin/archer"));
    }
}
