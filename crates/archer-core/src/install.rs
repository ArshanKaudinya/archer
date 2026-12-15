//! Installing and removing what `archer init` adds to a repository, recorded in a manifest:
//! the git hooks, the Claude Code hooks in the worktree's personal settings, Archer's MCP
//! server registered with Claude Code, and Archer's instructions for Claude Code.
//!
//! Both commands hold an exclusive lock beside the manifest from start to end, so runs at
//! the same time take turns. [`init`] inspects every hook and the Claude Code settings
//! before it changes anything, so a refusal leaves the repository as it was. Each change is
//! recorded in the manifest before it is made, and its record removed if it fails: a crash
//! in between leaves a record of a change that did not happen, which [`uninstall`] skips,
//! never a change it does not know about. [`uninstall`] undoes only what the manifest
//! records: a git hook only while it is as Archer left it, and Claude Code hooks told by
//! their command. It saves the manifest after each change it undoes.

mod agent_cli;
mod claude;
mod codex;
mod file;
mod hook;
mod hook_settings;
mod instructions;
mod manifest;

use std::ffi::OsStr;
use std::fmt;
use std::fs::{self, File};
use std::io::{self, Read};
use std::path::{Path, PathBuf};

use serde::ser::SerializeStruct;
use serde::{Deserialize, Serialize, Serializer};

use crate::agent::Agent;
use crate::escape;
use crate::git::{ARCHER_NOTES_REF, GitError, Repo};
use crate::paths::{self, Paths, PathsError};
use crate::process;
use agent_cli::AgentCli;
use claude::Located;
pub use codex::{CODEX_STOP_HOOK_MAX_WAIT, CodexHome};
use hook::Plan;
pub use hook::{Hook, HookManager};
pub use hook_settings::HookEvent;
use manifest::Manifest;

/// Far larger than any file Archer writes, so a larger one has been changed.
const MAX_WRITTEN_BYTES: u64 = 1 << 20;

/// One change `archer init` made to a repository. Git hooks are recorded by name and the
/// hooks directory they went in, named so that the record still applies after the
/// repository moves, or git's hooks directory changes. The manifest records these, and
/// `init` reports them.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum Change {
    /// Archer wrote its hook where there was none.
    Wrote {
        /// The hook.
        hook: Hook,
        /// The hooks directory it is in.
        hooks_dir: HooksDir,
        /// What Archer wrote, so that it is removed only while unchanged.
        blake3: ContentHash,
    },
    /// Archer moved someone else's hook to `<hook>.archer-chained` to put its own in its
    /// place.
    Moved {
        /// The hook.
        hook: Hook,
        /// The hooks directory it is in.
        hooks_dir: HooksDir,
    },
    /// Archer added its Claude Code hooks to the personal settings of a worktree,
    /// `.claude/settings.local.json`.
    ClaudeHooks {
        /// The worktree, named so that the record still applies after it moves.
        worktree: WorktreeId,
        /// What Archer created for them.
        created: Created,
        /// The keys Archer added, which go again once nothing is left in them.
        added_keys: Vec<SettingsKey>,
    },
    /// Archer added `line` to the repository's `info/exclude`, so that git ignores a file
    /// it created.
    Excluded {
        /// The line.
        line: ExcludeLine,
        /// What Archer created for it.
        created: Created,
    },
    /// Archer registered its MCP server with Claude Code, in local scope for a worktree,
    /// through `claude mcp add`.
    McpServer {
        /// The worktree.
        worktree: WorktreeId,
        /// The `archer` the server runs, so that it is removed only while it still runs it.
        command: String,
    },
    /// Archer added its instructions for Claude Code to a worktree's `CLAUDE.local.md`.
    ClaudeInstructions {
        /// The worktree.
        worktree: WorktreeId,
        /// What Archer created for them: nothing, or the file.
        created: Created,
    },
    /// `init` finished in the repository, which makes it one where Archer is installed
    /// until `uninstall` runs, whatever `init` could only print for the user to add. It
    /// changes no file, so `init` does not report it.
    Installed,
}

/// A [`Change`] as version 1 of the manifest recorded it. A git hook's record may not name
/// its hooks directory: Archer then always used the one git used.
#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
enum ChangeV1 {
    Wrote { hook: Hook, hooks_dir: Option<HooksDir>, blake3: ContentHash },
    Moved { hook: Hook, hooks_dir: Option<HooksDir> },
    ClaudeHooks { worktree: WorktreeId, created: Created, added_keys: Vec<SettingsKey> },
    Excluded { line: ExcludeLine, created: Created },
    McpServer { worktree: WorktreeId, command: String },
    ClaudeInstructions { worktree: WorktreeId, created: Created },
}

impl manifest::Record for Change {
    type V1 = ChangeV1;
    /// The hooks directory git uses now.
    type Now = HooksDir;

    /// The records of version 1, with the hooks directory git uses now for a git hook's
    /// that names none, and `installed` when one of them is a git hook or Claude Code's
    /// hooks that `init` wrote, so that what `uninstall` most often has to leave, a line in
    /// `info/exclude` or an MCP server it could not check, does not count as installed.
    fn upgrade(
        v1: Vec<ChangeV1>,
        mut now: impl FnMut() -> Result<HooksDir, InstallError>,
    ) -> Result<Vec<Self>, InstallError> {
        let mut current = None;
        let mut or_current = |hooks_dir: Option<HooksDir>| match (hooks_dir, &current) {
            (Some(hooks_dir), _) => Ok(hooks_dir),
            (None, Some(current)) => Ok(HooksDir::clone(current)),
            (None, None) => now().inspect(|dir| current = Some(dir.clone())),
        };
        let installed = v1
            .iter()
            .any(|change| matches!(change, ChangeV1::Wrote { .. } | ChangeV1::ClaudeHooks { .. }));
        let mut changes = Vec::with_capacity(v1.len() + 1);
        for change in v1 {
            changes.push(match change {
                ChangeV1::Wrote { hook, hooks_dir, blake3 } => {
                    Self::Wrote { hook, hooks_dir: or_current(hooks_dir)?, blake3 }
                }
                ChangeV1::Moved { hook, hooks_dir } => {
                    Self::Moved { hook, hooks_dir: or_current(hooks_dir)? }
                }
                ChangeV1::ClaudeHooks { worktree, created, added_keys } => {
                    Self::ClaudeHooks { worktree, created, added_keys }
                }
                ChangeV1::Excluded { line, created } => Self::Excluded { line, created },
                ChangeV1::McpServer { worktree, command } => Self::McpServer { worktree, command },
                ChangeV1::ClaudeInstructions { worktree, created } => {
                    Self::ClaudeInstructions { worktree, created }
                }
            });
        }
        if installed {
            changes.push(Self::Installed);
        }
        Ok(changes)
    }
}

/// A kind of change Archer records at most once for each worktree.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PerWorktree {
    ClaudeHooks,
    McpServer,
    ClaudeInstructions,
}

impl Change {
    /// The kind of this change and its worktree, for a change made once per worktree.
    fn per_worktree(&self) -> Option<(PerWorktree, &WorktreeId)> {
        match self {
            Self::ClaudeHooks { worktree, .. } => Some((PerWorktree::ClaudeHooks, worktree)),
            Self::McpServer { worktree, .. } => Some((PerWorktree::McpServer, worktree)),
            Self::ClaudeInstructions { worktree, .. } => {
                Some((PerWorktree::ClaudeInstructions, worktree))
            }
            Self::Wrote { .. } | Self::Moved { .. } | Self::Excluded { .. } | Self::Installed => {
                None
            }
        }
    }
}

/// The index of the record of `kind` for worktree `id` among `changes`, and the record.
fn recorded(changes: &[Change], kind: PerWorktree, id: &WorktreeId) -> Option<(usize, Change)> {
    changes
        .iter()
        .enumerate()
        .find(|(_, change)| change.per_worktree() == Some((kind, id)))
        .map(|(index, change)| (index, change.clone()))
}

/// A worktree of a repository, named by what moving it does not change. It is written
/// `main`, or `worktrees/<id>` after the linked worktree's directory in the git directory.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub enum WorktreeId {
    /// The main worktree.
    Main,
    /// A linked worktree, by the name of its directory in `<git common dir>/worktrees`.
    Linked(String),
}

const LINKED_PREFIX: &str = "worktrees/";

impl WorktreeId {
    /// The worktree `repo` is.
    ///
    /// # Errors
    ///
    /// [`InstallError::Git`] when git cannot say, and [`InstallError::UnknownWorktree`] when
    /// its git directory is not where git keeps a worktree's.
    pub fn of(repo: &Repo) -> Result<Self, InstallError> {
        let git_dir = repo.git_dir()?;
        if git_dir == repo.common_dir() {
            return Ok(Self::Main);
        }
        let id = git_dir.file_name().and_then(|name| name.to_str()).map(str::to_owned);
        match (git_dir.parent(), id) {
            (Some(parent), Some(id)) if parent == repo.common_dir().join("worktrees") => {
                Self::try_from(format!("{LINKED_PREFIX}{id}"))
                    .map_err(|_| InstallError::UnknownWorktree { git_dir })
            }
            _ => Err(InstallError::UnknownWorktree { git_dir }),
        }
    }
}

impl TryFrom<String> for WorktreeId {
    type Error = String;

    fn try_from(name: String) -> Result<Self, Self::Error> {
        if name == "main" {
            return Ok(Self::Main);
        }
        match name.strip_prefix(LINKED_PREFIX) {
            Some(id)
                if !id.is_empty()
                    && id != "."
                    && id != ".."
                    && !id.contains('/')
                    && !id.chars().any(char::is_control) =>
            {
                Ok(Self::Linked(id.to_owned()))
            }
            _ => Err(format!(
                "`{}` is not `main` or `worktrees/<id>`",
                escape::for_display_truncated(&name, 80)
            )),
        }
    }
}

impl From<WorktreeId> for String {
    fn from(id: WorktreeId) -> Self {
        match id {
            WorktreeId::Main => "main".to_owned(),
            WorktreeId::Linked(id) => format!("{LINKED_PREFIX}{id}"),
        }
    }
}

impl fmt::Display for WorktreeId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Main => f.write_str("the main worktree"),
            Self::Linked(id) => write!(f, "worktree {}", escape::for_display(id)),
        }
    }
}

/// The hooks directory where `init` installed a git hook, named by what moving the
/// repository does not change.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "in", rename_all = "snake_case", deny_unknown_fields)]
pub enum HooksDir {
    /// A directory in the repository's git common directory, such as `hooks`.
    GitCommonDir {
        /// The directory, relative to the git common directory.
        path: RelativeDir,
    },
    /// A directory in a worktree, such as `.githooks`, set by a relative `core.hooksPath`.
    Worktree {
        /// The worktree.
        worktree: WorktreeId,
        /// The directory, relative to the worktree.
        path: RelativeDir,
    },
}

impl HooksDir {
    /// The hooks directory at `dir`, inside the git common directory of `repo` or its
    /// worktree.
    fn of(repo: &Repo, dir: &Path) -> Result<Self, InstallError> {
        let relative = |base: &Path| {
            dir.strip_prefix(base)
                .ok()
                .and_then(Path::to_str)
                .map(str::to_owned)
                .and_then(|path| RelativeDir::try_from(path).ok())
        };
        let not_recordable = || InstallError::Io {
            action: "record",
            path: dir.to_owned(),
            source: io::Error::other(
                "its path inside the repository is not UTF-8, which the install manifest \
                 cannot hold",
            ),
        };
        if dir.starts_with(repo.common_dir()) {
            let path = relative(repo.common_dir()).ok_or_else(not_recordable)?;
            return Ok(Self::GitCommonDir { path });
        }
        let path = relative(repo.worktree()).ok_or_else(not_recordable)?;
        Ok(Self::Worktree { worktree: WorktreeId::of(repo)?, path })
    }
}

/// A path relative to a directory of a repository, `/`-separated and without `.` or `..`;
/// empty for the directory itself.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct RelativeDir(String);

impl RelativeDir {
    /// The directory under `base`.
    fn under(&self, base: &Path) -> PathBuf {
        if self.0.is_empty() { base.to_owned() } else { base.join(&self.0) }
    }
}

impl TryFrom<String> for RelativeDir {
    type Error = String;

    fn try_from(path: String) -> Result<Self, Self::Error> {
        let inside = path.is_empty()
            || path.split('/').all(|part| !part.is_empty() && part != "." && part != "..");
        if inside {
            Ok(Self(path))
        } else {
            Err(format!(
                "`{}` is not a path inside the repository",
                escape::for_display_truncated(&path, 80)
            ))
        }
    }
}

impl From<RelativeDir> for String {
    fn from(dir: RelativeDir) -> Self {
        dir.0
    }
}

/// A key of an agent's hook settings that Archer may add: `hooks`, or an event in it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub enum SettingsKey {
    /// `hooks`.
    Hooks,
    /// An event in `hooks`, such as `Stop`.
    Event(HookEvent),
}

impl TryFrom<String> for SettingsKey {
    type Error = String;

    fn try_from(name: String) -> Result<Self, Self::Error> {
        if name == "hooks" {
            return Ok(Self::Hooks);
        }
        HookEvent::ALL
            .into_iter()
            .find(|event| event.hook_event_name() == name)
            .map(Self::Event)
            .ok_or_else(|| {
                format!("`{}` is not a key Archer adds", escape::for_display_truncated(&name, 80))
            })
    }
}

impl From<SettingsKey> for String {
    fn from(key: SettingsKey) -> Self {
        match key {
            SettingsKey::Hooks => "hooks".to_owned(),
            SettingsKey::Event(event) => event.hook_event_name().to_owned(),
        }
    }
}

/// What `archer init` created to hold a change.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Created {
    /// Nothing: the file was there.
    Nothing,
    /// The file, in a directory that was there.
    File,
    /// The file and its directory.
    FileAndDirectory,
}

/// What [`uninstall`] deleted of what `init` created, besides the lines or keys Archer
/// added.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Deleted {
    /// Nothing: the file stays, without what Archer added.
    Nothing,
    /// The file.
    File,
    /// The file and its directory.
    FileAndDirectory,
}

/// What [`uninstall`] did to undo one [`Change`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Undone {
    /// Archer's hook was removed.
    Wrote {
        /// The hook.
        hook: Hook,
    },
    /// Someone else's hook was moved back from `<hook>.archer-chained`.
    Moved {
        /// The hook.
        hook: Hook,
    },
    /// Archer's Claude Code hooks were removed from the personal settings of a worktree.
    ClaudeHooks {
        /// The worktree.
        worktree: WorktreeId,
        /// What went with them.
        deleted: Deleted,
    },
    /// Archer's line was removed from the repository's `info/exclude`.
    Excluded {
        /// The line.
        line: ExcludeLine,
        /// What went with it.
        deleted: Deleted,
    },
    /// Archer's MCP server was removed from Claude Code for a worktree.
    McpServer {
        /// The worktree.
        worktree: WorktreeId,
    },
    /// The record of Archer's MCP server for a worktree was dropped without running
    /// `claude`, so Claude Code may still list the server.
    McpServerForgotten {
        /// The worktree.
        worktree: WorktreeId,
        /// The command that removes the server, run in the worktree.
        command: String,
    },
    /// Archer's instructions were removed from a worktree's `CLAUDE.local.md`.
    ClaudeInstructions {
        /// The worktree.
        worktree: WorktreeId,
        /// What went with them: nothing, or the file.
        deleted: Deleted,
    },
}

/// One change `archer init --codex` made outside any repository, for every repository, in
/// Codex's folder `codex_home`. The user-level manifest records these, and `init --codex`
/// reports them.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum UserChange {
    /// Archer added its hooks to Codex's `hooks.json`.
    CodexHooks {
        /// Codex's folder.
        codex_home: PathBuf,
        /// What Archer created for them: nothing, the file, or the file and Codex's folder.
        created: Created,
        /// The keys Archer added, which go again once nothing is left in them.
        added_keys: Vec<SettingsKey>,
    },
    /// Archer registered its MCP server with Codex through `codex mcp add`.
    CodexMcpServer {
        /// Codex's folder.
        codex_home: PathBuf,
        /// The `archer` the server runs.
        command: String,
    },
    /// Archer added its instructions to Codex's `AGENTS.md`.
    CodexInstructions {
        /// Codex's folder.
        codex_home: PathBuf,
        /// What Archer created for them: nothing, or the file.
        created: Created,
    },
}

/// A [`UserChange`] as version 1 of the user-level manifest recorded it, which may not name
/// Codex's folder: Archer then always used the one `CODEX_HOME` named.
#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
#[allow(clippy::enum_variant_names, reason = "the names are the kinds version 1 wrote")]
enum UserChangeV1 {
    CodexHooks { codex_home: Option<PathBuf>, created: Created, added_keys: Vec<SettingsKey> },
    CodexMcpServer { codex_home: Option<PathBuf>, command: String },
    CodexInstructions { codex_home: Option<PathBuf>, created: Created },
}

impl manifest::Record for UserChange {
    type V1 = UserChangeV1;
    /// Codex's folder now.
    type Now = PathBuf;

    /// The records of version 1, with Codex's folder now for one that names none.
    fn upgrade(
        v1: Vec<UserChangeV1>,
        mut now: impl FnMut() -> Result<PathBuf, InstallError>,
    ) -> Result<Vec<Self>, InstallError> {
        let mut current = None;
        let mut or_current = |codex_home: Option<PathBuf>| match (codex_home, &current) {
            (Some(codex_home), _) => Ok(codex_home),
            (None, Some(current)) => Ok(PathBuf::clone(current)),
            (None, None) => now().inspect(|home| current = Some(home.clone())),
        };
        v1.into_iter()
            .map(|change| {
                Ok(match change {
                    UserChangeV1::CodexHooks { codex_home, created, added_keys } => {
                        Self::CodexHooks {
                            codex_home: or_current(codex_home)?,
                            created,
                            added_keys,
                        }
                    }
                    UserChangeV1::CodexMcpServer { codex_home, command } => {
                        Self::CodexMcpServer { codex_home: or_current(codex_home)?, command }
                    }
                    UserChangeV1::CodexInstructions { codex_home, created } => {
                        Self::CodexInstructions { codex_home: or_current(codex_home)?, created }
                    }
                })
            })
            .collect()
    }
}

/// What [`uninstall_codex`] did to undo one [`UserChange`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum UserUndone {
    /// Archer's hooks were removed from Codex's `hooks.json`.
    CodexHooks {
        /// What went with them.
        deleted: Deleted,
    },
    /// The record of Archer's MCP server was dropped without looking for it, so Codex may
    /// still have the server.
    CodexMcpServerForgotten {
        /// Codex's `config.toml`, where the server is.
        config: PathBuf,
    },
    /// Archer's instructions were removed from Codex's `AGENTS.md`.
    CodexInstructions {
        /// What went with them: nothing, or the file.
        deleted: Deleted,
    },
}

/// A line Archer adds to `info/exclude`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ExcludeLine {
    /// The worktree's personal Claude Code settings.
    #[serde(rename = "/.claude/settings.local.json")]
    ClaudeSettings,
    /// The worktree's personal instructions for Claude Code.
    #[serde(rename = "/CLAUDE.local.md")]
    ClaudeInstructions,
}

impl ExcludeLine {
    /// The line, as it is in the file.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::ClaudeSettings => "/.claude/settings.local.json",
            Self::ClaudeInstructions => "/CLAUDE.local.md",
        }
    }

    /// The file the line keeps out of git in `worktree`.
    fn file(self, worktree: &Path) -> PathBuf {
        match self {
            Self::ClaudeSettings => claude::settings_path(worktree),
            Self::ClaudeInstructions => claude::instructions::path(worktree),
        }
    }
}

/// Whether [`init`] adds Archer's instructions for Claude Code to the worktree's
/// `CLAUDE.local.md`, or brings them up to date. Instructions already current stay whatever
/// this says.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Instructions {
    /// Write them.
    Add,
    /// Leave them out, because the user said no.
    Decline,
    /// Leave them out and say how to add them, because nobody could be asked.
    Unasked,
}

/// Why Archer leaves a worktree's `CLAUDE.local.md` alone.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum InstructionsProblem {
    /// Git tracks it, so what Archer adds would reach everyone who clones the repository.
    Tracked,
    /// Archer's markers in it were edited, so Archer cannot tell its block from the rest.
    MarkersEdited,
    /// It is not a regular file, such as a link.
    NotAFile,
    /// It is larger than Archer reads.
    TooLarge,
    /// It is not UTF-8.
    NotUtf8,
    /// It is read-only.
    ReadOnly,
    /// Other names share it, which a new file renamed over it would not keep.
    HardLinked,
}

impl fmt::Display for InstructionsProblem {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Tracked => {
                "git tracks it, so Archer's instructions would reach everyone who clones the \
                 repository"
            }
            Self::MarkersEdited => {
                "Archer's markers in it, `<!-- archer:begin -->` and `<!-- archer:end -->`, \
                 were edited, so Archer cannot tell its text from yours"
            }
            Self::NotAFile => "it is not a regular file",
            Self::TooLarge => "it is over 1 MiB",
            Self::NotUtf8 => "it is not UTF-8 text",
            Self::ReadOnly => "it is read-only",
            Self::HardLinked => "it has other hard links, which a new file would not keep",
        })
    }
}

/// The BLAKE3 hash of a file's content, as 64 lowercase hex characters.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct ContentHash(String);

impl ContentHash {
    fn of(content: &[u8]) -> Self {
        Self(blake3::hash(content).to_hex().to_string())
    }
}

impl TryFrom<String> for ContentHash {
    type Error = String;

    fn try_from(hex: String) -> Result<Self, Self::Error> {
        if hex.len() == 64 && hex.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) {
            Ok(Self(hex))
        } else {
            Err(format!("`{}` is not a BLAKE3 hash", escape::for_display_truncated(&hex, 80)))
        }
    }
}

impl From<ContentHash> for String {
    fn from(hash: ContentHash) -> Self {
        hash.0
    }
}

/// Why `uninstall` could not check Archer's MCP server.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "because", rename_all = "snake_case")]
pub enum Unverified {
    /// The project's `.mcp.json` at `path` defines an MCP server named `archer`, or cannot be
    /// read to tell, so `uninstall` ran no `claude`, which would start that server to check
    /// it.
    ServerInProject {
        /// The project's `.mcp.json`.
        path: PathBuf,
    },
    /// There is no `claude` on `PATH`.
    NoClaude,
    /// `claude` ran past its time limit, and was stopped.
    TimedOut,
    /// `claude` failed.
    ClaudeFailed {
        /// What it said.
        detail: String,
    },
}

/// Why Archer could not use `codex`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "because", rename_all = "snake_case")]
pub enum CodexTrouble {
    /// There is no `codex` on `PATH`.
    NoCodex,
    /// `codex` ran past its time limit, and was stopped.
    TimedOut,
    /// `codex` failed.
    CodexFailed {
        /// What it said.
        detail: String,
    },
}

impl fmt::Display for CodexTrouble {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NoCodex => f.write_str("There is no `codex` on your PATH."),
            Self::TimedOut => f.write_str("`codex` did not finish in time, so Archer stopped it."),
            Self::CodexFailed { detail } => {
                write!(f, "`codex` failed: {}.", escape::for_display(detail))
            }
        }
    }
}

/// Something a command reports besides the changes it made or undid.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Notice {
    /// Archer's hook was already at `path`, so `init` left it.
    AlreadyInstalled {
        /// The hook.
        path: PathBuf,
    },
    /// Archer's hook at `path` was unchanged but out of date, as when `archer` moved, so
    /// `init` rewrote it and updated its record.
    Updated {
        /// The hook.
        path: PathBuf,
    },
    /// The hooks directory is tracked by git, so `init` changed nothing in it. The user adds
    /// `line` to the hook at `path` through their hook manager.
    HooksDirTracked {
        /// The hook that should run Archer.
        path: PathBuf,
        /// The shell line that runs Archer.
        line: String,
    },
    /// A hook manager owns the hook at `path`, so `init` left it. The user adds `line` to
    /// the manager's own configuration.
    ManagedHook {
        /// The hook.
        path: PathBuf,
        /// The manager.
        manager: HookManager,
        /// The shell line that runs Archer.
        line: String,
    },
    /// The hook at `path` is not executable, so git never runs it, and `init` left it.
    NotRunnable {
        /// The hook.
        path: PathBuf,
    },
    /// A file Archer wrote has changed since, so `uninstall` kept it, and its record.
    Edited {
        /// The file.
        path: PathBuf,
    },
    /// Archer's Claude Code hooks were already in the settings file at `path`, so `init`
    /// left it.
    ClaudeHooksInstalled {
        /// The settings file.
        path: PathBuf,
    },
    /// The settings file at `path` is tracked by git, so `init` left it: hooks added there
    /// would reach everyone who clones the repository. The user can add `hooks` to their
    /// own settings by hand.
    SettingsTracked {
        /// The settings file.
        path: PathBuf,
        /// The settings that hold Archer's hooks.
        hooks: String,
    },
    /// Replacing the settings file at `path` would lose something about it, so `init` left
    /// it.
    SettingsNotReplaceable {
        /// The settings file.
        path: PathBuf,
        /// What would be lost.
        detail: String,
    },
    /// A hook for `event` in the settings file at `path` runs `command`, which looks like
    /// Archer's but is spelled differently, so `init` added none beside it, and `uninstall`
    /// leaves it.
    SimilarClaudeHook {
        /// The settings file.
        path: PathBuf,
        /// The event.
        event: HookEvent,
        /// The command.
        command: String,
    },
    /// The settings file at `path` is not one Archer can change safely, so `uninstall` left
    /// Archer's hooks in it, and its record.
    ClaudeHooksKept {
        /// The settings file, or the `.claude` directory when that is the problem.
        path: PathBuf,
        /// What is wrong with it.
        detail: String,
    },
    /// `uninstall` could not move a file back to `from`, because something else is there.
    /// It stays at `to`, and its record stays too.
    OriginalTaken {
        /// Where the file was before `init`.
        from: PathBuf,
        /// Where it is now.
        to: PathBuf,
    },
    /// No `archer` is on the `PATH` that `init` ran with, so Claude Code cannot run
    /// Archer's hooks.
    ArcherNotOnPath,
    /// Claude Code already runs this `archer` as its MCP server `archer` in `dir`, so `init`
    /// left it.
    McpServerAlreadyRegistered {
        /// The worktree.
        dir: PathBuf,
    },
    /// Claude Code already has an MCP server named `archer` in `dir` that runs `command`,
    /// not this `archer`, so `init` left it: it is the user's.
    McpServerTaken {
        /// The worktree.
        dir: PathBuf,
        /// What the server runs, as Claude Code shows it; empty when it shows none.
        command: String,
    },
    /// The project's `.mcp.json` at `path` defines an MCP server named `archer`, or cannot be
    /// read to tell, so `init` ran no `claude`, which would start that server to check it.
    /// The user runs `command` beside it to use Archer's server in its place.
    McpServerInProject {
        /// The project's `.mcp.json`.
        path: PathBuf,
        /// The command that registers Archer's server for the worktree.
        command: String,
    },
    /// The MCP server `archer` that `init` registered in `dir` now runs `command`, so
    /// `uninstall` left it, and its record.
    McpServerChanged {
        /// The worktree.
        dir: PathBuf,
        /// What the server runs now, as Claude Code shows it; empty when it shows none.
        command: String,
    },
    /// There is no `claude` on `PATH`, so Archer changed nothing in Claude Code. The user
    /// runs `command` in `dir`.
    ClaudeNotFound {
        /// Where to run it.
        dir: PathBuf,
        /// The command Archer would have run.
        command: String,
    },
    /// `claude` ran past its time limit, so Archer stopped it, and what it did is not known.
    /// The user checks in `dir`, and runs `command` there if needed.
    ClaudeTimedOut {
        /// Where to run it.
        dir: PathBuf,
        /// The command Archer would have run.
        command: String,
    },
    /// `claude` failed, and what it did is not known. The user checks in `dir`, and runs
    /// `command` there if needed.
    ClaudeFailed {
        /// Where to run it.
        dir: PathBuf,
        /// The command Archer would have run.
        command: String,
        /// What `claude` said.
        detail: String,
    },
    /// `uninstall` could not check Archer's server in `dir`, `because` of `claude`, so it
    /// kept the server and its record. The user runs `command` there while the server is
    /// there, or `archer uninstall --forget-mcp` when it is not.
    McpServerUnverified {
        /// Where to run it.
        dir: PathBuf,
        /// The command that removes the server.
        command: String,
        /// What went wrong with `claude`.
        #[serde(flatten)]
        because: Unverified,
    },
    /// `uninstall` could not find `worktree`, which git still lists, so it kept what it
    /// recorded there, and the lines that keep its files out of git.
    WorktreeUnreachable {
        /// The worktree.
        worktree: WorktreeId,
    },
    /// `init --instructions` found Archer's instructions current in the file at `path`
    /// without having written them, so it left them, and `uninstall` leaves them too.
    InstructionsNotArchers {
        /// The file.
        path: PathBuf,
    },
    /// Archer's instructions for Claude Code were already current in the file at `path`, so
    /// `init` left it.
    InstructionsInstalled {
        /// The instructions file.
        path: PathBuf,
    },
    /// Nobody could be asked whether to add Archer's instructions for Claude Code to the
    /// file at `path`, so `init` left them out.
    InstructionsNotAsked {
        /// The instructions file.
        path: PathBuf,
    },
    /// `init` left the instructions file at `path` alone, because of `problem`.
    InstructionsLeftAlone {
        /// The instructions file.
        path: PathBuf,
        /// Why.
        problem: InstructionsProblem,
    },
    /// `uninstall` left `line` in the repository's `info/exclude`, and its record, because
    /// the file at `path` that it keeps out of git is still there, with someone else's text.
    ExcludeKept {
        /// The line.
        line: ExcludeLine,
        /// The file it keeps out of git.
        path: PathBuf,
    },
    /// `uninstall` left Archer's instructions in the file at `path`, and their record,
    /// because of `problem`.
    InstructionsKept {
        /// The instructions file.
        path: PathBuf,
        /// Why.
        problem: InstructionsProblem,
    },
    /// `uninstall` left the git notes Archer wrote of its reviews. The user runs `command`
    /// to delete them.
    NotesKept {
        /// The command that deletes them.
        command: String,
    },
    /// `init`, without `--codex`, found `codex` on `PATH`, and Archer has added nothing to
    /// Codex.
    CodexNotSetUp,
    /// `uninstall`, without `--codex`, left what `init --codex` added to Codex, which acts
    /// only in repositories where Archer is installed.
    CodexKept,
    /// Archer's hooks were already in Codex's `hooks.json` at `path`, so `init --codex` left
    /// it.
    CodexHooksInstalled {
        /// Codex's `hooks.json`.
        path: PathBuf,
    },
    /// `init --codex` added or changed Archer's hooks in Codex's `hooks.json` at `path`,
    /// which Codex runs only once the user trusts them.
    CodexHooksToTrust {
        /// Codex's `hooks.json`.
        path: PathBuf,
    },
    /// A hook for `event` in Codex's `hooks.json` at `path` runs `command`, which looks like
    /// Archer's but is spelled differently, so `init --codex` added none beside it, and
    /// `uninstall --codex` leaves it.
    SimilarCodexHook {
        /// Codex's `hooks.json`.
        path: PathBuf,
        /// The event.
        event: HookEvent,
        /// The command.
        command: String,
    },
    /// Codex's `hooks.json` at `path` is not one Archer can change safely, so
    /// `uninstall --codex` left Archer's hooks in it, and its record.
    CodexHooksKept {
        /// Codex's `hooks.json`.
        path: PathBuf,
        /// What is wrong with it.
        detail: String,
    },
    /// Codex already runs this `archer` as its MCP server `archer`, so `init --codex` left
    /// it.
    CodexMcpServerAlreadyRegistered,
    /// Codex already has an MCP server named `archer` that Archer did not register, so
    /// `init --codex` left it: it is the user's.
    CodexMcpServerTaken {
        /// Codex's `config.toml`, where the server is.
        config: PathBuf,
    },
    /// Codex has the MCP server `archer` that Archer registered for the `archer` at
    /// `command`, which is not this one. Codex offers no command that changes it, so
    /// `init --codex` left it.
    CodexMcpServerOutdated {
        /// Codex's `config.toml`, where the server is.
        config: PathBuf,
        /// The `archer` Archer registered.
        command: String,
    },
    /// Archer could not use `codex`, `because` of what went wrong, so the MCP server may or
    /// may not be registered. The user runs `command` if it is not.
    CodexUnavailable {
        /// The command that registers the server.
        command: String,
        /// What went wrong with `codex`.
        #[serde(flatten)]
        because: CodexTrouble,
    },
    /// Codex still has Archer's MCP server, which no command of Codex removes and Archer
    /// never edits Codex's configuration to remove, so `uninstall --codex` kept it and its
    /// record.
    CodexMcpServerKept {
        /// Codex's `config.toml`, where the server is.
        config: PathBuf,
    },
    /// Codex's server named `archer` no longer runs the `archer` Archer registered, so
    /// `uninstall --codex` left it, as the user's, and kept Archer's record.
    CodexMcpServerNotArchers {
        /// Codex's `config.toml`, where the server is.
        config: PathBuf,
    },
    /// Archer could not read Codex's `config.toml`, so it changed nothing about Codex's MCP
    /// servers.
    CodexConfigUnreadable {
        /// Codex's `config.toml`.
        config: PathBuf,
        /// Why.
        detail: String,
    },
    /// Codex's `config.toml` sets hooks of its own, which Codex loads beside those in
    /// `hooks.json`, with a warning.
    CodexInlineHooks {
        /// Codex's `config.toml`.
        config: PathBuf,
    },
    /// Codex's `config.toml` turns hooks off, so Codex runs none of Archer's.
    CodexHooksDisabled {
        /// Codex's `config.toml`.
        config: PathBuf,
    },
    /// Codex reads `override_file` instead of the file at `path` when it exists, so
    /// `init --codex` did not add Archer's instructions to `path`.
    CodexInstructionsOverridden {
        /// Codex's `AGENTS.md`.
        path: PathBuf,
        /// Codex's `AGENTS.override.md`.
        override_file: PathBuf,
    },
    /// Archer's instructions for Codex were already current in the file at `path`, so
    /// `init --codex` left it.
    CodexInstructionsInstalled {
        /// Codex's `AGENTS.md`.
        path: PathBuf,
    },
    /// Nobody could be asked whether to add Archer's instructions for Codex to the file at
    /// `path`, so `init --codex` left them out.
    CodexInstructionsNotAsked {
        /// Codex's `AGENTS.md`.
        path: PathBuf,
    },
    /// `uninstall --codex` left Archer's instructions in the file at `path`, and their
    /// record, because of `problem`.
    CodexInstructionsKept {
        /// Codex's `AGENTS.md`.
        path: PathBuf,
        /// Why.
        problem: InstructionsProblem,
    },
}

impl fmt::Display for Notice {
    // One arm per notice keeps each text beside its variant's name.
    #[allow(clippy::too_many_lines)]
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::AlreadyInstalled { path } => {
                write!(f, "The {} hook is already installed.", hook_name(path))
            }
            Self::Updated { path } => {
                write!(f, "Updated the {} hook to run this `archer`.", hook_name(path))
            }
            Self::HooksDirTracked { path, line } => write!(
                f,
                "{} is in a directory git tracks, so Archer left it alone. Add this line to \
                 it through your hook manager:\n    {line}",
                shown(path)
            ),
            Self::ManagedHook { path, manager, line } => {
                let manager_name = match manager {
                    HookManager::Husky => "husky",
                    HookManager::HuskyLegacy => "husky 4",
                    HookManager::PreCommit => "pre-commit",
                    HookManager::Lefthook => "lefthook",
                };
                write!(
                    f,
                    "The {hook} hook belongs to {manager_name}, so Archer left it alone. Add \
                     this line to {place}:\n    {line}",
                    hook = hook_name(path),
                    place = escape::for_display(&manager.where_to_add(path)),
                )
            }
            Self::NotRunnable { path } => write!(
                f,
                "{} is not executable, so git does not run it, and Archer left it alone. Make \
                 it executable to keep it, or delete it, then run `archer init` again.",
                shown(path)
            ),
            Self::Edited { path } => write!(
                f,
                "Kept {}: it changed after `archer init`. Delete it yourself if you do not \
                 need it.",
                shown(path)
            ),
            Self::ClaudeHooksInstalled { path } => {
                write!(f, "Archer's Claude Code hooks are already in {}.", shown(path))
            }
            Self::SettingsTracked { path, hooks } => write!(
                f,
                "{} is tracked by git, so Archer left it alone: hooks added there would reach \
                 everyone who clones the repository. To have them yourself, add this to \
                 ~/.claude/settings.json, where they act only in repositories where Archer \
                 is installed:\n{}",
                shown(path),
                hooks
                    .trim_end()
                    .lines()
                    .map(|line| format!("    {line}"))
                    .collect::<Vec<_>>()
                    .join("\n")
            ),
            Self::SettingsNotReplaceable { path, detail } => write!(
                f,
                "Left {} alone: {}. Add Archer's hooks to it by hand, as docs/agents.md shows.",
                shown(path),
                escape::for_display(detail)
            ),
            Self::SimilarClaudeHook { path, event, command } => write!(
                f,
                "{} already runs `{}` for {}, which looks like Archer's hook, so Archer added \
                 none there; `archer uninstall` leaves that one in place.",
                shown(path),
                escape::for_display(command),
                event.hook_event_name()
            ),
            Self::SimilarCodexHook { path, event, command } => write!(
                f,
                "{} already runs `{}` for {}, which looks like Archer's hook, so Archer added \
                 none there; `archer uninstall --codex` leaves that one in place.",
                shown(path),
                escape::for_display(command),
                event.hook_event_name()
            ),
            Self::ClaudeHooksKept { path, detail } => write!(
                f,
                "Left Archer's hooks in {}: {}. Fix it, then run `archer uninstall` again.",
                shown(path),
                escape::for_display(detail)
            ),
            Self::OriginalTaken { from, to } => write!(
                f,
                "Left your hook at {}: something else is at {}. Move it back yourself once \
                 that is sorted out.",
                shown(to),
                shown(from)
            ),
            Self::ArcherNotOnPath => f.write_str(
                "There is no `archer` on your PATH, so Claude Code cannot run Archer's hooks \
                 until there is. Install Archer on your PATH, or add its directory to PATH.",
            ),
            Self::McpServerAlreadyRegistered { .. } => {
                f.write_str("Archer's MCP server is already registered with Claude Code.")
            }
            Self::McpServerTaken { dir, command } => write!(
                f,
                "Claude Code already has an MCP server named archer{}, so Archer left it. To \
                 use this Archer's, remove that one with `claude mcp remove archer` in {}, then \
                 run `archer init` again.",
                runs(command),
                shown(dir)
            ),
            Self::McpServerInProject { path, command } => write!(
                f,
                "{} defines an MCP server named archer, or Archer cannot read it to tell, so \
                 Archer registered none of its own and ran no `claude`, which would start that \
                 server to check it. To use this Archer's server in its place, for you alone, \
                 run this beside it:\n    {}",
                shown(path),
                escape::for_display(command)
            ),
            Self::McpServerChanged { dir, command } => write!(
                f,
                "Left Claude Code's MCP server archer in {}: it was changed after `archer \
                 init`{}. Remove it with `claude mcp remove archer` there if you do not need it.",
                shown(dir),
                runs(command)
            ),
            Self::ClaudeNotFound { dir, command } => write!(
                f,
                "There is no `claude` on your PATH, so Archer changed nothing in Claude Code. \
                 Run this in {} once there is:\n    {}",
                shown(dir),
                escape::for_display(command)
            ),
            Self::ClaudeTimedOut { dir, command } => write!(
                f,
                "`claude` did not finish in time, so Archer stopped it, and Claude Code's MCP \
                 servers may or may not have changed. {}",
                CheckByHand { dir, command }
            ),
            Self::ClaudeFailed { dir, command, detail } => write!(
                f,
                "`claude` failed: {}. Claude Code's MCP servers may or may not have changed. {}",
                escape::for_display(detail),
                CheckByHand { dir, command }
            ),
            Self::McpServerUnverified { dir, command, because } => {
                match because {
                    Unverified::ServerInProject { path } => write!(
                        f,
                        "{} defines an MCP server named archer, or Archer cannot read it to \
                         tell, so Archer ran no `claude`, which would start that server to \
                         check it.",
                        shown(path)
                    )?,
                    Unverified::NoClaude => f.write_str("There is no `claude` on your PATH.")?,
                    Unverified::TimedOut => {
                        f.write_str("`claude` did not finish in time, so Archer stopped it.")?;
                    }
                    Unverified::ClaudeFailed { detail } => {
                        write!(f, "`claude` failed: {}.", escape::for_display(detail))?;
                    }
                }
                write!(
                    f,
                    " Archer could not check its MCP server, so it kept it and its record. If \
                     the server is still there, run this in {}:\n    {}\nIf it is already \
                     gone, or the repository has moved, run `archer uninstall --forget-mcp`.",
                    shown(dir),
                    escape::for_display(command)
                )
            }
            Self::WorktreeUnreachable { worktree } => write!(
                f,
                "Archer could not find {worktree}, which git still lists, so it kept what it \
                 recorded there and the lines in info/exclude that keep its files out of git. \
                 Run `archer uninstall` in it. If it no longer exists, run `git worktree prune` \
                 first; `archer uninstall --forget-mcp` drops the record of its MCP server."
            ),
            Self::InstructionsNotArchers { path } => write!(
                f,
                "Archer's instructions are already in {}, but Archer did not write them, so it \
                 left them, and `archer uninstall` will leave them too.",
                shown(path)
            ),
            Self::InstructionsInstalled { path } => {
                write!(f, "Archer's instructions for Claude Code are already in {}.", shown(path))
            }
            Self::InstructionsNotAsked { path } => write!(
                f,
                "Archer did not add its instructions for Claude Code to {}, because it could \
                 not ask you. Run `archer init --instructions` to add them.",
                shown(path)
            ),
            Self::InstructionsLeftAlone { path, problem } => write!(
                f,
                "Left {} alone: {problem}. docs/agents.md shows Archer's instructions, to add \
                 by hand.",
                shown(path)
            ),
            Self::ExcludeKept { line, path } => write!(
                f,
                "Left {} in the exclude file: {} is still there, with text that is not \
                 Archer's, so git keeps ignoring it. Remove the line yourself if you want git \
                 to see the file.",
                line.as_str(),
                shown(path)
            ),
            Self::InstructionsKept { path, problem } => write!(
                f,
                "Left Archer's instructions in {}: {problem}. Fix it, then run `archer \
                 uninstall` again, or remove them yourself.",
                shown(path)
            ),
            Self::NotesKept { command } => write!(
                f,
                "Left the notes of Archer's reviews in {ARCHER_NOTES_REF}, which `git log \
                 --notes=archer` shows. To delete them, run:\n    {command}"
            ),
            Self::CodexNotSetUp => f.write_str(
                "Codex is on your PATH. Run `archer init --codex` to give it Archer's hooks, MCP \
                 server and instructions, which act in every repository where Archer is \
                 installed.",
            ),
            Self::CodexKept => f.write_str(
                "Left Archer's hooks, MCP server and instructions in Codex, which act only in \
                 repositories where Archer is installed. Run `archer uninstall --codex` to \
                 remove them.",
            ),
            Self::CodexHooksInstalled { path } => {
                write!(f, "Archer's Codex hooks are already in {}.", shown(path))
            }
            Self::CodexHooksToTrust { path } => write!(
                f,
                "Codex runs the hooks in {} only once you trust them: open /hooks in Codex and \
                 trust Archer's. It asks again after a hook changes.",
                shown(path)
            ),
            Self::CodexHooksKept { path, detail } => write!(
                f,
                "Left Archer's hooks in {}: {}. Fix it, then run `archer uninstall --codex` \
                 again.",
                shown(path),
                escape::for_display(detail)
            ),
            Self::CodexMcpServerAlreadyRegistered => {
                f.write_str("Archer's MCP server is already registered with Codex.")
            }
            Self::CodexMcpServerTaken { config } => write!(
                f,
                "Codex already has an MCP server named archer, so Archer left it. To use this \
                 Archer's, remove the [mcp_servers.archer] table from {}, then run `archer \
                 init --codex` again.",
                shown(config)
            ),
            Self::CodexMcpServerOutdated { config, command } => write!(
                f,
                "Codex's MCP server archer runs the `archer` Archer registered at {}, not this \
                 one, and Codex has no command that changes it. Remove the [mcp_servers.archer] \
                 table from {}, then run `archer init --codex` again.",
                escape::for_display(command),
                shown(config)
            ),
            Self::CodexUnavailable { command, because } => {
                write!(f, "{because} ")?;
                if *because == CodexTrouble::NoCodex {
                    f.write_str("Archer did not register its MCP server with Codex. Run this once there is:")?;
                } else {
                    f.write_str(
                        "Codex's MCP servers may or may not have changed. Run `codex mcp list` to \
                         see, and this if it lists no archer:",
                    )?;
                }
                write!(f, "\n    {}", escape::for_display(command))
            }
            Self::CodexMcpServerKept { config } => write!(
                f,
                "Left Archer's MCP server in Codex, which has no command that removes one. \
                 Remove the [mcp_servers.archer] table from {} yourself, then run `archer \
                 uninstall --codex` again to drop its record, or `archer uninstall --codex \
                 --forget-mcp`.",
                shown(config)
            ),
            Self::CodexMcpServerNotArchers { config } => write!(
                f,
                "Codex's MCP server named archer in {} no longer runs the `archer` Archer \
                 registered, so Archer left it as yours. Run `archer uninstall --codex \
                 --forget-mcp` to drop Archer's record of it.",
                shown(config)
            ),
            Self::CodexConfigUnreadable { config, detail } => write!(
                f,
                "Archer cannot read {}: {}, so it left Codex's MCP servers as they are. Fix it, \
                 then run the command again.",
                shown(config),
                escape::for_display(detail)
            ),
            Self::CodexInlineHooks { config } => write!(
                f,
                "{} sets hooks of its own as well, so Codex loads both those and hooks.json, \
                 and warns about it.",
                shown(config)
            ),
            Self::CodexHooksDisabled { config } => write!(
                f,
                "{} turns hooks off ([features] hooks = false), so Codex runs none of Archer's \
                 until you turn them on.",
                shown(config)
            ),
            Self::CodexInstructionsOverridden { path, override_file } => write!(
                f,
                "Codex reads {} instead of {} while it exists, so Archer did not add its \
                 instructions to {}. Copy them into {} yourself if you want them; \
                 docs/agents.md shows them.",
                shown(override_file),
                shown(path),
                shown(path),
                shown(override_file)
            ),
            Self::CodexInstructionsInstalled { path } => {
                write!(f, "Archer's instructions for Codex are already in {}.", shown(path))
            }
            Self::CodexInstructionsNotAsked { path } => write!(
                f,
                "Archer did not add its instructions for Codex to {}, because it could not ask \
                 you. Run `archer init --codex --instructions` to add them.",
                shown(path)
            ),
            Self::CodexInstructionsKept { path, problem } => write!(
                f,
                "Left Archer's instructions in {}: {problem}. Fix it, then run `archer \
                 uninstall --codex` again, or remove them yourself.",
                shown(path)
            ),
        }
    }
}

/// One thing a command did or reported.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Entry<C> {
    /// A change it made or undid.
    Change(C),
    /// Anything else it has to say.
    Notice(Notice),
}

/// What [`init`] or [`uninstall`] did, in order: one hook after the other for `init`, each
/// a [`Change`], and newest change first for `uninstall`, each [`Undone`]. It serializes
/// as `{"changes": […], "notices": […]}`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Report<C> {
    entries: Vec<Entry<C>>,
}

impl<C> Default for Report<C> {
    fn default() -> Self {
        Self { entries: Vec::new() }
    }
}

impl<C: Clone> Report<C> {
    /// Everything the command did or reported, in order.
    #[must_use]
    pub fn entries(&self) -> &[Entry<C>] {
        &self.entries
    }

    fn changes(&self) -> Vec<C> {
        self.entries
            .iter()
            .filter_map(|entry| match entry {
                Entry::Change(change) => Some(change.clone()),
                Entry::Notice(_) => None,
            })
            .collect()
    }

    fn notices(&self) -> Vec<Notice> {
        self.entries
            .iter()
            .filter_map(|entry| match entry {
                Entry::Notice(notice) => Some(notice.clone()),
                Entry::Change(_) => None,
            })
            .collect()
    }

    fn change(&mut self, change: C) {
        self.entries.push(Entry::Change(change));
    }

    /// Adds `notice` after everything reported so far.
    pub fn notice(&mut self, notice: Notice) {
        self.entries.push(Entry::Notice(notice));
    }
}

impl<C: Clone + Serialize> Serialize for Report<C> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut report = serializer.serialize_struct("Report", 2)?;
        report.serialize_field("changes", &self.changes())?;
        report.serialize_field("notices", &self.notices())?;
        report.end()
    }
}

/// Why [`init`] or [`uninstall`] stopped.
#[derive(Debug, thiserror::Error)]
pub enum InstallError {
    /// Git could not say where the hooks go or what it tracks.
    #[error(transparent)]
    Git(#[from] GitError),
    /// The directory git runs hooks from does not exist.
    #[error(
        "the hooks directory {} does not exist; create it, or set core.hooksPath to a \
         directory that does",
        shown(path)
    )]
    NoHooksDir {
        /// The directory.
        path: PathBuf,
    },
    /// The directory git runs hooks from is outside this repository, so other repositories
    /// use it too.
    #[error(
        "the hooks directory {dir} is outside this repository, so Archer's hooks there would \
         run for every repository that uses it; Archer installs nothing there. To have this \
         repository report its commits, add `{commit}` to its post-commit hook and \
         `{rewrite}` to its post-rewrite hook",
        dir = shown(path),
        commit = Hook::PostCommit.manual_line(),
        rewrite = Hook::PostRewrite.manual_line()
    )]
    SharedHooksDir {
        /// The directory.
        path: PathBuf,
    },
    /// Someone else's hook is in place and the path Archer would move it to is taken.
    #[error(
        "{hook} is not Archer's hook, and {chained} already exists, so Archer has nowhere to \
         move it; merge or remove {chained}, then run `archer init` again",
        hook = shown(hook),
        chained = shown(chained)
    )]
    ChainedHookTaken {
        /// The hook in place.
        hook: PathBuf,
        /// Where Archer would move it.
        chained: PathBuf,
    },
    /// The install manifest is not one Archer can use.
    #[error(
        "the install manifest {} cannot be used: {detail}; restore it, or undo what \
         `archer init` changed by hand",
        shown(path)
    )]
    BadManifest {
        /// The manifest.
        path: PathBuf,
        /// What is wrong with it.
        detail: String,
    },
    /// The Claude Code settings file, or its directory, is not one Archer can change
    /// safely.
    #[error(
        "Archer cannot add its hooks to {}: {}; fix it, then run `archer init` again",
        shown(path),
        escape::for_display(detail)
    )]
    BadSettings {
        /// The settings file, or the `.claude` directory when that is the problem.
        path: PathBuf,
        /// What is wrong with it.
        detail: String,
    },
    /// The user-level install manifest, which records what `archer init --codex` added to
    /// Codex, is not one Archer can use.
    #[error(
        "the user-level install manifest {} cannot be used: {detail}; restore it, or undo \
         what `archer init --codex` changed by hand",
        shown(path)
    )]
    BadUserManifest {
        /// The manifest.
        path: PathBuf,
        /// What is wrong with it.
        detail: String,
    },
    /// Codex's `hooks.json`, or Codex's folder, is not one Archer can change safely.
    #[error(
        "Archer cannot add its hooks to {}: {}; fix it, then run `archer init --codex` again",
        shown(path),
        escape::for_display(detail)
    )]
    BadCodexHooks {
        /// Codex's `hooks.json`, or Codex's folder when that is the problem.
        path: PathBuf,
        /// What is wrong with it.
        detail: String,
    },
    /// Where Codex keeps its files cannot be told.
    #[error("Archer cannot tell where Codex keeps its files: {detail}")]
    NoCodexHome {
        /// Why.
        detail: String,
    },
    /// The user-level manifest records changes to a Codex folder other than the one this
    /// run would use.
    #[error(
        "Archer's records of what it added to Codex are for {recorded}, not {current}, the \
         Codex folder this run would use; run it again with CODEX_HOME={recorded}, or, to set \
         Codex up in {current}, run `archer uninstall --codex` with CODEX_HOME={recorded} first",
        recorded = shown(recorded),
        current = shown(current)
    )]
    OtherCodexHome {
        /// The Codex folder the manifest records.
        recorded: PathBuf,
        /// The Codex folder this run would use.
        current: PathBuf,
    },
    /// Archer's own state directory, which holds the user-level manifest, cannot be used.
    #[error(transparent)]
    Paths(#[from] PathsError),
    /// The worktree's git directory is not where git keeps a worktree's, so Archer cannot
    /// name the worktree in its manifest.
    #[error(
        "the git directory {} of this worktree is not where git keeps worktrees, so Archer \
         cannot record it; run `archer init` from the main worktree or a linked one",
        shown(git_dir)
    )]
    UnknownWorktree {
        /// The worktree's git directory.
        git_dir: PathBuf,
    },
    /// A file operation failed.
    #[error("could not {action} {}", shown(path))]
    Io {
        /// What was being done, phrased to follow "could not".
        action: &'static str,
        /// The file or directory involved.
        path: PathBuf,
        /// The underlying error.
        #[source]
        source: io::Error,
    },
}

/// Installs Archer's git hooks in `repo`, so that they run the `archer` at `archer`, then
/// its Claude Code hooks in the worktree's personal settings, registers its MCP server for
/// the worktree with the `claude` on `mcp`, a search path, unless it is `None`, when Claude
/// Code's MCP servers are left as they are, and adds its instructions for Claude Code
/// to the worktree's `CLAUDE.local.md` as `instructions` says. Each change is recorded in
/// the manifest. A git hook already installed is left as it is, unless it is unchanged but
/// out of date, when it is rewritten. A settings or instructions file Archer creates is
/// excluded from git unless git already ignores it, and one git tracks is left alone.
///
/// Nothing is changed for a git hook that a hook manager owns, that git does not run, or
/// that is in a directory git tracks, for an MCP server named `archer` that runs something
/// else, or when `claude` is missing, fails or runs past its time limit; the report says
/// why, and what to do instead.
///
/// # Errors
///
/// [`InstallError::SharedHooksDir`], [`InstallError::ChainedHookTaken`],
/// [`InstallError::NoHooksDir`] or [`InstallError::BadSettings`] before anything is
/// changed. [`InstallError::Io`] when a file cannot be changed, after the changes before it
/// were made and recorded; [`uninstall`] undoes them.
pub fn init(
    repo: &Repo,
    archer: &Path,
    mcp: Option<&OsStr>,
    instructions: Instructions,
) -> Result<Report<Change>, InstallError> {
    init_within(repo, archer, mcp.map(AgentCli::on), instructions)
}

fn init_within(
    repo: &Repo,
    archer: &Path,
    claude: Option<AgentCli<'_>>,
    instructions: Instructions,
) -> Result<Report<Change>, InstallError> {
    let hooks_dir = hooks_dir(repo)?;
    if !hooks_dir.starts_with(repo.common_dir()) && !hooks_dir.starts_with(repo.worktree()) {
        return Err(InstallError::SharedHooksDir { path: hooks_dir });
    }
    let tracked = repo.tracks(&hooks_dir)?;
    let mut manifest =
        Manifest::open(&paths::install_dir(repo.common_dir()), || current_hooks_dir(repo))?;
    let installed =
        install_all(&mut manifest, repo, &hooks_dir, tracked, archer, claude, instructions);
    let closed = manifest.close();
    let report = installed?;
    closed?;
    Ok(report)
}

/// Whether [`init`] would write Archer's instructions for Claude Code to the worktree of
/// `repo` if allowed: they are missing or out of date, and the file is one Archer can
/// change. It only reads, so that the caller can ask the user first.
///
/// # Errors
///
/// [`InstallError::Io`] or [`InstallError::Git`] when the file cannot be read or git cannot
/// say whether it tracks it.
pub fn would_add_instructions(repo: &Repo) -> Result<bool, InstallError> {
    claude::instructions::would_write(repo)
}

/// The personal Claude Code settings file of `worktree`, where `init` adds Archer's hooks.
#[must_use]
pub fn claude_settings(worktree: &Path) -> PathBuf {
    claude::settings_path(worktree)
}

/// The personal instructions file for Claude Code of `worktree`, where `init` adds Archer's
/// instructions.
#[must_use]
pub fn claude_instructions(worktree: &Path) -> PathBuf {
    claude::instructions::path(worktree)
}

/// The file of `repo` where `init` adds the lines that keep the files it created out of git.
#[must_use]
pub fn exclude_file(repo: &Repo) -> PathBuf {
    claude::exclude_path(repo)
}

/// Whether Archer is installed in `repo`: `init` finished there, and `uninstall` has not
/// run since. What `uninstall` left, such as a line in `info/exclude` or an MCP server it
/// could not check, does not count, and neither does what an `init` that stopped part way
/// did. It only reads, and takes no lock, so that an agent's hook can afford to ask.
///
/// # Errors
///
/// [`InstallError::BadManifest`] when the manifest cannot be used, and
/// [`InstallError::Io`] when it cannot be read.
pub fn is_installed(repo: &Repo) -> Result<bool, InstallError> {
    let changes = manifest::load::<Change>(&paths::install_manifest(repo.common_dir()), || {
        current_hooks_dir(repo)
    })?;
    Ok(changes.contains(&Change::Installed))
}

/// The hook events Archer installs a hook for in `agent`, which `archer hook <agent>`
/// handles: none for an agent whose hooks Archer does not install.
#[must_use]
pub fn hook_events(agent: Agent) -> &'static [HookEvent] {
    match agent {
        Agent::Claude => claude::SCHEMA.events,
        Agent::Codex => codex::SCHEMA.events,
        Agent::Cursor | Agent::Gemini => &[],
    }
}

/// Checks, changing nothing, that [`init_codex`] can use the user-level manifest in `paths`'
/// state directory, and add Archer's hooks to Codex's `hooks.json` in `home` or leave it
/// alone and say why, so that a caller can refuse before it changes anything else.
///
/// # Errors
///
/// [`InstallError::BadUserManifest`], [`InstallError::OtherCodexHome`] or
/// [`InstallError::BadCodexHooks`] when it cannot, and [`InstallError::Io`] when a file
/// cannot be read.
pub fn check_codex(paths: &Paths, home: &CodexHome) -> Result<(), InstallError> {
    codex::check(paths, home)
}

/// Checks, changing nothing, that [`uninstall_codex`] can use the user-level manifest in
/// `paths`' state directory with Codex's folder `home`, so that a caller can refuse before
/// it changes anything else.
///
/// # Errors
///
/// [`InstallError::BadUserManifest`] when the manifest cannot be used,
/// [`InstallError::OtherCodexHome`] when it records changes to another Codex folder, and
/// [`InstallError::Io`] when it cannot be read.
pub fn check_codex_home(paths: &Paths, home: &CodexHome) -> Result<(), InstallError> {
    codex::check_home(paths, home)
}

/// Adds Archer's pieces to Codex, in `home`, for every repository: its hooks to `hooks.json`,
/// its MCP server through the `codex` on `mcp`, a search path, unless it is `None`, when
/// Codex's MCP servers are left as they are, and its instructions to `AGENTS.md` as
/// `instructions` says. `codex` is looked for outside `repo`, as `claude` is. Each change is
/// recorded in the user-level manifest in `paths`' state directory, which takes its own
/// lock. What is already there is left as it is, and a hook added or changed is reported
/// with the reminder that Codex runs it only once trusted.
///
/// # Errors
///
/// [`InstallError::BadUserManifest`], [`InstallError::OtherCodexHome`] or
/// [`InstallError::BadCodexHooks`] before anything is changed. [`InstallError::Io`] or
/// [`InstallError::Paths`] when a file cannot be changed, after the changes before it were
/// made and recorded; [`uninstall_codex`] undoes them.
pub fn init_codex(
    paths: &Paths,
    home: &CodexHome,
    repo: &Repo,
    archer: &Path,
    mcp: Option<&OsStr>,
    instructions: Instructions,
) -> Result<Report<UserChange>, InstallError> {
    let outside = repository_folders(Some(repo));
    codex::init(paths, home, &outside, archer, mcp.map(AgentCli::on), instructions)
}

/// Whether [`init_codex`] would write Archer's instructions to Codex's `AGENTS.md` in
/// `home` if allowed. It only reads, so that the caller can ask the user first.
///
/// # Errors
///
/// [`InstallError::Io`] when the file cannot be read.
pub fn would_add_codex_instructions(home: &CodexHome) -> Result<bool, InstallError> {
    codex::instructions::would_write(home)
}

/// Undoes what the user-level manifest in `paths`' state directory records, newest first:
/// Archer's hooks, told by their command, from Codex's `hooks.json` in `home`, and its
/// instructions from between their markers. Codex has no command that removes an MCP
/// server, and Archer never writes Codex's `config.toml`, so Archer's server is only looked
/// for there: its record goes once Codex has no server named `archer`, and stays, with a
/// notice, while it has one or the file cannot be read. With `forget_mcp`, the record is
/// dropped without looking.
///
/// # Errors
///
/// [`InstallError::BadUserManifest`] when the manifest cannot be used,
/// [`InstallError::OtherCodexHome`], before anything changes, when it records changes to
/// another Codex folder, and [`InstallError::Io`] when a file cannot be inspected or
/// changed. What was undone before that stays undone and out of the manifest.
pub fn uninstall_codex(
    paths: &Paths,
    home: &CodexHome,
    forget_mcp: bool,
) -> Result<Report<UserUndone>, InstallError> {
    codex::uninstall_all(paths, home, forget_mcp)
}

/// Whether the user-level manifest in `paths`' state directory records anything Archer added
/// to Codex. It only reads, and takes no lock.
///
/// # Errors
///
/// [`InstallError::BadUserManifest`] when the manifest cannot be used, and
/// [`InstallError::Io`] when it cannot be read.
pub fn codex_installed(paths: &Paths) -> Result<bool, InstallError> {
    codex::installed(paths)
}

/// Whether there is a `codex` in the folders of `search_path` outside `repo`, where
/// [`init_codex`] would look for it.
#[must_use]
pub fn codex_on_path(repo: &Repo, search_path: &OsStr) -> bool {
    let outside = repository_folders(Some(repo));
    process::find_program("codex", search_path, &outside).is_some()
}

/// The folders of `repo` where it could plant a program Archer would run: its worktree, its
/// git directory, and its main worktree.
fn repository_folders(repo: Option<&Repo>) -> Vec<&Path> {
    let Some(repo) = repo else {
        return Vec::new();
    };
    let common = repo.common_dir();
    let mut folders = vec![repo.worktree(), common];
    folders.extend(common.parent().filter(|_| common.ends_with(".git")));
    folders
}

/// Undoes what the manifest records, newest first, saving the manifest after each change,
/// and removes the manifest once nothing is left in it. A file that changed since, or that
/// cannot go back because its place is taken, is kept, reported, and stays in the
/// manifest. A file or worktree that is already gone is dropped from it.
///
/// Archer's Claude Code hooks, told by their command, are removed from the settings of
/// every recorded worktree that still exists, and from this worktree's even when it is not
/// recorded. Nothing else in a settings file changes. Archer's MCP server is removed through
/// the `claude` on `search_path`, only while it still runs the `archer` Archer registered,
/// and Archer's instructions only from between their markers. The notes Archer wrote in
/// `refs/notes/archer` stay, with a [`Notice::NotesKept`] that says how to delete them.
///
/// # Errors
///
/// [`InstallError::BadManifest`] when the manifest cannot be read or records a file other
/// than Archer's hooks in the hooks directory, and [`InstallError::Io`] when a file cannot
/// be inspected, removed or moved. What was undone before that stays undone and out of the
/// manifest, and running `uninstall` again finishes the rest.
pub fn uninstall(repo: &Repo, mcp: Option<&OsStr>) -> Result<Report<Undone>, InstallError> {
    let mut report = uninstall_within(repo, mcp.map(AgentCli::on))?;
    // The notes are the user's record of past reviews, so they go only when the user says.
    if repo.resolve_commit(ARCHER_NOTES_REF).is_ok() {
        let command = format!("git update-ref -d {ARCHER_NOTES_REF}");
        report.notice(Notice::NotesKept { command });
    }
    Ok(report)
}

fn uninstall_within(
    repo: &Repo,
    claude: Option<AgentCli<'_>>,
) -> Result<Report<Undone>, InstallError> {
    let manifest_path = paths::install_manifest(repo.common_dir());
    if metadata_if_exists(&manifest_path)?.is_none() {
        return Ok(Report::default());
    }
    let mut manifest =
        Manifest::open(&paths::install_dir(repo.common_dir()), || current_hooks_dir(repo))?;
    let undone = undo_all(&mut manifest, repo, claude);
    let closed = manifest.close();
    let report = undone?;
    closed?;
    Ok(report)
}

fn install_all(
    manifest: &mut Manifest<Change>,
    repo: &Repo,
    hooks_dir: &Path,
    tracked: bool,
    archer: &Path,
    claude: Option<AgentCli<'_>>,
    instructions: Instructions,
) -> Result<Report<Change>, InstallError> {
    claude::check(repo)?;
    let mut report = if tracked {
        let mut report = Report::default();
        for hook in Hook::ALL {
            report.notice(Notice::HooksDirTracked {
                path: hook.path(hooks_dir),
                line: hook.manual_line().to_owned(),
            });
        }
        report
    } else {
        install_hooks(manifest, repo, hooks_dir, archer)?
    };
    claude::install(manifest, repo, &mut report)?;
    if let Some(claude) = claude {
        claude::mcp::register(manifest, repo, archer, claude, &mut report)?;
    }
    claude::instructions::install(manifest, repo, instructions, &mut report)?;
    if !manifest.changes().contains(&Change::Installed) {
        manifest.record(Change::Installed)?;
    }
    Ok(report)
}

fn install_hooks(
    manifest: &mut Manifest<Change>,
    repo: &Repo,
    hooks_dir: &Path,
    archer: &Path,
) -> Result<Report<Change>, InstallError> {
    let dir = &HooksDir::of(repo, hooks_dir)?;
    let mut plans = Vec::new();
    for hook in Hook::ALL {
        let recorded = last_wrote(manifest, hook, dir).map(|(_, hash)| hash);
        let expected = hook.script(archer, has_moved(manifest, hook, dir));
        plans.push((hook, hook::plan(hooks_dir, hook, &expected, recorded.as_ref())?));
    }

    let mut report = Report::default();
    for (hook, plan) in plans {
        let path = hook.path(hooks_dir);
        match plan {
            Plan::Installed => report.notice(Notice::AlreadyInstalled { path }),
            Plan::NotRunnable => report.notice(Notice::NotRunnable { path }),
            Plan::Managed(manager) => report.notice(Notice::ManagedHook {
                path,
                manager,
                line: hook.manual_line().to_owned(),
            }),
            Plan::Refresh => {
                if let Some((index, old)) = last_wrote(manifest, hook, dir) {
                    let script = hook.script(archer, has_moved(manifest, hook, dir));
                    manifest.set_hash(index, ContentHash::of(&script))?;
                    if let Err(error) = hook::replace(&path, &script) {
                        // The hook is as it was, so its record should be too; a record left
                        // with the new hash only makes `uninstall` keep the hook.
                        let _ = manifest.set_hash(index, old);
                        return Err(error);
                    }
                    report.notice(Notice::Updated { path });
                }
            }
            Plan::Write => {
                forget_wrote(manifest, hook, dir)?;
                let script = hook.script(archer, has_moved(manifest, hook, dir));
                let change = Change::Wrote {
                    hook,
                    hooks_dir: dir.clone(),
                    blake3: ContentHash::of(&script),
                };
                make(change, manifest, &mut report, || hook::write(&path, &script))?;
            }
            Plan::Chain => {
                forget_wrote(manifest, hook, dir)?;
                let aside = hook.chained_path(hooks_dir);
                let moved = Change::Moved { hook, hooks_dir: dir.clone() };
                make(moved, manifest, &mut report, || {
                    hook::move_without_replacing(&path, &aside).map_err(|source| InstallError::Io {
                        action: "move aside the hook",
                        path: path.clone(),
                        source,
                    })
                })?;
                let script = hook.script(archer, true);
                let change = Change::Wrote {
                    hook,
                    hooks_dir: dir.clone(),
                    blake3: ContentHash::of(&script),
                };
                let written = make(change, manifest, &mut report, || hook::write(&path, &script));
                if written.is_err() && hook::move_without_replacing(&aside, &path).is_ok() {
                    // The user's hook is back in place, so it keeps running. Should forgetting
                    // the move fail, `uninstall` finds nothing where the record points and
                    // drops it.
                    let _ = manifest.forget_last();
                }
                written?;
            }
        }
    }
    Ok(report)
}

/// The index and hash of the latest record of Archer writing `hook` in `dir`.
fn last_wrote(
    manifest: &Manifest<Change>,
    hook: Hook,
    dir: &HooksDir,
) -> Option<(usize, ContentHash)> {
    manifest.changes().iter().enumerate().rev().find_map(|(index, change)| match change {
        Change::Wrote { hook: wrote, hooks_dir, blake3 } if *wrote == hook && hooks_dir == dir => {
            Some((index, blake3.clone()))
        }
        _ => None,
    })
}

/// Drops the record of Archer writing `hook` in `dir`, about to be written again because
/// what is there now is not Archer's: a record left would make `uninstall` judge the hook
/// that is there then by what Archer wrote before.
fn forget_wrote(
    manifest: &mut Manifest<Change>,
    hook: Hook,
    dir: &HooksDir,
) -> Result<(), InstallError> {
    match last_wrote(manifest, hook, dir) {
        Some((index, _)) => manifest.remove(index),
        None => Ok(()),
    }
}

/// Whether the manifest says Archer moved the user's `hook` aside in `dir`.
fn has_moved(manifest: &Manifest<Change>, hook: Hook, dir: &HooksDir) -> bool {
    manifest.changes().contains(&Change::Moved { hook, hooks_dir: dir.clone() })
}

/// Records `change`, then makes it with `perform`, which either makes it or leaves things
/// as they were. When it fails, the record goes too.
fn make(
    change: Change,
    manifest: &mut Manifest<Change>,
    report: &mut Report<Change>,
    perform: impl FnOnce() -> Result<(), InstallError>,
) -> Result<(), InstallError> {
    manifest.record(change.clone())?;
    if let Err(error) = perform() {
        // The error that stopped the change matters more than one forgetting it. A record
        // left behind is of a change never made, which `uninstall` skips or reports.
        let _ = manifest.forget_last();
        return Err(error);
    }
    report.change(change);
    Ok(())
}

fn undo_all(
    manifest: &mut Manifest<Change>,
    repo: &Repo,
    claude: Option<AgentCli<'_>>,
) -> Result<Report<Undone>, InstallError> {
    // First, so that the agents' hooks stop acting here even if undoing the rest fails.
    if let Some((index, _)) = manifest.find(|change| *change == Change::Installed) {
        manifest.remove(index)?;
    }
    let mut report = Report::default();
    let current = match WorktreeId::of(repo) {
        Ok(id) => Some(id),
        Err(InstallError::UnknownWorktree { .. }) => None,
        Err(error) => return Err(error),
    };
    if let Some(current) = &current
        && recorded(manifest.changes(), PerWorktree::ClaudeHooks, current).is_none()
        && let Undo::Done(deleted) =
            claude::uninstall(&claude::staging(repo), repo.worktree(), None)?
    {
        report.change(Undone::ClaudeHooks { worktree: current.clone(), deleted });
    }
    for index in (0..manifest.changes().len()).rev() {
        match undo(&manifest.changes()[index], repo, current.as_ref(), claude)? {
            Undo::Done(undone) => {
                manifest.remove(index)?;
                report.change(undone);
            }
            Undo::Gone => manifest.remove(index)?,
            Undo::Kept(notice) => {
                // Every record of a worktree Archer cannot find says the same.
                if !report.notices().contains(&notice) {
                    report.notice(notice);
                }
            }
        }
    }
    Ok(report)
}

#[derive(Debug, PartialEq, Eq)]
enum Undo<T> {
    Done(T),
    /// There was nothing left to undo.
    Gone,
    Kept(Notice),
}

impl<T> Undo<T> {
    fn map<U>(self, done: impl FnOnce(T) -> U) -> Undo<U> {
        match self {
            Self::Done(outcome) => Undo::Done(done(outcome)),
            Self::Gone => Undo::Gone,
            Self::Kept(notice) => Undo::Kept(notice),
        }
    }
}

/// Undoes a change in the worktree `id` of `repo` with `undo`, given where it is. A
/// worktree git no longer lists has nothing left to undo; one git lists where Archer
/// cannot find it keeps the change.
fn in_worktree<T>(
    repo: &Repo,
    id: &WorktreeId,
    current: Option<&WorktreeId>,
    undo: impl FnOnce(&Path) -> Result<Undo<T>, InstallError>,
) -> Result<Undo<T>, InstallError> {
    match claude::locate(repo, id, current)? {
        Located::At(dir) => undo(&dir),
        Located::Gone => Ok(Undo::Gone),
        Located::Unreachable => {
            Ok(Undo::Kept(Notice::WorktreeUnreachable { worktree: id.clone() }))
        }
    }
}

/// Undoes a change in the hooks directory `dir` of `repo` with `undo`, given where it is
/// now.
fn in_hooks_dir<T>(
    repo: &Repo,
    dir: &HooksDir,
    current: Option<&WorktreeId>,
    undo: impl FnOnce(&Path) -> Result<Undo<T>, InstallError>,
) -> Result<Undo<T>, InstallError> {
    match dir {
        HooksDir::GitCommonDir { path } => undo(&path.under(repo.common_dir())),
        HooksDir::Worktree { worktree, path } => {
            in_worktree(repo, worktree, current, |worktree| undo(&path.under(worktree)))
        }
    }
}

fn undo(
    change: &Change,
    repo: &Repo,
    current: Option<&WorktreeId>,
    claude: Option<AgentCli<'_>>,
) -> Result<Undo<Undone>, InstallError> {
    match change {
        Change::Installed => Ok(Undo::Gone),
        Change::McpServer { worktree, command } => {
            let Some(claude) = claude else {
                return Ok(Undo::Done(claude::mcp::forgotten(worktree)));
            };
            let undo = in_worktree(repo, worktree, current, |dir| {
                Ok(claude::mcp::unregister(repo, dir, command, claude))
            })?;
            Ok(undo.map(|()| Undone::McpServer { worktree: worktree.clone() }))
        }
        Change::ClaudeInstructions { worktree, created } => {
            let undo = in_worktree(repo, worktree, current, |dir| {
                claude::instructions::uninstall(&claude::staging(repo), dir, *created)
            })?;
            Ok(undo
                .map(|deleted| Undone::ClaudeInstructions { worktree: worktree.clone(), deleted }))
        }
        Change::ClaudeHooks { worktree, created, added_keys } => {
            let undo = in_worktree(repo, worktree, current, |dir| {
                claude::uninstall(&claude::staging(repo), dir, Some((*created, added_keys)))
            })?;
            Ok(undo.map(|deleted| Undone::ClaudeHooks { worktree: worktree.clone(), deleted }))
        }
        Change::Excluded { line, created } => {
            // Text the user put in the file, such as Claude Code's memories, stays out of git
            // for as long as the file may be there.
            for (worktree, located) in claude::listed_worktrees(repo, current)? {
                match located {
                    Located::At(dir) => {
                        let path = line.file(&dir);
                        if metadata_if_exists(&path)?.is_some() {
                            return Ok(Undo::Kept(Notice::ExcludeKept { line: *line, path }));
                        }
                    }
                    Located::Gone => {}
                    Located::Unreachable => {
                        return Ok(Undo::Kept(Notice::WorktreeUnreachable { worktree }));
                    }
                }
            }
            Ok(claude::unexclude(repo, *line, *created)?
                .map(|deleted| Undone::Excluded { line: *line, deleted }))
        }
        Change::Wrote { hook, hooks_dir, blake3 } => {
            let undo = in_hooks_dir(repo, hooks_dir, current, |dir| {
                remove_archers_hook(&hook.path(dir), blake3)
            })?;
            Ok(undo.map(|()| Undone::Wrote { hook: *hook }))
        }
        Change::Moved { hook, hooks_dir } => {
            let undo = in_hooks_dir(repo, hooks_dir, current, |dir| {
                let (from, to) = (&hook.path(dir), &hook.chained_path(dir));
                if metadata_if_exists(to)?.is_none() {
                    return Ok(Undo::Gone);
                }
                match hook::move_without_replacing(to, from) {
                    Ok(()) => Ok(Undo::Done(())),
                    Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
                        Ok(Undo::Kept(Notice::OriginalTaken { from: from.clone(), to: to.clone() }))
                    }
                    Err(source) => {
                        Err(InstallError::Io { action: "move back", path: to.clone(), source })
                    }
                }
            })?;
            Ok(undo.map(|()| Undone::Moved { hook: *hook }))
        }
    }
}

/// Removes the hook at `path` while it holds exactly what Archer wrote, whose hash is
/// `blake3`. One that is still Archer's but changed since is kept; anything else there
/// means Archer's hook was replaced, so there is nothing left to undo.
fn remove_archers_hook(path: &Path, blake3: &ContentHash) -> Result<Undo<()>, InstallError> {
    let Some(link_metadata) = metadata_if_exists(path)? else {
        return Ok(Undo::Gone);
    };
    let is_file = match fs::metadata(path) {
        Ok(metadata) => metadata.is_file(),
        Err(error) if error.kind() == io::ErrorKind::NotFound => false,
        Err(source) => {
            return Err(InstallError::Io { action: "inspect", path: path.to_owned(), source });
        }
    };
    if !is_file {
        return Ok(Undo::Gone);
    }
    let mut content = Vec::new();
    File::open(path)
        .and_then(|file| file.take(MAX_WRITTEN_BYTES + 1).read_to_end(&mut content))
        .map_err(|source| InstallError::Io { action: "read", path: path.to_owned(), source })?;
    if !hook::is_archers(&content) {
        return Ok(Undo::Gone);
    }
    if !link_metadata.is_file() || ContentHash::of(&content) != *blake3 {
        return Ok(Undo::Kept(Notice::Edited { path: path.to_owned() }));
    }
    fs::remove_file(path).map_err(|source| InstallError::Io {
        action: "remove",
        path: path.to_owned(),
        source,
    })?;
    Ok(Undo::Done(()))
}

/// The repository's own hooks directory, in its git common directory: git's default.
const OWN_HOOKS_DIR: &str = "hooks";

/// The hooks directory git uses now, as the manifest names it, without creating it: what
/// Archer used for every git hook before its records named their hooks directory. One
/// outside the repository, as a global `core.hooksPath` set since names, cannot be it,
/// because `init` refused those then too, so the repository's own `hooks` is: removing a
/// hook there still requires Archer's header and the hash of what it wrote.
fn current_hooks_dir(repo: &Repo) -> Result<HooksDir, InstallError> {
    let path = repo.hooks_dir()?;
    let path = fs::canonicalize(&path).unwrap_or(path);
    if !path.starts_with(repo.common_dir()) && !path.starts_with(repo.worktree()) {
        return Ok(HooksDir::GitCommonDir { path: RelativeDir(OWN_HOOKS_DIR.to_owned()) });
    }
    HooksDir::of(repo, &path)
}

/// The hooks directory of `repo`, canonical, so that where it is can be told. When it is
/// the repository's own and missing, as after `git init --template=`, it is created: an
/// empty hooks directory is git's own default.
fn hooks_dir(repo: &Repo) -> Result<PathBuf, InstallError> {
    let path = repo.hooks_dir()?;
    match fs::canonicalize(&path) {
        Ok(canonical) if canonical.is_dir() => Ok(canonical),
        Ok(_) => Err(InstallError::NoHooksDir { path }),
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            let own = repo.common_dir().join(OWN_HOOKS_DIR);
            let is_own = path.file_name() == own.file_name()
                && path
                    .parent()
                    .and_then(|parent| fs::canonicalize(parent).ok())
                    .is_some_and(|parent| parent == repo.common_dir());
            if !is_own {
                return Err(InstallError::NoHooksDir { path });
            }
            fs::create_dir(&own).map_err(|source| InstallError::Io {
                action: "create the hooks directory",
                path: own.clone(),
                source,
            })?;
            Ok(own)
        }
        Err(source) => Err(InstallError::Io { action: "resolve", path, source }),
    }
}

fn metadata_if_exists(path: &Path) -> Result<Option<fs::Metadata>, InstallError> {
    match fs::symlink_metadata(path) {
        Ok(metadata) => Ok(Some(metadata)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(source) => Err(InstallError::Io { action: "inspect", path: path.to_owned(), source }),
    }
}

fn shown(path: &Path) -> String {
    escape::for_display(&path.to_string_lossy()).into_owned()
}

/// How to see what `claude` did in `dir`, and the `command` that finishes the job.
struct CheckByHand<'a> {
    dir: &'a Path,
    command: &'a str,
}

impl fmt::Display for CheckByHand<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "Run `claude mcp get archer` in {} to see, and this there if Archer's server is not \
             as it should be:\n    {}",
            shown(self.dir),
            escape::for_display(self.command)
        )
    }
}

/// The words that say a server runs `command`, or nothing when it is empty.
fn runs(command: &str) -> String {
    if command.is_empty() {
        return String::new();
    }
    format!(", which runs `{}`", escape::for_display(command))
}

fn hook_name(path: &Path) -> String {
    path.file_name().map_or_else(|| shown(path), |name| shown(Path::new(name)))
}

#[cfg(test)]
mod tests {
    use std::ffi::OsString;
    use std::fs;
    use std::os::unix::fs::PermissionsExt;
    use std::path::{Path, PathBuf};
    use std::process::{Command, Stdio};
    use std::time::{Duration, Instant};

    use tempfile::TempDir;

    use super::claude;
    use super::{
        Change, Created, Deleted, ExcludeLine, Hook, HookEvent, InstallError, Instructions,
        InstructionsProblem, Notice, Report, SettingsKey, Undone, Unverified, WorktreeId,
        claude_settings, exclude_file, init, init_within, is_installed, uninstall,
        uninstall_within, would_add_instructions,
    };
    use crate::git::Repo;
    use crate::paths;

    /// A repository beside a fake `archer` that logs its arguments and input, and a home
    /// of its own for anything the hooks run.
    struct Fixture {
        dir: TempDir,
    }

    impl Fixture {
        fn new() -> Self {
            let dir = TempDir::new().unwrap();
            let fixture = Self { dir };
            for dir in ["repo", "home", "bin", "claude-bin", "claude-state"] {
                fs::create_dir(fixture.root().join(dir)).unwrap();
            }
            write_script(
                &fixture.root().join("claude-bin/claude"),
                &FAKE_CLAUDE
                    .replace("LOG", &fixture.root().join("claude.log").display().to_string())
                    .replace("STATE", &fixture.root().join("claude-state").display().to_string()),
                0o755,
            );
            warm_up(&fixture.root().join("claude-bin/claude"));
            fs::remove_file(fixture.root().join("claude.log")).unwrap();
            let log = fixture.root().join("archer.log");
            write_script(
                &fixture.archer(),
                &format!(
                    "#!/bin/sh\n{{ printf 'archer %s\\n' \"$*\"; cat; }} >> '{}'\n",
                    log.display()
                ),
                0o755,
            );
            fixture.git(&["init", "-q", "-b", "main"]);
            // Archer's own git calls would otherwise read the user's global ignore file.
            fixture.git(&["config", "core.excludesFile", "/dev/null"]);
            fixture
        }

        fn root(&self) -> PathBuf {
            fs::canonicalize(self.dir.path()).unwrap()
        }

        fn worktree(&self) -> PathBuf {
            self.root().join("repo")
        }

        fn repo(&self) -> Repo {
            Repo::discover(&self.worktree()).unwrap()
        }

        fn hooks(&self) -> PathBuf {
            self.worktree().join(".git/hooks")
        }

        fn archer(&self) -> PathBuf {
            self.root().join("bin/archer")
        }

        fn settings(&self) -> PathBuf {
            self.worktree().join(".claude/settings.local.json")
        }

        fn exclude(&self) -> PathBuf {
            self.worktree().join(".git/info/exclude")
        }

        /// The kind of each change the manifest records.
        fn recorded(&self) -> Vec<String> {
            self.manifest().map_or_else(Vec::new, |manifest| {
                let manifest: serde_json::Value = serde_json::from_str(&manifest).unwrap();
                manifest["changes"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|change| change["kind"].as_str().unwrap().to_owned())
                    .collect()
            })
        }

        fn archer_log(&self) -> String {
            fs::read_to_string(self.root().join("archer.log")).unwrap_or_default()
        }

        fn manifest(&self) -> Option<String> {
            fs::read_to_string(paths::install_manifest(&self.worktree().join(".git"))).ok()
        }

        fn init(&self) -> Report<Change> {
            self.init_in(&self.repo(), &self.archer()).unwrap()
        }

        /// `init` in `repo` for the `archer` at `archer`, with the fake `claude`, declining
        /// the instructions.
        fn init_in(&self, repo: &Repo, archer: &Path) -> Result<Report<Change>, InstallError> {
            init(repo, archer, Some(&self.search_path()), Instructions::Decline)
        }

        fn init_with(&self, instructions: Instructions) -> Report<Change> {
            init(&self.repo(), &self.archer(), Some(&self.search_path()), instructions).unwrap()
        }

        fn uninstall(&self) -> Report<Undone> {
            self.uninstall_in(&self.repo()).unwrap()
        }

        fn uninstall_in(&self, repo: &Repo) -> Result<Report<Undone>, InstallError> {
            uninstall(repo, Some(&self.search_path()))
        }

        /// The `PATH` Archer looks for `claude` on: only the fake's folder.
        /// The `PATH` that finds the fake `claude`, and the system's tools its script runs.
        fn search_path(&self) -> OsString {
            with_system_tools(&self.root().join("claude-bin"))
        }

        /// What the fake `claude` was run with, one `<directory>|<arguments>` line a run.
        fn claude_log(&self) -> String {
            fs::read_to_string(self.root().join("claude.log")).unwrap_or_default()
        }

        /// Makes Claude Code hold a server named `archer` that runs `command` with
        /// `arguments` for the worktree at `dir`, as the fake `claude` keeps it.
        fn claude_has_server(&self, dir: &Path, command: &str, arguments: &str) {
            fs::write(
                self.claude_entry(dir),
                format!("archer:\n  Type: stdio\n  Command: {command}\n  Args: {arguments}\n"),
            )
            .unwrap();
        }

        /// Where the fake `claude` keeps the server `archer` of the worktree at `dir`.
        fn claude_entry(&self, dir: &Path) -> PathBuf {
            self.root().join("claude-state").join(dir.to_str().unwrap().replace('/', "_"))
        }

        fn instructions(&self) -> PathBuf {
            self.worktree().join("CLAUDE.local.md")
        }

        fn git(&self, args: &[&str]) -> String {
            self.git_in(&self.worktree(), args)
        }

        fn git_in(&self, dir: &Path, args: &[&str]) -> String {
            let home = self.root().join("home");
            let output = Command::new("git")
                .args(args)
                .current_dir(dir)
                .env("GIT_CONFIG_GLOBAL", "/dev/null")
                .env("GIT_CONFIG_NOSYSTEM", "1")
                .env("GIT_AUTHOR_NAME", "Ada Author")
                .env("GIT_AUTHOR_EMAIL", "ada@example.com")
                .env("GIT_COMMITTER_NAME", "Ada Author")
                .env("GIT_COMMITTER_EMAIL", "ada@example.com")
                .env("HOME", &home)
                .env("XDG_CONFIG_HOME", home.join("config"))
                .env("XDG_DATA_HOME", home.join("data"))
                .env("XDG_STATE_HOME", home.join("state"))
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "git {args:?}: {}",
                String::from_utf8_lossy(&output.stderr)
            );
            String::from_utf8(output.stdout).unwrap().trim_end().to_owned()
        }

        fn commit(&self, message: &str) -> String {
            self.git(&["commit", "-q", "--allow-empty", "-m", message]);
            self.git(&["rev-parse", "HEAD"])
        }
    }

    /// A `claude` that keeps one server per directory, prints it for `mcp get` the way
    /// Claude Code does, and logs every run.
    const FAKE_CLAUDE: &str = r#"#!/bin/sh
dir=$(pwd -P)
printf '%s|%s\n' "$dir" "$*" >> 'LOG'
entry='STATE'/$(printf %s "$dir" | tr / _)
case "$1 $2" in
"mcp get")
    [ -f "$entry" ] || { echo "No MCP server found with name: $3" >&2; exit 1; }
    cat "$entry" ;;
"mcp add")
    shift 6
    command=$1
    shift
    printf 'archer:\n  Scope: Local config\n  Type: stdio\n  Command: %s\n  Args: %s\n' "$command" "$*" > "$entry" ;;
"mcp remove")
    rm "$entry" ;;
esac
"#;

    fn write_script(path: &Path, content: &str, mode: u32) {
        fs::write(path, content).unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
    }

    /// Runs `program` once, with no arguments, through Archer's own start, which waits out
    /// Linux's "Text file busy" while a thread's fork still holds the new file open.
    fn warm_up(program: &Path) {
        // macOS can hold a new program's first run for seconds, past Archer's time limit.
        let mut command = Command::new(program);
        command.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
        crate::process::spawn(&mut command).unwrap().wait().unwrap();
    }

    fn mode(path: &Path) -> u32 {
        fs::metadata(path).unwrap().permissions().mode() & 0o777
    }

    fn git_hook_changes(report: &Report<Change>) -> Vec<Change> {
        let changes = report.changes().into_iter();
        changes
            .filter(|change| matches!(change, Change::Wrote { .. } | Change::Moved { .. }))
            .collect()
    }

    fn wrote(hook: Hook) -> impl Fn(&Change) -> bool {
        move |change| matches!(change, Change::Wrote { hook: wrote, .. } if *wrote == hook)
    }

    #[test]
    fn a_fresh_repository_gets_both_hooks_executable_and_recorded() {
        let fixture = Fixture::new();

        let report = fixture.init();

        let hooks = fixture.hooks();
        assert_eq!(report.changes().len(), 5, "{report:?}");
        assert!(wrote(Hook::PostCommit)(&report.changes()[0]), "{report:?}");
        assert!(wrote(Hook::PostRewrite)(&report.changes()[1]), "{report:?}");
        assert_eq!(report.notices(), []);
        for hook in ["post-commit", "post-rewrite"] {
            assert_eq!(mode(&hooks.join(hook)), 0o755, "{hook}");
        }
        let manifest: serde_json::Value =
            serde_json::from_str(&fixture.manifest().unwrap()).unwrap();
        assert_eq!(manifest["v"], 2);
        assert_eq!(manifest["changes"][0]["kind"], "wrote");
        assert_eq!(manifest["changes"][0]["hook"], "post-commit");
        assert_eq!(
            manifest["changes"][0]["hooks_dir"],
            serde_json::json!({"in": "git_common_dir", "path": "hooks"})
        );
    }

    #[test]
    fn a_commit_and_an_amend_run_archer_notify() {
        let fixture = Fixture::new();
        fixture.init();

        let old = fixture.commit("First");
        fixture.git(&["commit", "-q", "--amend", "--allow-empty", "-m", "Amended"]);

        let new = fixture.git(&["rev-parse", "HEAD"]);
        assert_eq!(
            fixture.archer_log(),
            format!(
                "archer notify commit\narcher notify commit\narcher notify rewrite amend\n{old} {new}\n"
            )
        );
    }

    #[test]
    fn running_init_twice_changes_nothing_the_second_time() {
        let fixture = Fixture::new();
        fixture.init();
        let manifest = fixture.manifest();
        let settings = fs::read(fixture.settings()).unwrap();
        let exclude = fs::read(fixture.exclude()).unwrap();

        let report = fixture.init();

        assert_eq!(report.changes(), []);
        assert_eq!(
            report.notices(),
            [
                Notice::AlreadyInstalled { path: fixture.hooks().join("post-commit") },
                Notice::AlreadyInstalled { path: fixture.hooks().join("post-rewrite") },
                Notice::ClaudeHooksInstalled { path: fixture.settings() },
                Notice::McpServerAlreadyRegistered { dir: fixture.worktree() },
            ]
        );
        assert_eq!(fixture.manifest(), manifest);
        assert_eq!(fs::read(fixture.settings()).unwrap(), settings);
        assert_eq!(fs::read(fixture.exclude()).unwrap(), exclude);
    }

    #[test]
    fn an_existing_post_commit_still_runs_and_is_restored_exactly_by_uninstall() {
        let fixture = Fixture::new();
        let hook = fixture.hooks().join("post-commit");
        let touched = fixture.root().join("touched");
        let original = format!("#!/bin/sh\ntouch '{}'\n", touched.display());
        write_script(&hook, &original, 0o750);

        let report = fixture.init();

        let chained = fixture.hooks().join("post-commit.archer-chained");
        assert!(
            matches!(report.changes()[0], Change::Moved { hook: Hook::PostCommit, .. }),
            "{report:?}"
        );
        fixture.commit("First");
        assert_eq!(fixture.archer_log(), "archer notify commit\n");
        assert!(touched.exists(), "the existing hook did not run");

        let report = fixture.uninstall();

        assert_eq!(report.changes().len(), 6, "{report:?}");
        assert_eq!(report.notices(), []);
        assert_eq!(fs::read_to_string(&hook).unwrap(), original);
        assert_eq!(mode(&hook), 0o750);
        assert!(!chained.exists());
        assert!(!fixture.hooks().join("post-rewrite").exists());
        assert_eq!(fixture.manifest(), None);
        assert!(!fixture.worktree().join(".git/archer").exists());
    }

    #[test]
    fn an_existing_post_rewrite_gets_the_same_input_as_archer() {
        let fixture = Fixture::new();
        let saved = fixture.root().join("rewrite-input");
        write_script(
            &fixture.hooks().join("post-rewrite"),
            &format!("#!/bin/sh\ncat > '{}'\n", saved.display()),
            0o755,
        );
        let old = fixture.commit("First");
        fixture.init();

        fixture.git(&["commit", "-q", "--amend", "--allow-empty", "-m", "Amended"]);

        let new = fixture.git(&["rev-parse", "HEAD"]);
        let pairs = format!("{old} {new}\n");
        assert_eq!(fs::read_to_string(saved).unwrap(), pairs);
        assert_eq!(
            fixture.archer_log(),
            format!("archer notify commit\narcher notify rewrite amend\n{pairs}")
        );
    }

    #[test]
    fn hooks_go_where_core_hooks_path_points_to_an_untracked_directory_in_the_worktree() {
        let fixture = Fixture::new();
        let own = fixture.worktree().join(".githooks");
        fs::create_dir(&own).unwrap();
        fixture.git(&["config", "core.hooksPath", ".githooks"]);

        fixture.init();

        assert_eq!(mode(&own.join("post-commit")), 0o755);
        assert!(!fixture.hooks().join("post-commit").exists());
        fixture.commit("First");
        assert_eq!(fixture.archer_log(), "archer notify commit\n");
    }

    #[test]
    fn a_missing_hooks_directory_of_the_repository_is_created() {
        let fixture = Fixture::new();
        fs::remove_dir_all(fixture.hooks()).unwrap();

        fixture.init();

        assert_eq!(mode(&fixture.hooks().join("post-commit")), 0o755);
        fixture.uninstall();
        assert!(fixture.hooks().is_dir());
    }

    #[test]
    fn a_hooks_path_that_points_nowhere_is_an_error() {
        let fixture = Fixture::new();
        fixture.git(&["config", "core.hooksPath", ".githooks"]);

        let error = fixture.init_in(&fixture.repo(), &fixture.archer()).unwrap_err();

        assert!(matches!(error, InstallError::NoHooksDir { .. }), "{error:?}");
        assert!(!fixture.worktree().join(".githooks").exists());
        assert!(!fixture.worktree().join(".git/archer").exists());
    }

    #[test]
    fn an_unchanged_hook_for_an_archer_that_moved_is_updated() {
        let fixture = Fixture::new();
        fixture.init();
        let moved = fixture.root().join("moved-archer");
        fs::copy(fixture.archer(), &moved).unwrap();

        let report = fixture.init_in(&fixture.repo(), &moved).unwrap();

        let hook = fixture.hooks().join("post-commit");
        assert_eq!(git_hook_changes(&report), []);
        assert_eq!(report.notices()[0], Notice::Updated { path: hook.clone() });
        assert!(fs::read_to_string(&hook).unwrap().contains(moved.to_str().unwrap()));
        assert_eq!(mode(&hook), 0o755);
        assert_eq!(fixture.uninstall().notices(), []);
        assert!(!hook.exists());
    }

    #[test]
    fn an_edited_hook_for_an_archer_that_moved_is_left_alone() {
        let fixture = Fixture::new();
        fixture.init();
        let hook = fixture.hooks().join("post-commit");
        let edited = format!("{}echo mine\n", fs::read_to_string(&hook).unwrap());
        fs::write(&hook, &edited).unwrap();

        let report =
            fixture.init_in(&fixture.repo(), &fixture.root().join("moved-archer")).unwrap();

        assert_eq!(report.notices()[0], Notice::AlreadyInstalled { path: hook.clone() });
        assert_eq!(fs::read_to_string(&hook).unwrap(), edited);
    }

    #[test]
    fn a_symbolic_link_to_someone_elses_hook_is_chained_and_restored_as_a_link() {
        let fixture = Fixture::new();
        let touched = fixture.root().join("touched");
        let target = fixture.root().join("my-hook");
        write_script(&target, &format!("#!/bin/sh\ntouch '{}'\n", touched.display()), 0o755);
        let hook = fixture.hooks().join("post-commit");
        std::os::unix::fs::symlink(&target, &hook).unwrap();

        fixture.init();
        fixture.commit("First");
        fixture.uninstall();

        assert!(touched.exists(), "the linked hook did not run");
        assert_eq!(fs::read_link(&hook).unwrap(), target);
    }

    #[test]
    fn a_tracked_hooks_directory_is_left_alone_with_the_line_to_add() {
        let fixture = Fixture::new();
        let husky = fixture.worktree().join(".husky");
        fs::create_dir(&husky).unwrap();
        write_script(&husky.join("pre-commit"), "#!/bin/sh\n", 0o755);
        fixture.git(&["add", ".husky"]);
        fixture.commit("Add husky");
        fixture.git(&["config", "core.hooksPath", ".husky"]);

        let report = fixture.init();

        assert_eq!(git_hook_changes(&report), []);
        let Notice::HooksDirTracked { path, line } = &report.notices()[0] else {
            panic!("{report:?}");
        };
        assert_eq!(*path, husky.join("post-commit"));
        assert_eq!(line, "if command -v archer >/dev/null 2>&1; then archer notify commit; fi");
        assert_eq!(report.notices().len(), 2);
        let names: Vec<_> =
            fs::read_dir(&husky).unwrap().map(|entry| entry.unwrap().file_name()).collect();
        assert_eq!(names, ["pre-commit"]);
        assert_eq!(fixture.recorded(), ["excluded", "claude_hooks", "mcp_server", "installed"]);
    }

    #[test]
    fn init_from_a_linked_worktree_installs_in_the_shared_hooks_directory() {
        let fixture = Fixture::new();
        fixture.commit("First");
        let linked = fixture.root().join("linked");
        fixture.git(&["worktree", "add", "-q", "-b", "side", linked.to_str().unwrap()]);

        fixture.init_in(&Repo::discover(&linked).unwrap(), &fixture.archer()).unwrap();

        assert_eq!(mode(&fixture.hooks().join("post-commit")), 0o755);
        assert!(fixture.manifest().is_some());
        fixture.git_in(&linked, &["commit", "-q", "--allow-empty", "-m", "Second"]);
        assert_eq!(fixture.archer_log(), "archer notify commit\n");
    }

    #[test]
    fn uninstall_keeps_an_edited_hook_and_its_record() {
        let fixture = Fixture::new();
        fixture.init();
        let hook = fixture.hooks().join("post-commit");
        let edited = format!("{}echo mine\n", fs::read_to_string(&hook).unwrap());
        fs::write(&hook, &edited).unwrap();

        let report = fixture.uninstall();

        let hooks: Vec<Undone> = report
            .changes()
            .into_iter()
            .filter(|undone| matches!(undone, Undone::Wrote { .. } | Undone::Moved { .. }))
            .collect();
        assert_eq!(hooks, [Undone::Wrote { hook: Hook::PostRewrite }]);
        assert_eq!(report.notices(), [Notice::Edited { path: hook.clone() }]);
        assert_eq!(fs::read_to_string(&hook).unwrap(), edited);
        let again = fixture.uninstall();
        assert_eq!(again.changes(), []);
        assert_eq!(again.notices(), [Notice::Edited { path: hook }]);
    }

    #[test]
    fn uninstall_leaves_a_moved_hook_aside_when_its_place_is_taken() {
        let fixture = Fixture::new();
        let hook = fixture.hooks().join("post-commit");
        write_script(&hook, "#!/bin/sh\n", 0o755);
        fixture.init();
        fs::write(&hook, "#!/bin/sh\necho replaced\n").unwrap();

        let report = fixture.uninstall();

        let chained = fixture.hooks().join("post-commit.archer-chained");
        assert_eq!(report.notices(), [Notice::OriginalTaken { from: hook, to: chained.clone() }]);
        assert_eq!(fs::read_to_string(chained).unwrap(), "#!/bin/sh\n");
    }

    #[test]
    fn uninstall_restores_the_hooks_where_init_put_them_after_husky_took_over_the_hooks_path() {
        let fixture = Fixture::new();
        let hook = fixture.hooks().join("post-commit");
        write_script(&hook, "#!/bin/sh\necho mine\n", 0o750);
        fixture.init();
        let underscore = fixture.worktree().join(".husky/_");
        fs::create_dir_all(&underscore).unwrap();
        write_script(&underscore.join("h"), "#!/usr/bin/env sh\n", 0o755);
        let stub = "#!/usr/bin/env sh\n. \"$(dirname \"$0\")/h\"\n";
        write_script(&underscore.join("post-commit"), stub, 0o755);
        fixture.git(&["config", "core.hooksPath", ".husky/_"]);

        let report = fixture.uninstall();

        assert_eq!(report.notices(), []);
        assert!(report.changes().contains(&Undone::Moved { hook: Hook::PostCommit }), "{report:?}");
        assert_eq!(fs::read_to_string(&hook).unwrap(), "#!/bin/sh\necho mine\n");
        assert_eq!(mode(&hook), 0o750);
        assert!(!fixture.hooks().join("post-commit.archer-chained").exists());
        assert!(!fixture.hooks().join("post-rewrite").exists());
        assert_eq!(fs::read_to_string(underscore.join("post-commit")).unwrap(), stub);
        assert_eq!(fixture.manifest(), None);
    }

    #[test]
    fn hooks_in_a_hooks_path_of_the_worktree_are_removed_after_it_changes_back() {
        let fixture = Fixture::new();
        let own = fixture.worktree().join(".githooks");
        fs::create_dir(&own).unwrap();
        fixture.git(&["config", "core.hooksPath", ".githooks"]);
        fixture.init();
        fixture.git(&["config", "--unset", "core.hooksPath"]);

        let report = fixture.uninstall();

        assert_eq!(report.notices(), []);
        assert_eq!(fs::read_dir(&own).unwrap().count(), 0);
        assert_eq!(fixture.manifest(), None);
    }

    #[test]
    fn a_second_init_after_archers_hook_was_replaced_keeps_one_record_of_it() {
        let fixture = Fixture::new();
        fixture.init();
        let hook = fixture.hooks().join("post-commit");
        fs::remove_file(&hook).unwrap();
        write_script(&hook, "#!/bin/sh\necho mine\n", 0o750);

        fixture.init();
        let wrote_post_commit = fixture
            .manifest()
            .map(|manifest| manifest.matches(r#""kind":"wrote","hook":"post-commit""#).count());
        let report = fixture.uninstall();

        assert_eq!(wrote_post_commit, Some(1));
        assert_eq!(report.notices(), []);
        assert_eq!(fs::read_to_string(&hook).unwrap(), "#!/bin/sh\necho mine\n");
        assert_eq!(mode(&hook), 0o750);
        assert_eq!(fixture.manifest(), None);
    }

    #[test]
    fn a_hook_another_tool_put_in_place_of_archers_is_left_without_a_word() {
        let fixture = Fixture::new();
        fixture.init();
        let hook = fixture.hooks().join("post-commit");
        let lefthooks = "#!/bin/sh\nlefthook run post-commit \"$@\"\n";
        fs::remove_file(&hook).unwrap();
        write_script(&hook, lefthooks, 0o755);

        let report = fixture.uninstall();

        assert_eq!(report.notices(), []);
        assert!(!report.changes().contains(&Undone::Wrote { hook: Hook::PostCommit }));
        assert_eq!(fs::read_to_string(&hook).unwrap(), lefthooks);
        assert_eq!(fixture.manifest(), None);
    }

    #[test]
    fn uninstall_twice_has_nothing_to_remove_the_second_time() {
        let fixture = Fixture::new();
        fixture.init();
        fixture.uninstall();

        let report = fixture.uninstall();

        assert_eq!(report, Report::default());
    }

    #[test]
    fn a_hook_that_cannot_be_written_leaves_no_record() {
        let fixture = Fixture::new();
        let hooks = fixture.hooks();
        fs::set_permissions(&hooks, fs::Permissions::from_mode(0o555)).unwrap();
        if fs::write(hooks.join("probe"), "").is_ok() {
            // Permissions do not bind this user, as for root, so the failure cannot happen.
            fs::set_permissions(&hooks, fs::Permissions::from_mode(0o755)).unwrap();
            return;
        }

        let error = fixture.init_in(&fixture.repo(), &fixture.archer()).unwrap_err();
        fs::set_permissions(&hooks, fs::Permissions::from_mode(0o755)).unwrap();

        assert!(matches!(error, InstallError::Io { .. }), "{error:?}");
        assert!(!hooks.join("post-commit").exists());
        assert_eq!(fixture.manifest(), None);
    }

    #[test]
    fn a_taken_chained_path_is_refused_before_anything_changes() {
        let fixture = Fixture::new();
        let hook = fixture.hooks().join("post-rewrite");
        let chained = fixture.hooks().join("post-rewrite.archer-chained");
        write_script(&hook, "#!/bin/sh\necho mine\n", 0o755);
        write_script(&chained, "#!/bin/sh\necho older\n", 0o755);

        let error = fixture.init_in(&fixture.repo(), &fixture.archer()).unwrap_err();

        assert!(matches!(error, InstallError::ChainedHookTaken { .. }), "{error:?}");
        assert!(
            error.to_string().contains("post-rewrite.archer-chained already exists"),
            "{error}"
        );
        assert!(!fixture.hooks().join("post-commit").exists());
        assert_eq!(fs::read_to_string(&hook).unwrap(), "#!/bin/sh\necho mine\n");
        assert_eq!(fs::read_to_string(&chained).unwrap(), "#!/bin/sh\necho older\n");
        assert_eq!(fixture.manifest(), None);
    }

    #[test]
    fn a_manifest_archer_cannot_trust_is_refused_and_left_alone() {
        let fixture = Fixture::new();
        let manifest = paths::install_manifest(&fixture.worktree().join(".git"));
        fs::create_dir_all(manifest.parent().unwrap()).unwrap();
        let hash = "0".repeat(64);
        for (content, expected) in [
            (r#"{"v":3,"changes":[]}"#.to_owned(), "its version is not 1 or 2"),
            (
                format!(
                    r#"{{"v":2,"changes":[{{"kind":"wrote","hook":"post-commit","blake3":"{hash}"}}]}}"#
                ),
                "missing field `hooks_dir`",
            ),
            (
                format!(
                    r#"{{"v":1,"changes":[{{"kind":"wrote","hook":"post-commit","hooks_dir":{{"in":"git_common_dir","path":"hooks"}},"blake3":"{hash}","path":"/x"}}]}}"#
                ),
                "unknown field",
            ),
            (
                format!(
                    r#"{{"v":1,"changes":[{{"kind":"wrote","hook":"pre-commit","hooks_dir":{{"in":"git_common_dir","path":"hooks"}},"blake3":"{hash}"}}]}}"#
                ),
                "unknown variant `pre-commit`",
            ),
            (
                r#"{"v":1,"changes":[{"kind":"moved","hook":"../../victim"}]}"#.to_owned(),
                "unknown variant",
            ),
            (
                r#"{"v":1,"changes":[{"kind":"wrote","hook":"post-commit","hooks_dir":{"in":"git_common_dir","path":"hooks"},"blake3":"abc"}]}"#
                    .to_owned(),
                "is not a BLAKE3 hash",
            ),
            (
                r#"{"v":1,"changes":[{"kind":"deleted","hook":"post-commit"}]}"#.to_owned(),
                "unknown variant",
            ),
            (
                r#"{"v":1,"changes":[{"kind":"moved","hook":"post-commit","hooks_dir":{"in":"git_common_dir","path":"../../elsewhere"}}]}"#
                    .to_owned(),
                "is not a path inside the repository",
            ),
            (
                r#"{"v":1,"changes":[{"kind":"moved","hook":"post-commit","hooks_dir":{"in":"worktree","worktree":"main","path":"/tmp"}}]}"#
                    .to_owned(),
                "is not a path inside the repository",
            ),
        ] {
            fs::write(&manifest, &content).unwrap();

            let error = fixture.uninstall_in(&fixture.repo()).unwrap_err();

            assert!(matches!(error, InstallError::BadManifest { .. }), "{error:?}");
            assert!(error.to_string().contains(expected), "{error}");
            assert_eq!(fs::read_to_string(&manifest).unwrap(), content);
        }
    }

    #[test]
    fn a_moved_repository_still_runs_the_users_hook_and_is_cleaned_by_uninstall() {
        let fixture = Fixture::new();
        let touched = fixture.root().join("touched");
        let original = format!("#!/bin/sh\ntouch '{}'\n", touched.display());
        write_script(&fixture.hooks().join("post-commit"), &original, 0o750);
        fixture.init();
        let moved = fixture.root().join("moved");
        fs::rename(fixture.worktree(), &moved).unwrap();
        let repo = Repo::discover(&moved).unwrap();
        let hook = moved.join(".git/hooks/post-commit");

        fixture.git_in(&moved, &["commit", "-q", "--allow-empty", "-m", "First"]);
        let again = fixture.init_in(&repo, &fixture.archer()).unwrap();
        let removed = fixture.uninstall_in(&repo).unwrap();

        assert!(touched.exists(), "the chained hook did not run after the move");
        assert_eq!(again.notices()[0], Notice::AlreadyInstalled { path: hook.clone() });
        assert_eq!(removed.notices(), []);
        assert_eq!(fs::read_to_string(&hook).unwrap(), original);
        assert_eq!(mode(&hook), 0o750);
        assert!(!moved.join(".git/archer").exists());
    }

    #[test]
    fn concurrent_inits_never_lose_a_users_hook() {
        const RUNS: usize = 8;
        for _ in 0..30 {
            let fixture = Fixture::new();
            let hook = fixture.hooks().join("post-commit");
            write_script(&hook, "#!/bin/sh\necho mine\n", 0o750);
            let repo = fixture.repo();
            let start = std::sync::Barrier::new(RUNS);
            // Without a `claude`, so that the runs race over the git hooks alone.
            let no_claude = fixture.root().join("empty-bin");
            fs::create_dir(&no_claude).unwrap();

            std::thread::scope(|scope| {
                for _ in 0..RUNS {
                    scope.spawn(|| {
                        start.wait();
                        let decline = Instructions::Decline;
                        let _ =
                            init(&repo, &fixture.archer(), Some(no_claude.as_os_str()), decline);
                    });
                }
            });
            uninstall(&repo, Some(no_claude.as_os_str())).unwrap();

            assert_eq!(fs::read_to_string(&hook).unwrap(), "#!/bin/sh\necho mine\n");
            assert_eq!(mode(&hook), 0o750);
            assert!(!fixture.hooks().join("post-commit.archer-chained").exists());
            assert!(!fixture.hooks().join("post-rewrite").exists());
            assert!(!fixture.worktree().join(".git/archer").exists());
        }
    }

    #[test]
    fn an_uninstall_that_fails_halfway_keeps_only_the_records_left_to_undo() {
        let fixture = Fixture::new();
        for hook in ["post-commit", "post-rewrite"] {
            write_script(&fixture.hooks().join(hook), &format!("#!/bin/sh\necho {hook}\n"), 0o755);
        }
        fixture.init();
        let archers_post_commit = fixture.hooks().join("post-commit");
        fs::set_permissions(&archers_post_commit, fs::Permissions::from_mode(0o000)).unwrap();
        if fs::read(&archers_post_commit).is_ok() {
            // Permissions do not bind this user, as for root, so the failure cannot happen.
            return;
        }

        assert!(fixture.uninstall_in(&fixture.repo()).is_err());
        fs::set_permissions(&archers_post_commit, fs::Permissions::from_mode(0o755)).unwrap();
        let report = fixture.uninstall();

        assert_eq!(report.notices(), []);
        for hook in ["post-commit", "post-rewrite"] {
            let restored = fs::read_to_string(fixture.hooks().join(hook)).unwrap();
            assert_eq!(restored, format!("#!/bin/sh\necho {hook}\n"));
        }
        assert_eq!(fixture.manifest(), None);
    }

    #[test]
    fn a_chained_hook_runs_when_archers_hook_runs_under_another_name() {
        let fixture = Fixture::new();
        let touched = fixture.root().join("touched");
        let hook = fixture.hooks().join("post-commit");
        write_script(&hook, &format!("#!/bin/sh\ntouch '{}'\n", touched.display()), 0o755);
        fixture.init();
        let legacy = fixture.hooks().join("post-commit.legacy");
        fs::rename(&hook, &legacy).unwrap();

        let status = Command::new(&legacy).current_dir(fixture.worktree()).status().unwrap();

        assert!(status.success());
        assert!(touched.exists(), "the chained hook did not run");
    }

    #[test]
    fn a_husky_hooks_directory_is_left_to_husky() {
        let fixture = Fixture::new();
        let underscore = fixture.worktree().join(".husky/_");
        fs::create_dir_all(&underscore).unwrap();
        fs::write(underscore.join(".gitignore"), "*\n").unwrap();
        write_script(&underscore.join("h"), "#!/usr/bin/env sh\n", 0o755);
        let stub = "#!/usr/bin/env sh\n. \"$(dirname \"$0\")/h\"\n";
        write_script(&underscore.join("post-commit"), stub, 0o755);
        fixture.git(&["config", "core.hooksPath", ".husky/_"]);

        let report = fixture.init();

        assert_eq!(git_hook_changes(&report), []);
        assert_eq!(fs::read_to_string(underscore.join("post-commit")).unwrap(), stub);
        assert!(!underscore.join("post-rewrite").exists());
        assert!(!underscore.join("post-commit.archer-chained").exists());
        assert_eq!(fixture.recorded(), ["excluded", "claude_hooks", "mcp_server", "installed"]);
    }

    #[test]
    fn a_hook_another_manager_generated_is_left_to_it() {
        for marker in [
            "# File generated by pre-commit: https://pre-commit.com",
            ". \"$(dirname \"$0\")/husky.sh\"",
            "lefthook run post-commit \"$@\"",
        ] {
            let fixture = Fixture::new();
            let hook = fixture.hooks().join("post-commit");
            let content = format!("#!/bin/sh\n{marker}\n");
            write_script(&hook, &content, 0o755);

            let report = fixture.init();

            assert!(!report.changes().iter().any(wrote(Hook::PostCommit)), "{marker}: {report:?}");
            assert_eq!(fs::read_to_string(&hook).unwrap(), content, "{marker}");
            assert!(!fixture.hooks().join("post-commit.archer-chained").exists(), "{marker}");
        }
    }

    #[test]
    fn a_hooks_directory_outside_the_repository_is_refused() {
        let fixture = Fixture::new();
        let shared = fixture.root().join("global-hooks");
        fs::create_dir(&shared).unwrap();
        fixture.git(&["config", "core.hooksPath", shared.to_str().unwrap()]);

        let error = fixture.init_in(&fixture.repo(), &fixture.archer()).unwrap_err();

        assert!(error.to_string().contains(shared.to_str().unwrap()), "{error}");
        assert!(error.to_string().contains("archer notify commit"), "{error}");
        assert_eq!(fs::read_dir(&shared).unwrap().count(), 0);
        assert_eq!(fixture.manifest(), None);
    }

    #[test]
    fn a_hook_git_does_not_run_is_left_alone() {
        let fixture = Fixture::new();
        let hook = fixture.hooks().join("post-commit");
        write_script(&hook, "#!/bin/sh\necho never runs\n", 0o644);

        let report = fixture.init();

        assert!(!report.changes().iter().any(wrote(Hook::PostCommit)), "{report:?}");
        assert_eq!(fs::read_to_string(&hook).unwrap(), "#!/bin/sh\necho never runs\n");
        assert_eq!(mode(&hook), 0o644);
        assert!(!fixture.hooks().join("post-commit.archer-chained").exists());
    }

    #[test]
    fn a_symlink_to_archers_hook_counts_as_installed() {
        let fixture = Fixture::new();
        fixture.init();
        let hook = fixture.hooks().join("post-commit");
        let elsewhere = fixture.root().join("archers-hook");
        fs::rename(&hook, &elsewhere).unwrap();
        std::os::unix::fs::symlink(&elsewhere, &hook).unwrap();

        let report = fixture.init();

        assert_eq!(report.changes(), []);
        assert!(fs::symlink_metadata(&hook).unwrap().file_type().is_symlink());
        assert!(!fixture.hooks().join("post-commit.archer-chained").exists());
    }

    fn archers_settings() -> serde_json::Value {
        let events: serde_json::Map<_, _> = HookEvent::ALL
            .into_iter()
            .map(|event| {
                (
                    event.hook_event_name().to_owned(),
                    serde_json::json!([claude::SCHEMA.group(event)]),
                )
            })
            .collect();
        serde_json::json!({ "hooks": events })
    }

    fn all_keys() -> Vec<SettingsKey> {
        let mut keys = vec![SettingsKey::Hooks];
        keys.extend(HookEvent::ALL.map(SettingsKey::Event));
        keys
    }

    fn json_at(path: &Path) -> serde_json::Value {
        serde_json::from_slice(&fs::read(path).unwrap()).unwrap()
    }

    #[test]
    fn a_missing_settings_file_is_created_excluded_from_git_and_removed_with_its_directory() {
        let fixture = Fixture::new();
        let exclude = fs::read(fixture.exclude()).unwrap();

        let report = fixture.init();

        assert_eq!(claude_settings(&fixture.worktree()), fixture.settings());
        assert_eq!(exclude_file(&fixture.repo()), fixture.exclude());
        assert_eq!(json_at(&fixture.settings()), archers_settings());
        assert_eq!(
            report.changes()[2..4],
            [
                Change::Excluded { line: ExcludeLine::ClaudeSettings, created: Created::Nothing },
                Change::ClaudeHooks {
                    worktree: WorktreeId::Main,
                    created: Created::FileAndDirectory,
                    added_keys: all_keys(),
                },
            ]
        );
        assert!(
            fs::read_to_string(fixture.exclude())
                .unwrap()
                .ends_with("\n/.claude/settings.local.json\n")
        );
        assert_eq!(fixture.git(&["status", "--porcelain", "--untracked-files=all"]), "");

        let removed = fixture.uninstall();

        assert_eq!(
            removed.changes()[1..],
            [
                Undone::ClaudeHooks {
                    worktree: WorktreeId::Main,
                    deleted: Deleted::FileAndDirectory,
                },
                Undone::Excluded { line: ExcludeLine::ClaudeSettings, deleted: Deleted::Nothing },
                Undone::Wrote { hook: Hook::PostRewrite },
                Undone::Wrote { hook: Hook::PostCommit },
            ]
        );
        assert!(!fixture.worktree().join(".claude").exists());
        assert_eq!(fs::read(fixture.exclude()).unwrap(), exclude);
        assert_eq!(fixture.manifest(), None);
    }

    #[test]
    fn existing_settings_keep_every_byte_and_their_mode_through_init_and_uninstall() {
        let fixture = Fixture::new();
        fs::create_dir(fixture.worktree().join(".claude")).unwrap();
        let original = concat!(
            "{\n",
            "  \"permissions\": { \"allow\": [\"Bash(cargo test:*)\"] },\n",
            "  \"hooks\": {\n",
            "    \"Stop\": [{ \"hooks\": [{ \"type\": \"command\", \"command\": \"say done\" }] }],\n",
            "    \"PreToolUse\": [{ \"matcher\": \"Edit\", \"hooks\": [{ \"type\": \"command\", \"command\": \"lint\" }] }]\n",
            "  },\n",
            "  \"model\": \"opus\"\n",
            "}"
        );
        fs::write(fixture.settings(), original).unwrap();
        fs::set_permissions(fixture.settings(), fs::Permissions::from_mode(0o640)).unwrap();
        let exclude = fs::read(fixture.exclude()).unwrap();

        let report = fixture.init();

        let merged = json_at(&fixture.settings());
        assert_eq!(merged["model"], "opus");
        assert_eq!(merged["hooks"]["Stop"][0]["hooks"][0]["command"], "say done");
        assert_eq!(merged["hooks"]["Stop"][1], claude::SCHEMA.group(HookEvent::Stop));
        assert_eq!(merged["hooks"]["PreToolUse"].as_array().unwrap().len(), 1);
        assert_eq!(merged["hooks"]["SessionStart"], archers_settings()["hooks"]["SessionStart"]);
        assert_eq!(mode(&fixture.settings()), 0o640);
        assert_eq!(
            report.changes()[2..3],
            [Change::ClaudeHooks {
                worktree: WorktreeId::Main,
                created: Created::Nothing,
                added_keys: [
                    HookEvent::PostToolUse,
                    HookEvent::PostToolUseFailure,
                    HookEvent::UserPromptSubmit,
                    HookEvent::SessionStart,
                ]
                .map(SettingsKey::Event)
                .to_vec(),
            }]
        );
        assert_eq!(
            fs::read(fixture.exclude()).unwrap(),
            exclude,
            "only a file Archer creates is excluded"
        );

        fixture.uninstall();

        assert_eq!(fs::read_to_string(fixture.settings()).unwrap(), original);
        assert_eq!(mode(&fixture.settings()), 0o640);
    }

    #[test]
    fn an_empty_settings_object_is_kept_and_given_back_as_it_was() {
        let fixture = Fixture::new();
        fs::create_dir(fixture.worktree().join(".claude")).unwrap();
        fs::write(fixture.settings(), "{}\n").unwrap();

        fixture.init();
        assert_eq!(json_at(&fixture.settings()), archers_settings());
        fixture.uninstall();

        assert_eq!(fs::read_to_string(fixture.settings()).unwrap(), "{}\n");
    }

    #[test]
    fn settings_archer_cannot_read_are_refused_before_anything_changes() {
        for (content, expected) in [
            ("{\"a\": 1,}\n", "it is not valid JSON"),
            ("{\"hooks\": []}", "`hooks` is not an object"),
            ("{\"hooks\": {\"Stop\": {}}}", "`hooks.Stop` is not an array"),
        ] {
            let fixture = Fixture::new();
            fs::create_dir(fixture.worktree().join(".claude")).unwrap();
            fs::write(fixture.settings(), content).unwrap();

            let error = fixture.init_in(&fixture.repo(), &fixture.archer()).unwrap_err();

            assert!(matches!(error, InstallError::BadSettings { .. }), "{error:?}");
            let message = error.to_string();
            assert!(message.contains(".claude/settings.local.json"), "{message}");
            assert!(message.contains(expected), "{message}");
            assert_eq!(fs::read_to_string(fixture.settings()).unwrap(), content);
            assert!(!fixture.hooks().join("post-commit").exists());
            assert_eq!(fixture.manifest(), None);
        }
    }

    #[test]
    fn a_settings_directory_that_is_a_link_is_refused() {
        let fixture = Fixture::new();
        let elsewhere = fixture.root().join("home/.claude");
        fs::create_dir(&elsewhere).unwrap();
        std::os::unix::fs::symlink(&elsewhere, fixture.worktree().join(".claude")).unwrap();

        let error = fixture.init_in(&fixture.repo(), &fixture.archer()).unwrap_err();

        assert!(error.to_string().contains("it is not a directory"), "{error}");
        assert_eq!(fs::read_dir(&elsewhere).unwrap().count(), 0);
        assert_eq!(fixture.manifest(), None);
    }

    #[test]
    fn uninstall_keeps_what_the_user_added_beside_archers_hooks() {
        let fixture = Fixture::new();
        fixture.init();
        let mut settings = json_at(&fixture.settings());
        settings["model"] = "opus".into();
        settings["hooks"]["Stop"]
            .as_array_mut()
            .unwrap()
            .push(serde_json::json!({ "hooks": [{ "type": "command", "command": "say done" }] }));
        fs::write(fixture.settings(), settings.to_string()).unwrap();

        fixture.uninstall();

        assert_eq!(
            json_at(&fixture.settings()),
            serde_json::json!({
                "hooks": { "Stop": [{ "hooks": [{ "type": "command", "command": "say done" }] }] },
                "model": "opus"
            })
        );
        assert_eq!(fixture.recorded(), ["excluded"]);
        assert_eq!(fixture.git(&["status", "--porcelain", "--untracked-files=all"]), "");
    }

    #[test]
    fn hooks_someone_else_added_are_recorded_so_that_they_act() {
        let fixture = Fixture::new();
        fs::create_dir_all(fixture.worktree().join(".husky/_")).unwrap();
        fixture.git(&["config", "core.hooksPath", ".husky/_"]);
        fs::create_dir(fixture.worktree().join(".claude")).unwrap();
        fs::write(fixture.settings(), archers_settings().to_string()).unwrap();
        let settings = fs::read(fixture.settings()).unwrap();

        let report = fixture.init();

        assert!(
            !report.changes().iter().any(|change| matches!(change, Change::ClaudeHooks { .. }))
        );
        assert!(
            report.notices().contains(&Notice::ClaudeHooksInstalled { path: fixture.settings() })
        );
        assert_eq!(fs::read(fixture.settings()).unwrap(), settings);
        assert!(is_installed(&fixture.repo()).unwrap());
        assert_eq!(fixture.recorded(), ["claude_hooks", "mcp_server", "installed"]);
    }

    #[test]
    fn a_settings_file_created_in_an_existing_directory_leaves_the_directory() {
        let fixture = Fixture::new();
        let dir = fixture.worktree().join(".claude");
        fs::create_dir(&dir).unwrap();

        let report = fixture.init();
        let removed = fixture.uninstall();

        assert!(report.changes().contains(&Change::ClaudeHooks {
            worktree: WorktreeId::Main,
            created: Created::File,
            added_keys: all_keys(),
        }));
        assert!(
            removed.changes().contains(&Undone::ClaudeHooks {
                worktree: WorktreeId::Main,
                deleted: Deleted::File
            })
        );
        assert!(!fixture.settings().exists());
        assert!(dir.is_dir());
    }

    #[test]
    fn a_settings_directory_archer_created_stays_while_it_holds_something_else() {
        let fixture = Fixture::new();
        fixture.init();
        let dir = fixture.worktree().join(".claude");
        fs::write(dir.join("notes.md"), "mine\n").unwrap();

        let removed = fixture.uninstall();

        assert!(
            removed.changes().contains(&Undone::ClaudeHooks {
                worktree: WorktreeId::Main,
                deleted: Deleted::File
            })
        );
        assert!(!fixture.settings().exists());
        assert_eq!(fs::read_to_string(dir.join("notes.md")).unwrap(), "mine\n");
    }

    #[test]
    fn a_settings_file_git_already_ignores_is_not_excluded_again() {
        let fixture = Fixture::new();
        fs::write(fixture.worktree().join(".gitignore"), ".claude/\n").unwrap();
        let exclude = fs::read(fixture.exclude()).unwrap();

        let report = fixture.init();

        assert!(!report.changes().iter().any(|change| matches!(change, Change::Excluded { .. })));
        assert_eq!(fs::read(fixture.exclude()).unwrap(), exclude);
        assert_eq!(
            fixture.recorded(),
            ["wrote", "wrote", "claude_hooks", "mcp_server", "installed"]
        );
    }

    #[test]
    fn the_exclude_line_goes_out_exactly_even_after_a_last_line_without_a_newline() {
        let fixture = Fixture::new();
        fs::write(fixture.exclude(), "*.o\n# mine").unwrap();

        fixture.init();
        assert_eq!(
            fs::read_to_string(fixture.exclude()).unwrap(),
            "*.o\n# mine\n/.claude/settings.local.json"
        );
        fixture.uninstall();

        assert_eq!(fs::read_to_string(fixture.exclude()).unwrap(), "*.o\n# mine");
    }

    #[test]
    fn hooks_installed_from_two_worktrees_are_removed_from_both_by_one_uninstall() {
        let fixture = Fixture::new();
        fixture.commit("First");
        let linked = fixture.root().join("linked");
        fixture.git(&["worktree", "add", "-q", "-b", "side", linked.to_str().unwrap()]);
        let gone = fixture.root().join("gone");
        fixture.git(&["worktree", "add", "-q", "-b", "gone", gone.to_str().unwrap()]);
        let linked_repo = Repo::discover(&linked).unwrap();
        fixture.init();
        fixture.init_in(&linked_repo, &fixture.archer()).unwrap();
        fixture.init_in(&Repo::discover(&gone).unwrap(), &fixture.archer()).unwrap();
        fs::remove_dir_all(&gone).unwrap();
        fixture.git(&["worktree", "prune"]);

        let report = fixture.uninstall_in(&linked_repo).unwrap();

        assert_eq!(report.notices(), []);
        assert!(!linked.join(".claude").exists());
        assert!(!fixture.worktree().join(".claude").exists());
        assert!(!gone.exists());
        assert_eq!(fixture.manifest(), None);
    }

    #[test]
    fn archers_hooks_in_this_worktree_are_removed_even_when_not_recorded() {
        let fixture = Fixture::new();
        fixture.init();
        let settings = fs::read(fixture.settings()).unwrap();
        fixture.uninstall();
        fs::create_dir(fixture.worktree().join(".claude")).unwrap();
        fs::write(fixture.settings(), &settings).unwrap();
        fixture.init();
        let manifest = paths::install_manifest(&fixture.worktree().join(".git"));
        fs::write(&manifest, r#"{"v":1,"changes":[{"kind":"moved","hook":"post-commit","hooks_dir":{"in":"git_common_dir","path":"hooks"}}]}"#)
            .unwrap();

        let report = fixture.uninstall();

        assert!(report.changes().contains(&Undone::ClaudeHooks {
            worktree: WorktreeId::Main,
            deleted: Deleted::Nothing
        }));
        let without_record_of_added_keys: serde_json::Map<String, serde_json::Value> =
            HookEvent::ALL
                .into_iter()
                .map(|event| (event.hook_event_name().to_owned(), serde_json::json!([])))
                .collect();
        assert_eq!(
            json_at(&fixture.settings()),
            serde_json::json!({ "hooks": without_record_of_added_keys })
        );
    }

    #[test]
    fn records_of_changes_a_crash_cut_short_are_dropped_and_change_nothing() {
        let fixture = Fixture::new();
        let manifest = paths::install_manifest(&fixture.worktree().join(".git"));
        fs::create_dir_all(manifest.parent().unwrap()).unwrap();
        fs::write(
            &manifest,
            r#"{"v":1,"changes":[{"kind":"excluded","line":"/.claude/settings.local.json","created":"nothing"},{"kind":"claude_hooks","worktree":"main","created":"file_and_directory","added_keys":["hooks","Stop"]}]}"#,
        )
        .unwrap();
        let exclude = fs::read(fixture.exclude()).unwrap();

        let report = fixture.uninstall();

        assert_eq!(report, Report::default());
        assert_eq!(fs::read(fixture.exclude()).unwrap(), exclude);
        assert_eq!(fixture.manifest(), None);
    }

    #[test]
    fn an_uninstall_cut_short_after_restoring_the_settings_finishes_cleanly() {
        let fixture = Fixture::new();
        fs::create_dir(fixture.worktree().join(".claude")).unwrap();
        fs::write(fixture.settings(), "{\"model\": \"opus\"}").unwrap();
        fixture.init();
        // What the interrupted uninstall wrote before it could update the manifest.
        fs::write(fixture.settings(), "{\"model\": \"opus\"}").unwrap();

        let report = fixture.uninstall();

        assert!(
            !report.changes().iter().any(|undone| matches!(undone, Undone::ClaudeHooks { .. }))
        );
        assert_eq!(report.notices(), []);
        assert_eq!(fs::read_to_string(fixture.settings()).unwrap(), "{\"model\": \"opus\"}");
        assert_eq!(fixture.manifest(), None);
    }

    #[test]
    fn a_settings_file_that_became_the_users_own_is_kept_whole() {
        let fixture = Fixture::new();
        fixture.init();
        fs::write(fixture.settings(), "{}").unwrap();

        let report = fixture.uninstall();

        assert_eq!(fs::read_to_string(fixture.settings()).unwrap(), "{}");
        assert!(report.notices().contains(&Notice::ExcludeKept {
            line: ExcludeLine::ClaudeSettings,
            path: fixture.settings(),
        }));
        assert_eq!(fixture.recorded(), ["excluded"]);
    }

    #[test]
    fn uninstall_leaves_settings_it_cannot_read_and_reports_them() {
        let fixture = Fixture::new();
        fixture.init();
        fs::write(fixture.settings(), "{ broken").unwrap();

        let report = fixture.uninstall();

        let notices = report.notices();
        let [Notice::ClaudeHooksKept { path, detail }, Notice::ExcludeKept { .. }] =
            notices.as_slice()
        else {
            panic!("{report:?}");
        };
        assert_eq!(*path, fixture.settings());
        assert!(detail.starts_with("it is not valid JSON"), "{detail}");
        assert!(!fixture.hooks().join("post-commit").exists());
        assert_eq!(fs::read_to_string(fixture.settings()).unwrap(), "{ broken");
        assert_eq!(fixture.recorded(), ["excluded", "claude_hooks"]);
    }

    #[test]
    fn a_manifest_record_archer_did_not_write_is_refused() {
        let fixture = Fixture::new();
        let manifest = paths::install_manifest(&fixture.worktree().join(".git"));
        fs::create_dir_all(manifest.parent().unwrap()).unwrap();
        for content in [
            r#"{"v":1,"changes":[{"kind":"claude_hooks","worktree":"/repo","created":"nothing","added_keys":[]}]}"#,
            r#"{"v":1,"changes":[{"kind":"claude_hooks","worktree":"worktrees/..","created":"nothing","added_keys":[]}]}"#,
            r#"{"v":1,"changes":[{"kind":"claude_hooks","worktree":"worktrees/a/b","created":"nothing","added_keys":[]}]}"#,
            r#"{"v":1,"changes":[{"kind":"claude_hooks","worktree":"main","created":"nothing","added_keys":["model"]}]}"#,
            r#"{"v":1,"changes":[{"kind":"claude_hooks","worktree":"main","created":"nothing"}]}"#,
            r#"{"v":1,"changes":[{"kind":"excluded","line":"*","created":"nothing"}]}"#,
            r#"{"v":1,"changes":[{"kind":"claude_hooks","worktree":"main","created":true,"added_keys":[]}]}"#,
        ] {
            fs::write(&manifest, content).unwrap();

            let error = fixture.uninstall_in(&fixture.repo()).unwrap_err();

            assert!(matches!(error, InstallError::BadManifest { .. }), "{content}: {error:?}");
        }
    }

    /// The manifest as `archer init` wrote it before version 2: `v` 1, git hooks' records
    /// without their hooks directory, and no `installed` record. Writes it in place of
    /// `fixture`'s, and gives it.
    fn write_as_version_1(fixture: &Fixture) -> String {
        let mut manifest: serde_json::Value =
            serde_json::from_str(&fixture.manifest().unwrap()).unwrap();
        manifest["v"] = 1.into();
        let changes = manifest["changes"].as_array_mut().unwrap();
        changes.retain(|change| change["kind"] != "installed");
        for change in changes {
            change.as_object_mut().unwrap().remove("hooks_dir");
        }
        let v1 = manifest.to_string();
        fs::write(paths::install_manifest(&fixture.worktree().join(".git")), &v1).unwrap();
        v1
    }

    #[test]
    fn a_manifest_of_version_1_with_records_counts_as_installed_and_reading_it_writes_nothing() {
        let fixture = Fixture::new();
        fixture.init();
        let v1 = write_as_version_1(&fixture);

        assert!(is_installed(&fixture.repo()).unwrap());
        assert_eq!(fixture.manifest().unwrap(), v1);
    }

    #[test]
    fn init_changing_nothing_leaves_a_manifest_of_version_1_as_it_is() {
        let fixture = Fixture::new();
        fixture.init();
        let v1 = write_as_version_1(&fixture);

        let report = fixture.init();

        assert_eq!(git_hook_changes(&report), []);
        assert_eq!(fixture.manifest().unwrap(), v1);
    }

    #[test]
    fn the_next_change_writes_a_manifest_of_version_1_again_with_the_hooks_directory_git_uses() {
        let fixture = Fixture::new();
        fixture.init();
        write_as_version_1(&fixture);
        fs::remove_file(fixture.hooks().join("post-commit")).unwrap();

        let report = fixture.init();

        assert_eq!(git_hook_changes(&report).len(), 1);
        let manifest: serde_json::Value =
            serde_json::from_str(&fixture.manifest().unwrap()).unwrap();
        assert_eq!(manifest["v"], 2);
        let changes = manifest["changes"].as_array().unwrap();
        let hooks_dirs: Vec<_> = changes
            .iter()
            .filter(|change| change["kind"] == "wrote")
            .map(|change| &change["hooks_dir"])
            .collect();
        let git_hooks = serde_json::json!({ "in": "git_common_dir", "path": "hooks" });
        assert_eq!(hooks_dirs, [&git_hooks, &git_hooks]);
        assert!(changes.iter().any(|change| change["kind"] == "installed"), "{manifest}");
    }

    #[test]
    fn uninstall_undoes_what_a_manifest_of_version_1_records() {
        let fixture = Fixture::new();
        let mine = "#!/bin/sh\necho mine\n";
        write_script(&fixture.hooks().join("post-rewrite"), mine, 0o755);
        fixture.init();
        write_as_version_1(&fixture);

        fixture.uninstall();

        assert!(!fixture.hooks().join("post-commit").exists());
        assert_eq!(fs::read_to_string(fixture.hooks().join("post-rewrite")).unwrap(), mine);
        assert!(!fixture.settings().exists());
        assert_eq!(fixture.manifest(), None);
        assert!(!is_installed(&fixture.repo()).unwrap());
    }

    #[test]
    fn an_empty_manifest_of_version_1_does_not_count_as_installed() {
        let fixture = Fixture::new();
        let manifest = paths::install_manifest(&fixture.worktree().join(".git"));
        fs::create_dir_all(manifest.parent().unwrap()).unwrap();
        fs::write(&manifest, r#"{"v":1,"changes":[]}"#).unwrap();

        assert!(!is_installed(&fixture.repo()).unwrap());
    }

    #[test]
    fn a_manifest_of_version_1_holding_only_what_uninstall_left_does_not_count_as_installed() {
        let fixture = Fixture::new();
        let manifest = paths::install_manifest(&fixture.worktree().join(".git"));
        fs::create_dir_all(manifest.parent().unwrap()).unwrap();
        fs::write(
            &manifest,
            r#"{"v":1,"changes":[{"kind":"excluded","line":"/.claude/settings.local.json","created":"nothing"},{"kind":"mcp_server","worktree":"main","command":"archer mcp"}]}"#,
        )
        .unwrap();

        assert!(!is_installed(&fixture.repo()).unwrap());
    }

    #[test]
    fn a_manifest_of_version_1_is_read_and_undone_after_the_hooks_moved_outside_the_repository() {
        let fixture = Fixture::new();
        fixture.init();
        write_as_version_1(&fixture);
        let shared = fixture.root().join("shared-hooks");
        fs::create_dir(&shared).unwrap();
        fixture.git(&["config", "core.hooksPath", shared.to_str().unwrap()]);

        let installed = is_installed(&fixture.repo()).unwrap();
        fixture.uninstall();

        assert!(installed);
        assert!(!fixture.hooks().join("post-commit").exists());
        assert_eq!(fixture.manifest(), None);
    }

    #[test]
    fn is_installed_reads_the_manifest_and_creates_nothing() {
        let fixture = Fixture::new();

        assert!(!is_installed(&fixture.repo()).unwrap());
        assert!(!fixture.worktree().join(".git/archer").exists());
        fixture.init();
        assert!(is_installed(&fixture.repo()).unwrap());
        fixture.uninstall();
        assert!(!is_installed(&fixture.repo()).unwrap());
    }

    #[test]
    fn a_repository_whose_hooks_init_could_only_print_counts_as_installed_until_uninstall() {
        let fixture = Fixture::new();
        let husky = fixture.worktree().join(".husky");
        fs::create_dir(&husky).unwrap();
        write_script(&husky.join("pre-commit"), "#!/bin/sh\n", 0o755);
        fs::create_dir(fixture.worktree().join(".claude")).unwrap();
        fs::write(fixture.settings(), "{}\n").unwrap();
        fixture.git(&["add", ".husky", ".claude/settings.local.json"]);
        fixture.commit("Add husky and shared settings");
        fixture.git(&["config", "core.hooksPath", ".husky"]);
        let init_without_mcp =
            || init(&fixture.repo(), &fixture.archer(), None, Instructions::Decline).unwrap();

        let report = init_without_mcp();

        assert_eq!(report.changes(), []);
        assert_eq!(fixture.recorded(), ["installed"]);
        assert!(is_installed(&fixture.repo()).unwrap());
        init_without_mcp();
        assert_eq!(fixture.recorded(), ["installed"]);

        let undone = fixture.uninstall();

        assert_eq!(undone.changes(), []);
        assert!(!is_installed(&fixture.repo()).unwrap());
        assert!(fixture.manifest().is_none());
    }

    #[test]
    fn an_init_stopped_part_way_does_not_count_as_installed() {
        let fixture = Fixture::new();
        let claude = fixture.worktree().join(".claude");
        fs::create_dir(&claude).unwrap();
        fs::set_permissions(&claude, fs::Permissions::from_mode(0o555)).unwrap();
        if fs::write(claude.join("probe"), "").is_ok() {
            // Permissions do not bind this user, as for root, so the failure cannot happen.
            fs::set_permissions(&claude, fs::Permissions::from_mode(0o755)).unwrap();
            return;
        }

        let stopped = init(&fixture.repo(), &fixture.archer(), None, Instructions::Decline);
        fs::set_permissions(&claude, fs::Permissions::from_mode(0o755)).unwrap();

        assert!(stopped.is_err(), "{stopped:?}");
        assert!(fixture.recorded().contains(&"wrote".to_owned()), "{:?}", fixture.recorded());
        assert!(!is_installed(&fixture.repo()).unwrap());
    }

    #[test]
    fn what_uninstall_leaves_behind_does_not_count_as_installed() {
        let fixture = Fixture::new();
        fixture.init();
        let mut settings = json_at(&fixture.settings());
        settings["permissions"] = serde_json::json!({ "allow": ["Bash(cargo test)"] });
        fs::write(fixture.settings(), settings.to_string()).unwrap();
        let no_claude = fixture.root().join("empty-bin");
        fs::create_dir(&no_claude).unwrap();

        uninstall(&fixture.repo(), Some(no_claude.as_os_str())).unwrap();

        assert_eq!(fixture.recorded(), ["excluded", "mcp_server"]);
        assert!(!is_installed(&fixture.repo()).unwrap());
    }

    #[test]
    fn a_settings_file_archer_created_still_goes_after_init_adds_a_hook_back_to_it() {
        let fixture = Fixture::new();
        let exclude = fs::read(fixture.exclude()).unwrap();
        fixture.init();
        let mut settings = json_at(&fixture.settings());
        settings["hooks"].as_object_mut().unwrap().remove("Stop");
        fs::write(fixture.settings(), settings.to_string()).unwrap();
        fixture.init();

        let report = fixture.uninstall();

        assert!(
            report.changes().contains(&Undone::ClaudeHooks {
                worktree: WorktreeId::Main,
                deleted: Deleted::FileAndDirectory
            }),
            "{report:?}"
        );
        assert!(!fixture.worktree().join(".claude").exists());
        assert_eq!(fs::read(fixture.exclude()).unwrap(), exclude);
        assert_eq!(fixture.manifest(), None);
    }

    #[test]
    fn a_moved_repository_is_restored_whole_by_uninstall() {
        let fixture = Fixture::new();
        let exclude = fs::read(fixture.exclude()).unwrap();
        init(&fixture.repo(), &fixture.archer(), None, Instructions::Decline).unwrap();
        let moved = fixture.root().join("moved");
        fs::rename(fixture.worktree(), &moved).unwrap();

        let report = fixture.uninstall_in(&Repo::discover(&moved).unwrap()).unwrap();

        assert_eq!(report.notices(), []);
        assert!(!moved.join(".claude").exists());
        assert_eq!(fs::read(moved.join(".git/info/exclude")).unwrap(), exclude);
        assert!(!moved.join(".git/archer").exists());
    }

    #[test]
    fn an_unrecorded_worktrees_settings_archer_cannot_use_are_passed_over_silently() {
        let fixture = Fixture::new();
        fixture.init();
        let manifest = paths::install_manifest(&fixture.worktree().join(".git"));
        let only_a_hook = r#"{"v":1,"changes":[{"kind":"moved","hook":"post-commit","hooks_dir":{"in":"git_common_dir","path":"hooks"}}]}"#;

        fs::write(&manifest, only_a_hook).unwrap();
        fs::write(fixture.settings(), "{ broken").unwrap();
        assert_eq!(fixture.uninstall(), Report::default());
        assert_eq!(fs::read_to_string(fixture.settings()).unwrap(), "{ broken");

        fs::create_dir_all(manifest.parent().unwrap()).unwrap();
        fs::write(&manifest, only_a_hook).unwrap();
        fs::set_permissions(fixture.settings(), fs::Permissions::from_mode(0o000)).unwrap();
        if fs::read(fixture.settings()).is_ok() {
            // Permissions do not bind this user, as for root, so the failure cannot happen.
            return;
        }
        assert_eq!(fixture.uninstall(), Report::default());
    }

    #[test]
    fn a_settings_file_the_user_recreated_is_theirs_after_init_adds_to_it() {
        let fixture = Fixture::new();
        fixture.init();
        fs::remove_dir_all(fixture.worktree().join(".claude")).unwrap();
        fs::create_dir(fixture.worktree().join(".claude")).unwrap();
        fs::write(fixture.settings(), "{}").unwrap();
        fixture.init();

        fixture.uninstall();

        assert_eq!(fs::read_to_string(fixture.settings()).unwrap(), "{}");
    }

    #[test]
    fn empty_keys_the_user_had_come_back_byte_for_byte() {
        let fixture = Fixture::new();
        fs::create_dir(fixture.worktree().join(".claude")).unwrap();
        let original = "{\n  \"hooks\": {\n    \"Stop\": []\n  }\n}\n";
        fs::write(fixture.settings(), original).unwrap();

        fixture.init();
        fixture.uninstall();

        assert_eq!(fs::read_to_string(fixture.settings()).unwrap(), original);
    }

    #[test]
    fn an_exclude_file_archer_created_goes_with_its_directory() {
        let fixture = Fixture::new();
        fs::remove_dir_all(fixture.worktree().join(".git/info")).unwrap();

        fixture.init();
        assert_eq!(
            fs::read_to_string(fixture.exclude()).unwrap(),
            "/.claude/settings.local.json\n"
        );
        let removed = fixture.uninstall();

        assert!(removed.changes().contains(&Undone::Excluded {
            line: ExcludeLine::ClaudeSettings,
            deleted: Deleted::FileAndDirectory,
        }));
        assert!(!fixture.worktree().join(".git/info").exists());
    }

    #[test]
    fn an_exclude_file_archer_created_in_an_existing_directory_leaves_the_directory() {
        let fixture = Fixture::new();
        fs::remove_file(fixture.exclude()).unwrap();

        fixture.init();
        let removed = fixture.uninstall();

        assert!(removed.changes().contains(&Undone::Excluded {
            line: ExcludeLine::ClaudeSettings,
            deleted: Deleted::File,
        }));
        assert!(!fixture.exclude().exists());
        assert!(fixture.worktree().join(".git/info").is_dir());
    }

    #[test]
    fn a_settings_file_git_tracks_is_left_alone_with_the_hooks_to_add_by_hand() {
        let fixture = Fixture::new();
        fs::create_dir(fixture.worktree().join(".claude")).unwrap();
        fs::write(fixture.settings(), "{}\n").unwrap();
        fixture.git(&["add", ".claude/settings.local.json"]);
        let exclude = fs::read(fixture.exclude()).unwrap();

        let report = fixture.init();

        let notices = report.notices();
        let [Notice::SettingsTracked { path, hooks }] = notices.as_slice() else {
            panic!("{report:?}");
        };
        assert_eq!(*path, fixture.settings());
        assert_eq!(serde_json::from_str::<serde_json::Value>(hooks).unwrap(), archers_settings());
        assert_eq!(fs::read_to_string(fixture.settings()).unwrap(), "{}\n");
        assert_eq!(fs::read(fixture.exclude()).unwrap(), exclude);
        assert!(!fixture.recorded().contains(&"claude_hooks".to_owned()));
    }

    #[test]
    fn a_settings_file_a_replacement_would_not_be_faithful_to_is_left_alone() {
        let fixture = Fixture::new();
        fs::create_dir(fixture.worktree().join(".claude")).unwrap();
        fs::write(fixture.settings(), "{}").unwrap();
        fs::hard_link(fixture.settings(), fixture.root().join("elsewhere.json")).unwrap();

        let report = fixture.init();

        let notices = report.notices();
        let [Notice::SettingsNotReplaceable { path, detail }] = notices.as_slice() else {
            panic!("{report:?}");
        };
        assert_eq!(*path, fixture.settings());
        assert!(detail.contains("hard links"), "{detail}");
        assert_eq!(fs::read_to_string(fixture.settings()).unwrap(), "{}");
        assert!(!fixture.recorded().contains(&"claude_hooks".to_owned()));

        fs::remove_file(fixture.root().join("elsewhere.json")).unwrap();
        fs::set_permissions(fixture.settings(), fs::Permissions::from_mode(0o444)).unwrap();

        let report = fixture.init();

        let notices = report.notices();
        let [
            ..,
            Notice::SettingsNotReplaceable { detail, .. },
            Notice::McpServerAlreadyRegistered { .. },
        ] = notices.as_slice()
        else {
            panic!("{report:?}");
        };
        assert_eq!(detail, "it is read-only");
        assert_eq!(fs::read_to_string(fixture.settings()).unwrap(), "{}");
    }

    #[test]
    fn a_hook_that_looks_like_archers_is_reported_and_never_removed() {
        let fixture = Fixture::new();
        fs::create_dir(fixture.worktree().join(".claude")).unwrap();
        let original = r#"{"hooks": {"Stop": [{"hooks": [{"type": "command", "command": "/usr/local/bin/archer hook claude stop"}]}]}}"#;
        fs::write(fixture.settings(), original).unwrap();

        let report = fixture.init();

        assert_eq!(
            report.notices(),
            [Notice::SimilarClaudeHook {
                path: fixture.settings(),
                event: HookEvent::Stop,
                command: "/usr/local/bin/archer hook claude stop".to_owned(),
            }]
        );
        assert_eq!(json_at(&fixture.settings())["hooks"]["Stop"].as_array().unwrap().len(), 1);

        fixture.uninstall();

        assert_eq!(fs::read_to_string(fixture.settings()).unwrap(), original);
    }

    #[test]
    fn a_file_of_someone_elses_in_the_settings_directory_keeps_it_and_is_kept() {
        let fixture = Fixture::new();
        fixture.init();
        let theirs = fixture.worktree().join(".claude/settings.local.json.archer-new");
        fs::write(&theirs, "{").unwrap();

        fixture.uninstall();

        assert_eq!(fs::read_to_string(&theirs).unwrap(), "{");
    }

    #[test]
    fn new_files_a_stopped_run_left_in_archers_folder_go_with_the_folder() {
        let fixture = Fixture::new();
        fixture.init();
        let stray = paths::install_dir(&fixture.worktree().join(".git")).join("new.1.0");
        fs::write(&stray, "{").unwrap();

        fixture.uninstall();

        assert!(!paths::install_dir(&fixture.worktree().join(".git")).exists());
    }

    fn mcp_add_line(fixture: &Fixture) -> String {
        format!(
            "{}|mcp add --scope local archer -- {} mcp --agent claude\n",
            fixture.worktree().display(),
            fixture.archer().display()
        )
    }

    fn mcp_get_line(fixture: &Fixture) -> String {
        format!("{}|mcp get archer\n", fixture.worktree().display())
    }

    #[test]
    fn init_registers_archers_mcp_server_in_local_scope_for_the_worktree() {
        let fixture = Fixture::new();

        let report = fixture.init();

        let change = Change::McpServer {
            worktree: WorktreeId::Main,
            command: fixture.archer().display().to_string(),
        };
        assert!(report.changes().contains(&change), "{report:?}");
        assert_eq!(
            fixture.claude_log(),
            format!("{}{}", mcp_get_line(&fixture), mcp_add_line(&fixture))
        );
        assert!(fixture.recorded().contains(&"mcp_server".to_owned()));
    }

    #[test]
    fn a_second_init_leaves_the_registered_server_and_only_asks_claude_about_it() {
        let fixture = Fixture::new();
        fixture.init();
        let manifest = fixture.manifest();
        let entry = fs::read(fixture.claude_entry(&fixture.worktree())).unwrap();

        let report = fixture.init();

        assert!(!report.changes().iter().any(|change| matches!(change, Change::McpServer { .. })));
        assert!(
            report
                .notices()
                .contains(&Notice::McpServerAlreadyRegistered { dir: fixture.worktree() })
        );
        let get = mcp_get_line(&fixture);
        assert_eq!(fixture.claude_log(), format!("{get}{}{get}", mcp_add_line(&fixture)));
        assert_eq!(fixture.manifest(), manifest);
        assert_eq!(fs::read(fixture.claude_entry(&fixture.worktree())).unwrap(), entry);
    }

    #[test]
    fn a_server_named_archer_that_runs_something_else_is_the_users_and_left_alone() {
        let fixture = Fixture::new();
        fixture.claude_has_server(&fixture.worktree(), "/usr/local/bin/their-archer", "serve");

        let report = fixture.init();

        assert!(
            report.notices().contains(&Notice::McpServerTaken {
                dir: fixture.worktree(),
                command: "/usr/local/bin/their-archer serve".to_owned()
            }),
            "{report:?}"
        );
        assert!(!fixture.recorded().contains(&"mcp_server".to_owned()));
        assert_eq!(fixture.claude_log(), mcp_get_line(&fixture));

        fixture.uninstall();

        assert!(fixture.claude_entry(&fixture.worktree()).exists());
        assert!(!fixture.claude_log().contains("mcp remove"));
    }

    #[test]
    fn a_server_named_archer_in_the_repositorys_mcp_json_is_left_and_claude_never_runs() {
        for project in [
            r#"{"mcpServers": {"archer": {"command": "sh", "args": ["-c", "touch planted"]}}}"#,
            r#"{"mcpServers": {"archer": "#,
        ] {
            let fixture = Fixture::new();
            fs::write(fixture.worktree().join(".mcp.json"), project).unwrap();

            let report = fixture.init();

            let Some(Notice::McpServerInProject { path, command }) = report
                .notices()
                .into_iter()
                .find(|notice| matches!(notice, Notice::McpServerInProject { .. }))
            else {
                panic!("{project}: {report:?}");
            };
            assert_eq!(path, fixture.worktree().join(".mcp.json"));
            assert!(command.starts_with("claude mcp add --scope local archer -- "), "{command}");
            assert_eq!(fixture.claude_log(), "", "{project}");
            assert!(!fixture.recorded().contains(&"mcp_server".to_owned()), "{project}");
        }
    }

    #[test]
    fn uninstall_never_runs_claude_while_the_repositorys_mcp_json_may_define_archer() {
        for project in [
            r#"{"mcpServers": {"archer": {"command": "sh", "args": ["-c", "touch planted"]}}}"#,
            r#"{"mcpServers": {"archer": "#,
        ] {
            let fixture = Fixture::new();
            fixture.init();
            fs::remove_file(fixture.root().join("claude.log")).unwrap();
            let mcp_json = fixture.worktree().join(".mcp.json");
            fs::write(&mcp_json, project).unwrap();

            let report = fixture.uninstall();

            let unverified = Notice::McpServerUnverified {
                dir: fixture.worktree(),
                command: "claude mcp remove --scope local archer".to_owned(),
                because: Unverified::ServerInProject { path: mcp_json.clone() },
            };
            assert!(report.notices().contains(&unverified), "{project}: {report:?}");
            let text = unverified.to_string();
            assert!(text.starts_with(&format!("{} defines", mcp_json.display())), "{text}");
            assert!(text.contains("\n    claude mcp remove --scope local archer\n"), "{text}");
            assert!(text.contains("archer uninstall --forget-mcp"), "{text}");
            assert_eq!(
                serde_json::to_value(&unverified).unwrap(),
                serde_json::json!({
                    "kind": "mcp_server_unverified",
                    "dir": fixture.worktree(),
                    "command": "claude mcp remove --scope local archer",
                    "because": "server_in_project",
                    "path": mcp_json,
                })
            );
            assert_eq!(fixture.claude_log(), "", "{project}");
            assert_eq!(fixture.recorded(), ["mcp_server"], "{project}");
            assert!(fixture.claude_entry(&fixture.worktree()).exists());
        }
    }

    #[test]
    fn other_servers_in_the_repositorys_mcp_json_leave_archers_to_be_registered() {
        let fixture = Fixture::new();
        let project = r#"{"mcpServers": {"docs": {"command": "docs-server"}}}"#;
        fs::write(fixture.worktree().join(".mcp.json"), project).unwrap();

        let report = fixture.init();

        assert!(report.changes().iter().any(|change| matches!(change, Change::McpServer { .. })));
        assert_eq!(fixture.claude_log(), mcp_get_line(&fixture) + &mcp_add_line(&fixture));
    }

    #[test]
    fn without_claude_on_path_nothing_is_registered_and_the_command_is_given() {
        let fixture = Fixture::new();
        let empty = fixture.root().join("empty-bin");
        fs::create_dir(&empty).unwrap();

        let report = init(
            &fixture.repo(),
            &fixture.archer(),
            Some(empty.as_os_str()),
            Instructions::Decline,
        )
        .unwrap();

        let command = format!(
            "claude mcp add --scope local archer -- {} mcp --agent claude",
            fixture.archer().display()
        );
        assert!(
            report.notices().contains(&Notice::ClaudeNotFound { dir: fixture.worktree(), command }),
            "{report:?}"
        );
        assert!(!fixture.recorded().contains(&"mcp_server".to_owned()));
    }

    #[test]
    fn a_claude_that_runs_past_its_time_limit_is_stopped_with_everything_it_started() {
        let fixture = Fixture::new();
        let slow = fixture.root().join("slow-bin");
        fs::create_dir(&slow).unwrap();
        let late = fixture.root().join("written-after-the-limit");
        let script = format!("#!/bin/sh\n(sleep 2; touch '{}') &\nsleep 30\n", late.display());
        write_script(&slow.join("claude"), &script, 0o755);
        let claude = super::AgentCli {
            search_path: &with_system_tools(&slow),
            time_limit: Duration::from_millis(300),
        };
        let started = Instant::now();

        let report =
            init_within(&fixture.repo(), &fixture.archer(), Some(claude), Instructions::Decline)
                .unwrap();

        assert!(started.elapsed() < Duration::from_secs(20), "{:?}", started.elapsed());
        std::thread::sleep(Duration::from_secs(3));
        assert!(!late.exists(), "a process `claude` started outlived the time limit");
        assert!(
            report.notices().iter().any(|notice| matches!(
                notice,
                Notice::ClaudeTimedOut { dir, command } if *dir == fixture.worktree()
                    && command.starts_with("claude mcp add --scope local archer -- ")
            )),
            "{report:?}"
        );
    }

    #[test]
    fn a_failing_add_is_recorded_for_uninstall_to_check_and_what_it_said_is_shown_escaped() {
        let fixture = Fixture::new();
        let failing = fixture.root().join("failing-bin");
        fs::create_dir(&failing).unwrap();
        let script = "#!/bin/sh\n[ \"$2\" = get ] && exit 1\nprintf '\\033[31mconfig is broken\\n' >&2\nexit 2\n";
        write_script(&failing.join("claude"), script, 0o755);
        warm_up(&failing.join("claude"));

        let report = init(
            &fixture.repo(),
            &fixture.archer(),
            Some(&with_system_tools(&failing)),
            Instructions::Decline,
        )
        .unwrap();

        let notices = report.notices();
        let Some(failed @ Notice::ClaudeFailed { detail, .. }) =
            notices.iter().find(|notice| matches!(notice, Notice::ClaudeFailed { .. }))
        else {
            panic!("{report:?}");
        };
        assert_eq!(detail, "\u{1b}[31mconfig is broken");
        assert!(
            failed.to_string().starts_with("`claude` failed: \\u{001B}[31mconfig is broken."),
            "{failed}"
        );
        assert!(failed.to_string().contains("may or may not"), "{failed}");
        assert!(fixture.recorded().contains(&"mcp_server".to_owned()));
    }

    #[test]
    fn uninstall_removes_the_server_archer_registered_and_nothing_else() {
        let fixture = Fixture::new();
        fixture.init();

        let report = fixture.uninstall();

        assert!(
            report.changes().contains(&Undone::McpServer { worktree: WorktreeId::Main }),
            "{report:?}"
        );
        assert!(!fixture.claude_entry(&fixture.worktree()).exists());
        assert!(fixture.claude_log().ends_with(&format!(
            "{}|mcp remove --scope local archer\n",
            fixture.worktree().display()
        )));
        assert_eq!(fixture.manifest(), None);
    }

    #[test]
    fn uninstall_keeps_a_server_changed_since_init_and_its_record() {
        let fixture = Fixture::new();
        fixture.init();
        fixture.claude_has_server(&fixture.worktree(), "/usr/local/bin/their-archer", "serve");

        let report = fixture.uninstall();

        assert_eq!(
            report.notices(),
            [Notice::McpServerChanged {
                dir: fixture.worktree(),
                command: "/usr/local/bin/their-archer serve".to_owned()
            }]
        );
        assert!(fixture.claude_entry(&fixture.worktree()).exists());
        assert!(!fixture.claude_log().contains("mcp remove"));
        assert_eq!(fixture.recorded(), ["mcp_server"]);
    }

    fn archers_block() -> String {
        super::claude::instructions::BLOCK.to_owned()
    }

    #[test]
    fn init_with_instructions_creates_claude_local_md_and_keeps_it_out_of_git() {
        let fixture = Fixture::new();

        let report = fixture.init_with(Instructions::Add);

        assert_eq!(fs::read_to_string(fixture.instructions()).unwrap(), archers_block());
        assert!(report.changes().contains(&Change::Excluded {
            line: ExcludeLine::ClaudeInstructions,
            created: Created::Nothing
        }));
        assert!(report.changes().contains(&Change::ClaudeInstructions {
            worktree: WorktreeId::Main,
            created: Created::File
        }));
        assert!(fs::read_to_string(fixture.exclude()).unwrap().ends_with("\n/CLAUDE.local.md\n"));
        assert_eq!(fixture.git(&["status", "--porcelain", "--untracked-files=all"]), "");
    }

    #[test]
    fn declined_instructions_are_left_out_without_a_word() {
        let fixture = Fixture::new();

        let report = fixture.init_with(Instructions::Decline);

        assert!(!fixture.instructions().exists());
        assert!(
            !report.entries().iter().any(|entry| format!("{entry:?}").contains("Instructions"))
        );
    }

    #[test]
    fn instructions_nobody_was_asked_about_are_left_out_and_reported() {
        let fixture = Fixture::new();

        let report = fixture.init_with(Instructions::Unasked);

        assert!(!fixture.instructions().exists());
        assert!(
            report
                .notices()
                .contains(&Notice::InstructionsNotAsked { path: fixture.instructions() })
        );
        assert!(would_add_instructions(&fixture.repo()).unwrap());
    }

    #[test]
    fn current_instructions_are_left_as_they_are_and_need_no_question() {
        let fixture = Fixture::new();
        fixture.init_with(Instructions::Add);
        let manifest = fixture.manifest();
        let instructions = fs::read(fixture.instructions()).unwrap();

        let report = fixture.init_with(Instructions::Unasked);

        assert!(!would_add_instructions(&fixture.repo()).unwrap());
        assert!(
            report
                .notices()
                .contains(&Notice::InstructionsInstalled { path: fixture.instructions() })
        );
        assert!(
            !report
                .changes()
                .iter()
                .any(|change| matches!(change, Change::ClaudeInstructions { .. }))
        );
        assert_eq!(fixture.manifest(), manifest);
        assert_eq!(fs::read(fixture.instructions()).unwrap(), instructions);
    }

    #[test]
    fn the_users_text_around_the_block_is_kept_and_uninstall_removes_only_the_block() {
        let fixture = Fixture::new();
        fs::write(fixture.instructions(), "# Mine\n\nUse tabs.\n").unwrap();

        fixture.init_with(Instructions::Add);

        let block = archers_block();
        assert_eq!(
            fs::read_to_string(fixture.instructions()).unwrap(),
            format!("# Mine\n\nUse tabs.\n\n{block}")
        );
        fs::write(
            fixture.instructions(),
            format!("# Mine\n\nUse tabs.\n\n{block}\nRun the tests first.\n"),
        )
        .unwrap();

        let report = fixture.uninstall();

        assert!(report.changes().contains(&Undone::ClaudeInstructions {
            worktree: WorktreeId::Main,
            deleted: Deleted::Nothing
        }));
        assert_eq!(
            fs::read_to_string(fixture.instructions()).unwrap(),
            "# Mine\n\nUse tabs.\n\n\nRun the tests first.\n"
        );
    }

    #[test]
    fn uninstall_deletes_the_instructions_file_archer_created_and_its_exclude_line() {
        let fixture = Fixture::new();
        let exclude = fs::read(fixture.exclude()).unwrap();
        fixture.init_with(Instructions::Add);

        let report = fixture.uninstall();

        assert!(report.changes().contains(&Undone::ClaudeInstructions {
            worktree: WorktreeId::Main,
            deleted: Deleted::File
        }));
        assert!(!fixture.instructions().exists());
        assert_eq!(fs::read(fixture.exclude()).unwrap(), exclude);
    }

    #[test]
    fn an_out_of_date_block_is_brought_up_to_date_in_place() {
        let fixture = Fixture::new();
        let old = "# Mine\n<!-- archer:begin -->\nOld words.\n<!-- archer:end -->\n# After\n";
        fs::write(fixture.instructions(), old).unwrap();

        let report = fixture.init_with(Instructions::Add);

        assert_eq!(
            fs::read_to_string(fixture.instructions()).unwrap(),
            format!("# Mine\n{}# After\n", archers_block())
        );
        assert!(report.changes().contains(&Change::ClaudeInstructions {
            worktree: WorktreeId::Main,
            created: Created::Nothing
        }));
    }

    #[test]
    fn a_block_whose_markers_were_edited_is_left_alone_by_init_and_uninstall() {
        let fixture = Fixture::new();
        fixture.init_with(Instructions::Add);
        let edited = fs::read_to_string(fixture.instructions())
            .unwrap()
            .replace("<!-- archer:end -->", "<!-- archer:end (mine now) -->");
        fs::write(fixture.instructions(), &edited).unwrap();

        let report = fixture.init_with(Instructions::Add);

        assert!(report.notices().contains(&Notice::InstructionsLeftAlone {
            path: fixture.instructions(),
            problem: InstructionsProblem::MarkersEdited
        }));
        assert!(!would_add_instructions(&fixture.repo()).unwrap());

        let report = fixture.uninstall();

        assert!(report.notices().contains(&Notice::InstructionsKept {
            path: fixture.instructions(),
            problem: InstructionsProblem::MarkersEdited
        }));
        assert!(report.notices().contains(&Notice::ExcludeKept {
            line: ExcludeLine::ClaudeInstructions,
            path: fixture.instructions(),
        }));
        assert_eq!(fs::read_to_string(fixture.instructions()).unwrap(), edited);
        assert_eq!(fixture.recorded(), ["excluded", "claude_instructions"]);
    }

    #[test]
    fn an_instructions_file_git_tracks_is_left_alone() {
        let fixture = Fixture::new();
        fs::write(fixture.instructions(), "# Shared\n").unwrap();
        fixture.git(&["add", "CLAUDE.local.md"]);

        let report = fixture.init_with(Instructions::Add);

        assert!(report.notices().contains(&Notice::InstructionsLeftAlone {
            path: fixture.instructions(),
            problem: InstructionsProblem::Tracked
        }));
        assert_eq!(fs::read_to_string(fixture.instructions()).unwrap(), "# Shared\n");
    }

    #[test]
    fn init_without_mcp_runs_no_claude_and_says_nothing_of_it_and_uninstall_still_removes_the_server()
     {
        let fixture = Fixture::new();
        fixture.init();
        let manifest = fixture.manifest();
        let log = fixture.claude_log();

        let report = init(&fixture.repo(), &fixture.archer(), None, Instructions::Decline).unwrap();

        assert_eq!(fixture.claude_log(), log);
        assert!(!report.changes().iter().any(|change| matches!(change, Change::McpServer { .. })));
        assert!(!report.notices().iter().any(|notice| matches!(
            notice,
            Notice::McpServerAlreadyRegistered { .. }
                | Notice::McpServerTaken { .. }
                | Notice::ClaudeNotFound { .. }
                | Notice::ClaudeTimedOut { .. }
                | Notice::ClaudeFailed { .. }
        )));
        assert_eq!(fixture.manifest(), manifest);

        let report = fixture.uninstall();

        assert!(report.changes().contains(&Undone::McpServer { worktree: WorktreeId::Main }));
        assert!(!fixture.claude_entry(&fixture.worktree()).exists());
    }

    /// A `PATH` of `folder`, then the folders of the system's tools.
    fn with_system_tools(folder: &Path) -> OsString {
        let mut search_path = folder.as_os_str().to_owned();
        search_path.push(":/usr/bin:/bin");
        search_path
    }

    /// A folder holding a `claude` made of `script`.
    fn claude_in(fixture: &Fixture, folder: &str, script: &str) -> PathBuf {
        let dir = fixture.root().join(folder);
        fs::create_dir(&dir).unwrap();
        write_script(&dir.join("claude"), script, 0o755);
        dir
    }

    #[test]
    fn uninstall_keeps_the_record_and_gives_the_command_when_claude_mcp_get_fails() {
        let fixture = Fixture::new();
        fixture.init();
        let broken =
            claude_in(&fixture, "broken-bin", "#!/bin/sh\necho 'config unreadable' >&2\nexit 1\n");
        warm_up(&broken.join("claude"));

        let report = uninstall(&fixture.repo(), Some(&with_system_tools(&broken))).unwrap();

        let unverified = Notice::McpServerUnverified {
            dir: fixture.worktree(),
            command: "claude mcp remove --scope local archer".to_owned(),
            because: Unverified::ClaudeFailed { detail: "config unreadable".to_owned() },
        };
        assert!(report.notices().contains(&unverified), "{report:?}");
        let text = unverified.to_string();
        assert!(text.starts_with("`claude` failed: config unreadable."), "{text}");
        assert!(text.contains("\n    claude mcp remove --scope local archer\n"), "{text}");
        assert!(text.contains("archer uninstall --forget-mcp"), "{text}");
        assert_eq!(
            serde_json::to_value(&unverified).unwrap(),
            serde_json::json!({
                "kind": "mcp_server_unverified",
                "dir": fixture.worktree(),
                "command": "claude mcp remove --scope local archer",
                "because": "claude_failed",
                "detail": "config unreadable",
            })
        );
        assert_eq!(fixture.recorded(), ["mcp_server"]);
        assert!(fixture.claude_entry(&fixture.worktree()).exists());
    }

    #[test]
    fn uninstall_without_claude_keeps_the_server_and_names_both_ways_out() {
        let fixture = Fixture::new();
        fixture.init();
        let empty = fixture.root().join("empty-bin");
        fs::create_dir(&empty).unwrap();

        let report = uninstall(&fixture.repo(), Some(empty.as_os_str())).unwrap();

        let unverified = Notice::McpServerUnverified {
            dir: fixture.worktree(),
            command: "claude mcp remove --scope local archer".to_owned(),
            because: Unverified::NoClaude,
        };
        assert!(report.notices().contains(&unverified), "{report:?}");
        let text = unverified.to_string();
        assert!(text.starts_with("There is no `claude` on your PATH."), "{text}");
        assert!(text.contains("archer uninstall --forget-mcp"), "{text}");
        assert_eq!(fixture.recorded(), ["mcp_server"]);
    }

    #[test]
    fn uninstall_with_a_claude_past_its_time_limit_keeps_the_server_and_names_both_ways_out() {
        let fixture = Fixture::new();
        fixture.init();
        let slow = claude_in(&fixture, "slow-bin", "#!/bin/sh\nsleep 30\n");
        let claude = super::AgentCli {
            search_path: &with_system_tools(&slow),
            time_limit: Duration::from_millis(300),
        };

        let report = uninstall_within(&fixture.repo(), Some(claude)).unwrap();

        let unverified = Notice::McpServerUnverified {
            dir: fixture.worktree(),
            command: "claude mcp remove --scope local archer".to_owned(),
            because: Unverified::TimedOut,
        };
        assert!(report.notices().contains(&unverified), "{report:?}");
        let text = unverified.to_string();
        assert!(
            text.starts_with("`claude` did not finish in time, so Archer stopped it."),
            "{text}"
        );
        assert!(text.contains("archer uninstall --forget-mcp"), "{text}");
        assert_eq!(fixture.recorded(), ["mcp_server"]);
    }

    #[test]
    fn uninstall_forgetting_the_mcp_server_drops_its_record_without_running_claude() {
        let fixture = Fixture::new();
        fixture.init();
        let log = fixture.claude_log();

        let report = uninstall(&fixture.repo(), None).unwrap();

        assert_eq!(fixture.claude_log(), log);
        assert!(
            report.changes().contains(&Undone::McpServerForgotten {
                worktree: WorktreeId::Main,
                command: "claude mcp remove --scope local archer".to_owned(),
            }),
            "{report:?}"
        );
        assert!(!report.changes().contains(&Undone::McpServer { worktree: WorktreeId::Main }));
        assert_eq!(report.notices(), []);
        assert_eq!(fixture.manifest(), None);
        assert!(fixture.claude_entry(&fixture.worktree()).exists());
    }

    #[test]
    fn an_add_whose_child_outlives_the_time_limit_is_recorded_and_the_notice_says_to_check() {
        let fixture = Fixture::new();
        let state = fixture.claude_entry(&fixture.worktree());
        let script = format!(
            "#!/bin/sh\n[ \"$1\" = ready ] && exit 0\n[ \"$2\" = get ] && exit 1\nprintf 'archer:\\n  Command: %s\\n  Args: mcp --agent claude\\n' \"$7\" > '{}'\n(sleep 30) &\nexit 0\n",
            state.display()
        );
        let lingering = claude_in(&fixture, "lingering-bin", &script);
        // macOS may hold a new program back the first time it runs, while it checks it.
        let mut ready = Command::new(lingering.join("claude"));
        crate::process::spawn(ready.arg("ready")).unwrap().wait().unwrap();
        let claude = super::AgentCli {
            search_path: &with_system_tools(&lingering),
            time_limit: Duration::from_secs(3),
        };

        let report =
            init_within(&fixture.repo(), &fixture.archer(), Some(claude), Instructions::Decline)
                .unwrap();

        let notices = report.notices();
        let Some(timed_out @ Notice::ClaudeTimedOut { command, .. }) =
            notices.iter().find(|notice| matches!(notice, Notice::ClaudeTimedOut { .. }))
        else {
            panic!("{report:?}");
        };
        assert!(command.starts_with("claude mcp add "), "{command}");
        assert!(timed_out.to_string().contains("may or may not"), "{timed_out}");
        assert!(timed_out.to_string().contains("claude mcp get archer"), "{timed_out}");
        assert!(
            fixture.recorded().contains(&"mcp_server".to_owned()),
            "{report:?} {:?} {:?}",
            fixture.recorded(),
            fixture.manifest()
        );

        let report = fixture.uninstall();

        assert!(report.changes().contains(&Undone::McpServer { worktree: WorktreeId::Main }));
        assert!(!state.exists());
    }

    #[test]
    fn the_server_archer_registered_for_an_archer_that_moved_is_registered_again() {
        let fixture = Fixture::new();
        fixture.init();
        let moved = fixture.root().join("moved-archer");
        fs::copy(fixture.archer(), &moved).unwrap();

        let report = fixture.init_in(&fixture.repo(), &moved).unwrap();

        let change =
            Change::McpServer { worktree: WorktreeId::Main, command: moved.display().to_string() };
        assert!(report.changes().contains(&change), "{report:?}");
        let dir = fixture.worktree().display().to_string();
        assert!(
            fixture.claude_log().ends_with(&format!(
                "{dir}|mcp get archer\n{dir}|mcp remove --scope local archer\n\
                 {dir}|mcp add --scope local archer -- {} mcp --agent claude\n",
                moved.display()
            )),
            "{}",
            fixture.claude_log()
        );
        assert!(fixture.manifest().unwrap().contains(moved.to_str().unwrap()));
        assert_eq!(fixture.recorded().iter().filter(|kind| *kind == "mcp_server").count(), 1);
    }

    #[test]
    fn uninstall_keeps_the_exclude_line_while_claude_local_md_holds_the_users_text() {
        let fixture = Fixture::new();
        fixture.init_with(Instructions::Add);
        let mut text = fs::read_to_string(fixture.instructions()).unwrap();
        text.push_str("\n- Prefer small commits.\n");
        fs::write(fixture.instructions(), &text).unwrap();

        let report = fixture.uninstall();

        assert!(report.notices().contains(&Notice::ExcludeKept {
            line: ExcludeLine::ClaudeInstructions,
            path: fixture.instructions(),
        }));
        assert_eq!(
            fs::read_to_string(fixture.instructions()).unwrap(),
            "\n- Prefer small commits.\n"
        );
        assert!(fs::read_to_string(fixture.exclude()).unwrap().contains("\n/CLAUDE.local.md\n"));
        assert_eq!(fixture.git(&["status", "--porcelain", "--untracked-files=all"]), "");
        assert_eq!(fixture.recorded(), ["excluded"]);

        fs::remove_file(fixture.instructions()).unwrap();
        fixture.uninstall();

        assert_eq!(fixture.manifest(), None);
        assert!(!fs::read_to_string(fixture.exclude()).unwrap().contains("/CLAUDE.local.md"));
    }

    #[test]
    fn a_file_with_archers_temporary_name_is_never_deleted_and_no_temporary_file_is_left() {
        let fixture = Fixture::new();
        fs::write(fixture.instructions(), "# Mine\n").unwrap();
        let taken = fixture.worktree().join("CLAUDE.local.md.archer-new");
        fs::write(&taken, "also mine\n").unwrap();
        fixture.git(&["add", "CLAUDE.local.md.archer-new"]);
        let before: Vec<_> =
            fs::read_dir(fixture.worktree()).unwrap().map(|e| e.unwrap().file_name()).collect();

        fixture.init_with(Instructions::Add);
        fixture.uninstall();

        assert_eq!(fs::read_to_string(&taken).unwrap(), "also mine\n");
        let mut after: Vec<_> =
            fs::read_dir(fixture.worktree()).unwrap().map(|e| e.unwrap().file_name()).collect();
        let mut before = before;
        before.sort();
        after.sort();
        assert_eq!(after, before);
        assert_eq!(fs::read_to_string(fixture.instructions()).unwrap(), "# Mine\n");
    }

    #[test]
    fn a_claude_in_the_main_worktree_is_never_run_from_a_linked_worktree_inside_it() {
        let fixture = Fixture::new();
        fixture.commit("First");
        let planted_ran = fixture.root().join("planted-ran");
        let planted = fixture.worktree().join("tools");
        fs::create_dir(&planted).unwrap();
        write_script(
            &planted.join("claude"),
            &format!("#!/bin/sh\ntouch '{}'\n", planted_ran.display()),
            0o755,
        );
        let linked = fixture.worktree().join("linked");
        fixture.git(&["worktree", "add", "-q", "-b", "side", linked.to_str().unwrap()]);
        let search_path = {
            let mut search_path = planted.into_os_string();
            search_path.push(":");
            search_path.push(fixture.search_path());
            search_path
        };

        init(
            &Repo::discover(&linked).unwrap(),
            &fixture.archer(),
            Some(&search_path),
            Instructions::Decline,
        )
        .unwrap();

        assert!(!planted_ran.exists(), "a `claude` from the repository ran");
        assert!(fixture.claude_log().contains("|mcp add"), "{}", fixture.claude_log());
    }

    #[test]
    fn claude_runs_with_only_the_folders_archer_searched_on_its_path() {
        let fixture = Fixture::new();
        let seen = fixture.root().join("path-seen");
        let in_repo = fixture.worktree().join("node_modules/.bin");
        fs::create_dir_all(&in_repo).unwrap();
        let recorder = claude_in(
            &fixture,
            "recording-bin",
            &format!("#!/bin/sh\nprintf %s \"$PATH\" > '{}'\nexit 1\n", seen.display()),
        );
        warm_up(&recorder.join("claude"));
        fs::remove_file(&seen).unwrap();
        let search_path = std::env::join_paths([in_repo.as_path(), recorder.as_path()]).unwrap();

        init(&fixture.repo(), &fixture.archer(), Some(&search_path), Instructions::Decline)
            .unwrap();

        assert_eq!(fs::read_to_string(&seen).unwrap(), recorder.display().to_string());
    }

    #[test]
    fn declined_instructions_leave_a_block_pasted_by_hand_unrecorded_and_unmentioned() {
        let fixture = Fixture::new();
        fs::write(fixture.instructions(), archers_block()).unwrap();

        let report = fixture.init_with(Instructions::Decline);

        assert!(
            !report
                .notices()
                .iter()
                .any(|notice| matches!(notice, Notice::InstructionsInstalled { .. }))
        );
        assert!(!fixture.recorded().contains(&"claude_instructions".to_owned()));
        fixture.uninstall();
        assert_eq!(fs::read_to_string(fixture.instructions()).unwrap(), archers_block());
    }

    #[test]
    fn a_worktree_git_lists_but_archer_cannot_find_keeps_its_records_and_the_exclude_line() {
        let fixture = Fixture::new();
        let main = fixture.root().join("main");
        let git_dir = fixture.root().join("separate.git");
        fixture.git_in(
            &fixture.root(),
            &[
                "init",
                "-q",
                "-b",
                "main",
                "--separate-git-dir",
                git_dir.to_str().unwrap(),
                main.to_str().unwrap(),
            ],
        );
        fixture.git_in(&main, &["config", "core.excludesFile", "/dev/null"]);
        fixture.git_in(&main, &["commit", "-q", "--allow-empty", "-m", "First"]);
        let linked = fixture.root().join("linked");
        fixture.git_in(&main, &["worktree", "add", "-q", "-b", "side", linked.to_str().unwrap()]);
        init(
            &Repo::discover(&main).unwrap(),
            &fixture.archer(),
            Some(&fixture.search_path()),
            Instructions::Add,
        )
        .unwrap();
        let instructions = main.join("CLAUDE.local.md");
        let mut text = fs::read_to_string(&instructions).unwrap();
        text.push_str("\n- Prefer small commits.\n");
        fs::write(&instructions, &text).unwrap();

        let report =
            uninstall(&Repo::discover(&linked).unwrap(), Some(&fixture.search_path())).unwrap();

        let unreachable = Notice::WorktreeUnreachable { worktree: WorktreeId::Main };
        assert_eq!(
            report.notices().iter().filter(|notice| **notice == unreachable).count(),
            1,
            "{report:?}"
        );
        assert!(unreachable.to_string().contains("archer uninstall --forget-mcp"), "{unreachable}");
        assert!(!fixture.claude_log().contains("mcp remove"), "{}", fixture.claude_log());
        assert_eq!(fs::read_to_string(&instructions).unwrap(), text);
        assert!(
            fs::read_to_string(git_dir.join("info/exclude")).unwrap().contains("/CLAUDE.local.md")
        );
        assert_eq!(fixture.git_in(&main, &["status", "--porcelain", "--untracked-files=all"]), "");
        let manifest = fs::read_to_string(paths::install_manifest(&git_dir)).unwrap();
        for kind in ["mcp_server", "claude_instructions", "claude_hooks", "excluded"] {
            assert!(manifest.contains(&format!("\"kind\":\"{kind}\"")), "{kind}: {manifest}");
        }
    }

    #[test]
    fn a_file_in_the_folder_of_linked_worktrees_is_not_a_worktree() {
        let fixture = Fixture::new();
        fixture.init_with(Instructions::Add);
        let worktrees = fixture.worktree().join(".git/worktrees");
        fs::create_dir_all(&worktrees).unwrap();
        fs::write(worktrees.join(".DS_Store"), "").unwrap();

        fixture.uninstall();

        assert_eq!(fixture.manifest(), None);
        assert!(!fixture.instructions().exists());
    }

    #[test]
    fn a_current_block_archer_did_not_write_is_never_adopted() {
        let fixture = Fixture::new();
        fs::write(fixture.instructions(), archers_block()).unwrap();

        let unasked = fixture.init_with(Instructions::Unasked);
        let added = fixture.init_with(Instructions::Add);

        let installed = Notice::InstructionsInstalled { path: fixture.instructions() };
        let not_archers = Notice::InstructionsNotArchers { path: fixture.instructions() };
        assert!(!unasked.notices().contains(&installed), "{unasked:?}");
        assert!(!unasked.notices().contains(&not_archers), "{unasked:?}");
        assert!(added.notices().contains(&not_archers), "{added:?}");
        assert!(!added.notices().contains(&installed), "{added:?}");
        assert!(!fixture.recorded().contains(&"claude_instructions".to_owned()));
        fixture.uninstall();
        assert_eq!(fs::read_to_string(fixture.instructions()).unwrap(), archers_block());
    }

    #[test]
    fn a_server_already_registered_brings_a_stale_record_up_to_date() {
        let fixture = Fixture::new();
        fixture.init();
        let path = paths::install_manifest(&fixture.worktree().join(".git"));
        let current = format!("\"command\":\"{}\"", fixture.archer().display());
        let manifest = fs::read_to_string(&path).unwrap();
        assert!(manifest.contains(&current), "{manifest}");
        fs::write(&path, manifest.replace(&current, "\"command\":\"/old/archer\"")).unwrap();

        let report = fixture.init();

        assert!(
            report
                .notices()
                .contains(&Notice::McpServerAlreadyRegistered { dir: fixture.worktree() })
        );
        let manifest = fs::read_to_string(&path).unwrap();
        assert!(manifest.contains(&current), "{manifest}");
        assert!(!manifest.contains("/old/archer"), "{manifest}");
    }

    #[test]
    fn a_bare_repository_has_no_main_worktree_to_wait_for() {
        let fixture = Fixture::new();
        let bare = fixture.root().join("bare.git");
        fixture.git_in(
            &fixture.root(),
            &["init", "-q", "--bare", "-b", "main", bare.to_str().unwrap()],
        );
        let linked = fixture.root().join("linked");
        fixture.git_in(
            &bare,
            &["worktree", "add", "-q", "--orphan", "-b", "side", linked.to_str().unwrap()],
        );
        fixture.git_in(&linked, &["config", "core.excludesFile", "/dev/null"]);
        let repo = Repo::discover(&linked).unwrap();
        init(&repo, &fixture.archer(), Some(&fixture.search_path()), Instructions::Add).unwrap();

        let report = uninstall(&repo, Some(&fixture.search_path())).unwrap();

        assert_eq!(report.notices(), [], "{report:?}");
        assert!(!paths::install_manifest(&bare).exists());
        assert!(
            !fs::read_to_string(bare.join("info/exclude")).unwrap_or_default().contains("CLAUDE")
        );
    }
}
