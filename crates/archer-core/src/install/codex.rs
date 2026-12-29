//! What `archer init --codex` adds to Codex: Archer's hooks in `$CODEX_HOME/hooks.json`, its
//! MCP server registered through `codex mcp add`, and its instructions in
//! `$CODEX_HOME/AGENTS.md`.
//!
//! Codex loads a project's own hooks only in projects you trust, and has no personal hooks
//! file for one project, so Archer installs its pieces at user level, once for every
//! project, and records them in the user-level manifest in Archer's state directory. Each
//! hook does nothing in a repository where Archer is not installed.

mod config;
pub(super) mod instructions;
pub(super) mod mcp;

use std::ffi::OsString;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde_json::{Value, json};

use super::agent_cli::AgentCli;
use super::file::{
    ATTEMPTS, TextFile, Written, create_following, kept_changing, read_capped_following,
    remove_dir_if_created, remove_empty_dir, remove_unchanged_following, replace_following,
};
use super::hook_settings::{self, HookEvent, Schema, SettingsError};
use super::manifest::{self, Manifest};
use super::{
    Created, Deleted, InstallError, Instructions, Notice, Report, SettingsKey, Undo, UserChange,
    UserUndone, metadata_if_exists,
};
use crate::agent::Agent;
use crate::escape;
use crate::paths::{self, Paths};
use config::Unreadable;

const HOOKS_FILE: &str = "hooks.json";

/// The events Archer hooks in Codex.
const EVENTS: [HookEvent; 4] =
    [HookEvent::PostToolUse, HookEvent::Stop, HookEvent::UserPromptSubmit, HookEvent::SessionStart];

/// How Codex's `hooks.json` holds Archer's hooks.
pub(super) const SCHEMA: Schema = Schema { agent: Agent::Codex, events: &EVENTS, group };

/// The longest the `Stop` hook waits for the reviews of the session's commits, whatever
/// `delivery.wait_secs` says.
pub const CODEX_STOP_HOOK_MAX_WAIT: Duration = Duration::from_secs(20);

/// How long Codex lets the `Stop` hook run: its longest wait, and time to start and print.
const STOP_HOOK_TIMEOUT_SECS: u64 = 30;

/// How long Codex lets the other hooks run. They never wait for anything.
const HOOK_TIMEOUT_SECS: u64 = 10;

/// Archer's matcher group for `event` in Codex's `hooks.json`, running `command`.
fn group(event: HookEvent, command: &str) -> Value {
    match event {
        HookEvent::PostToolUse | HookEvent::PostToolUseFailure => json!({
            "matcher": "Bash",
            "hooks": [{ "type": "command", "command": command, "timeout": HOOK_TIMEOUT_SECS }],
        }),
        HookEvent::Stop => json!({
            "hooks": [{
                "type": "command",
                "command": command,
                "timeout": STOP_HOOK_TIMEOUT_SECS,
                "statusMessage": "Checking Archer's findings",
            }],
        }),
        HookEvent::UserPromptSubmit | HookEvent::SessionStart => json!({
            "hooks": [{ "type": "command", "command": command, "timeout": HOOK_TIMEOUT_SECS }],
        }),
    }
}

/// Codex's own folder, `$CODEX_HOME`, by default `~/.codex`, where it reads `hooks.json`,
/// `config.toml` and `AGENTS.md` for every project.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CodexHome(PathBuf);

impl CodexHome {
    /// `$CODEX_HOME`, or `~/.codex` when it is unset, from the process environment.
    ///
    /// # Errors
    ///
    /// [`InstallError::NoCodexHome`] when `CODEX_HOME` is set but not an absolute path, or
    /// is unset and `HOME` is not an absolute path.
    pub fn from_env() -> Result<Self, InstallError> {
        Self::from_vars(|name| std::env::var_os(name))
    }

    /// Codex's folder from the variables `var` gives. It must be valid UTF-8, because the
    /// user-level manifest, which is JSON, records it.
    fn from_vars(var: impl Fn(&str) -> Option<OsString>) -> Result<Self, InstallError> {
        let no_home = |detail| Err(InstallError::NoCodexHome { detail });
        let shown = |value: &OsString| escape::for_display(&value.to_string_lossy()).into_owned();
        if let Some(home) = var("CODEX_HOME") {
            let path = PathBuf::from(&home);
            return if !path.is_absolute() {
                no_home(format!(
                    "CODEX_HOME is `{}`, which is not an absolute path; set it to one, or unset \
                     it for ~/.codex",
                    shown(&home)
                ))
            } else if home.to_str().is_none() {
                no_home(format!(
                    "CODEX_HOME is `{}`, which is not valid UTF-8, so Archer could not record \
                     what it adds there; set it to a path that is, or unset it for ~/.codex",
                    shown(&home)
                ))
            } else {
                Ok(Self(path))
            };
        }
        match var("HOME") {
            Some(home) if home.to_str().is_none() => no_home(format!(
                "HOME is `{}`, which is not valid UTF-8, so Archer could not record what it adds \
                 to ~/.codex; set CODEX_HOME to Codex's folder by a path that is",
                shown(&home)
            )),
            Some(home) if Path::new(&home).is_absolute() => {
                Ok(Self(PathBuf::from(home).join(".codex")))
            }
            _ => no_home(
                "HOME is not set to an absolute path, so ~/.codex cannot be found; set HOME, or \
                 CODEX_HOME to Codex's folder"
                    .to_owned(),
            ),
        }
    }

    /// The folder.
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.0
    }

    /// Codex's hooks for every project, where `init --codex` adds Archer's.
    #[must_use]
    pub fn hooks_file(&self) -> PathBuf {
        self.0.join(HOOKS_FILE)
    }

    /// Codex's configuration, where `codex mcp add` registers MCP servers.
    #[must_use]
    pub fn config_file(&self) -> PathBuf {
        self.0.join("config.toml")
    }

    /// Codex's instructions for every project, where `init --codex` adds Archer's.
    #[must_use]
    pub fn instructions_file(&self) -> PathBuf {
        instructions::path(&self.0)
    }
}

/// Adds Codex's pieces as [`super::init_codex`] says, recording each in the user-level
/// manifest in `paths`' state directory.
pub(super) fn init(
    paths: &Paths,
    home: &CodexHome,
    outside: &[&Path],
    archer: &Path,
    cli: Option<AgentCli<'_>>,
    instructions: Instructions,
) -> Result<Report<UserChange>, InstallError> {
    check(paths, home)?;
    paths.create_state_dir()?;
    let staging = paths.user_install_dir();
    let mut manifest =
        Manifest::open(&staging, || Ok(home.path().to_owned())).map_err(user_manifest_error)?;
    let installed = install_all(&mut manifest, &staging, home, outside, archer, cli, instructions);
    let closed = manifest.close();
    let report = installed?;
    closed?;
    Ok(report)
}

fn install_all(
    manifest: &mut Manifest<UserChange>,
    staging: &Path,
    home: &CodexHome,
    outside: &[&Path],
    archer: &Path,
    cli: Option<AgentCli<'_>>,
    instructions: Instructions,
) -> Result<Report<UserChange>, InstallError> {
    same_home(manifest.changes(), home)?;
    let mut report = Report::default();
    install(manifest, staging, home, &mut report)?;
    let config_file = home.config_file();
    match config::read(home) {
        Ok(config) => {
            if config.inline_hooks {
                report.notice(Notice::CodexInlineHooks { config: config_file.clone() });
            }
            if config.hooks_disabled {
                report.notice(Notice::CodexHooksDisabled { config: config_file });
            }
            if let Some(cli) = cli {
                mcp::register(manifest, home, &config, outside, archer, cli, &mut report)?;
            }
        }
        Err(Unreadable(detail)) => {
            report.notice(Notice::CodexConfigUnreadable { config: config_file, detail });
        }
    }
    instructions::install(manifest, staging, home, instructions, &mut report)?;
    Ok(report)
}

/// Undoes what the user-level manifest records, newest first, as
/// [`super::uninstall_codex`] says.
pub(super) fn uninstall_all(
    paths: &Paths,
    home: &CodexHome,
    forget_mcp: bool,
) -> Result<Report<UserUndone>, InstallError> {
    let staging = paths.user_install_dir();
    if metadata_if_exists(&paths::manifest_in(&staging))?.is_none() {
        return Ok(Report::default());
    }
    let mut manifest =
        Manifest::open(&staging, || Ok(home.path().to_owned())).map_err(user_manifest_error)?;
    let mut report = Report::default();
    let undone = undo_all(&mut manifest, &staging, home, forget_mcp, &mut report);
    let closed = manifest.close();
    undone?;
    closed?;
    Ok(report)
}

fn undo_all(
    manifest: &mut Manifest<UserChange>,
    staging: &Path,
    home: &CodexHome,
    forget_mcp: bool,
    report: &mut Report<UserUndone>,
) -> Result<(), InstallError> {
    same_home(manifest.changes(), home)?;
    let config = config::read(home);
    for index in (0..manifest.changes().len()).rev() {
        let undo = match &manifest.changes()[index] {
            UserChange::CodexHooks { created, added_keys, .. } => {
                uninstall(staging, home, *created, added_keys)?
                    .map(|deleted| UserUndone::CodexHooks { deleted })
            }
            UserChange::CodexMcpServer { .. } if forget_mcp => Undo::Done(mcp::forgotten(home)),
            UserChange::CodexMcpServer { command, .. } => match &config {
                Ok(config) => mcp::kept(home, config, command).map_or(Undo::Gone, Undo::Kept),
                Err(Unreadable(detail)) => Undo::Kept(Notice::CodexConfigUnreadable {
                    config: home.config_file(),
                    detail: detail.clone(),
                }),
            },
            UserChange::CodexInstructions { created, .. } => {
                instructions::uninstall(staging, home, *created)?
                    .map(|deleted| UserUndone::CodexInstructions { deleted })
            }
        };
        match undo {
            Undo::Done(undone) => {
                manifest.remove(index)?;
                report.change(undone);
            }
            Undo::Gone => manifest.remove(index)?,
            Undo::Kept(notice) => report.notice(notice),
        }
    }
    Ok(())
}

/// Whether the user-level manifest in `paths`' state directory records anything. It only
/// reads, and takes no lock.
pub(super) fn installed(paths: &Paths) -> Result<bool, InstallError> {
    manifest::load::<UserChange>(&paths::manifest_in(&paths.user_install_dir()), || {
        CodexHome::from_env().map(|home| home.0)
    })
    .map(|changes| !changes.is_empty())
    .map_err(user_manifest_error)
}

/// The error for a user-level manifest Archer cannot use, which names what undoes it.
fn user_manifest_error(error: InstallError) -> InstallError {
    match error {
        InstallError::BadManifest { path, detail } => {
            InstallError::BadUserManifest { path, detail }
        }
        other => other,
    }
}

/// Checks, changing nothing, that the user-level manifest in `paths`' state directory is
/// one Archer can use, for Codex's folder `home`, and that Archer can add its hooks to
/// Codex's `hooks.json`, or will leave it alone and say why.
///
/// # Errors
///
/// [`InstallError::BadUserManifest`], [`InstallError::OtherCodexHome`] or
/// [`InstallError::BadCodexHooks`] when it cannot, and [`InstallError::Io`] when a file
/// cannot be read.
pub(super) fn check(paths: &Paths, home: &CodexHome) -> Result<(), InstallError> {
    check_home(paths, home)?;
    check_hooks(home)
}

/// Checks, changing nothing, that the user-level manifest in `paths`' state directory is
/// one Archer can use, and records changes to no Codex folder but `home`.
///
/// # Errors
///
/// [`InstallError::BadUserManifest`] or [`InstallError::OtherCodexHome`] when it does not,
/// and [`InstallError::Io`] when it cannot be read.
pub(super) fn check_home(paths: &Paths, home: &CodexHome) -> Result<(), InstallError> {
    let changes =
        manifest::load::<UserChange>(&paths::manifest_in(&paths.user_install_dir()), || {
            Ok(home.path().to_owned())
        })
        .map_err(user_manifest_error)?;
    same_home(&changes, home)
}

/// Refuses `changes` recorded for a Codex folder other than `home`: what they record is
/// not there, and acting on them here would drop them as gone.
fn same_home(changes: &[UserChange], home: &CodexHome) -> Result<(), InstallError> {
    let other =
        changes.iter().map(UserChange::codex_home).find(|recorded| *recorded != home.path());
    match other {
        Some(recorded) => Err(InstallError::OtherCodexHome {
            recorded: recorded.to_owned(),
            current: home.path().to_owned(),
        }),
        None => Ok(()),
    }
}

impl UserChange {
    /// The Codex folder the change was made in.
    fn codex_home(&self) -> &Path {
        match self {
            Self::CodexHooks { codex_home, .. }
            | Self::CodexMcpServer { codex_home, .. }
            | Self::CodexInstructions { codex_home, .. } => codex_home,
        }
    }
}

/// Checks, changing nothing, that Archer can add its hooks to Codex's `hooks.json`, or will
/// leave it alone and say why.
fn check_hooks(home: &CodexHome) -> Result<(), InstallError> {
    if let Found::File(hooks) = read(home)?
        && hooks.replaceable().is_ok()
    {
        hook_settings::add(&SCHEMA, &hooks.text)
            .map_err(|problem| bad_hooks(&home.hooks_file(), &problem))?;
    }
    Ok(())
}

/// Adds Archer's hooks to Codex's `hooks.json`, creating the file, and Codex's folder, when
/// there is none. The change is recorded before it is made, and so are hooks someone else
/// added, so that `uninstall --codex` removes them. A file a replacement would not be
/// faithful to is left alone.
///
/// # Errors
///
/// [`InstallError::BadCodexHooks`] when the file cannot be changed safely, and
/// [`InstallError::Io`] when a file cannot be read or changed.
pub(super) fn install(
    manifest: &mut Manifest<UserChange>,
    staging: &Path,
    home: &CodexHome,
    report: &mut Report<UserChange>,
) -> Result<(), InstallError> {
    let path = home.hooks_file();
    for _ in 0..ATTEMPTS {
        let previous = manifest.find(|change| matches!(change, UserChange::CodexHooks { .. }));
        let written = match read(home)? {
            Found::File(hooks) => {
                if let Err(problem) = hooks.replaceable() {
                    let detail = problem.to_string();
                    report.notice(Notice::SettingsNotReplaceable { path, detail });
                    return Ok(());
                }
                let addition = hook_settings::add(&SCHEMA, &hooks.text)
                    .map_err(|problem| bad_hooks(&path, &problem))?;
                for (event, command) in &addition.lookalikes {
                    let (event, command) = (*event, command.clone());
                    report.notice(Notice::SimilarCodexHook { path: path.clone(), event, command });
                }
                let Some(edited) = addition.text else {
                    if previous.is_none() {
                        manifest.record(UserChange::CodexHooks {
                            codex_home: home.path().to_owned(),
                            created: Created::Nothing,
                            added_keys: Vec::new(),
                        })?;
                    }
                    report.notice(Notice::CodexHooksInstalled { path });
                    return Ok(());
                };
                // A key Archer added before, and the file it created, are still its own while
                // they hold Archer's hooks; otherwise the file may be one the user made since.
                let mut added_keys = addition.added_keys;
                let mut created = Created::Nothing;
                if let Some((_, UserChange::CodexHooks { added_keys: before, created: made, .. })) =
                    &previous
                {
                    let own: Vec<SettingsKey> = before
                        .iter()
                        .copied()
                        .filter(|key| addition.holding_archers.contains(key))
                        .collect();
                    if !own.is_empty() {
                        created = *made;
                    }
                    added_keys.extend(own);
                }
                let codex_home = home.path().to_owned();
                let change = UserChange::CodexHooks { codex_home, created, added_keys };
                manifest.record_while(previous, change, || {
                    let (old, new) = (hooks.text.as_bytes(), edited.as_bytes());
                    replace_following(staging, &path, old, new, hooks.mode)
                })?
            }
            Found::Missing { has_dir } => {
                let document = hook_settings::new_document(&SCHEMA)
                    .map_err(|problem| bad_hooks(&path, &problem))?;
                let created = if has_dir { Created::File } else { Created::FileAndDirectory };
                let change = UserChange::CodexHooks {
                    codex_home: home.path().to_owned(),
                    created,
                    added_keys: SCHEMA.all_keys(),
                };
                manifest.record_while(previous, change, || {
                    create_hooks(staging, home, has_dir, document.as_bytes())
                })?
            }
            Found::NotAFile => {
                let detail = "it is not a regular file, such as a link, which a replacement \
                              would not keep"
                    .to_owned();
                report.notice(Notice::SettingsNotReplaceable { path, detail });
                return Ok(());
            }
        };
        // Without a change, another program wrote the file meanwhile, and the next round
        // reads what it wrote.
        if let Some(change) = written {
            report.change(change);
            report.notice(Notice::CodexHooksToTrust { path });
            return Ok(());
        }
    }
    Err(kept_changing(&path))
}

/// Removes Archer's hooks from Codex's `hooks.json`, and says what went with them: the keys
/// Archer added, once nothing is left in them, the file once nothing else is left in it if
/// Archer `created` it, and Codex's folder if Archer created that and it is empty.
///
/// # Errors
///
/// [`InstallError::Io`] when the file cannot be read or changed.
pub(super) fn uninstall(
    staging: &Path,
    home: &CodexHome,
    created: Created,
    added_keys: &[SettingsKey],
) -> Result<Undo<Deleted>, InstallError> {
    let path = home.hooks_file();
    let kept =
        |detail: String| Ok(Undo::Kept(Notice::CodexHooksKept { path: path.clone(), detail }));
    for _ in 0..ATTEMPTS {
        let hooks = match read(home) {
            Ok(Found::File(hooks)) => hooks,
            Ok(Found::NotAFile) => return kept("it is not a regular file".to_owned()),
            Ok(Found::Missing { has_dir }) => {
                if has_dir && created == Created::FileAndDirectory && is_own_folder(home) {
                    remove_empty_dir(home.path())?;
                }
                return Ok(Undo::Gone);
            }
            Err(InstallError::BadCodexHooks { detail, .. }) => return kept(detail),
            Err(error) => return Err(error),
        };
        if let Err(problem) = hooks.replaceable() {
            return kept(problem.to_string());
        }
        let removed = match hook_settings::remove(&SCHEMA, &hooks.text, added_keys) {
            Ok(Some(removed)) => removed,
            Ok(None) => return Ok(Undo::Gone),
            Err(problem) => return kept(problem.to_string()),
        };
        let delete = removed.empty && created != Created::Nothing;
        let written = if delete {
            remove_unchanged_following(&path, hooks.text.as_bytes())?
        } else {
            let (old, new) = (hooks.text.as_bytes(), removed.text.as_bytes());
            replace_following(staging, &path, old, new, hooks.mode)?
        };
        if written == Written::Done {
            let deleted = if !delete {
                Deleted::Nothing
            } else if is_own_folder(home) {
                remove_dir_if_created(created, home.path())?
            } else {
                Deleted::File
            };
            return Ok(Undo::Done(deleted));
        }
    }
    Err(kept_changing(&path))
}

/// Whether Codex's folder is a folder itself, rather than a link to one, which Archer never
/// removes, even if it created the folder before the link took its place.
fn is_own_folder(home: &CodexHome) -> bool {
    fs::symlink_metadata(home.path()).is_ok_and(|metadata| metadata.is_dir())
}

/// Codex's `hooks.json`, as found.
enum Found {
    Missing {
        /// Whether Codex's folder exists.
        has_dir: bool,
    },
    /// Something other than a regular file, such as a link into a folder of dotfiles, which a
    /// new file renamed over it would replace.
    NotAFile,
    File(TextFile),
}

/// Codex's `hooks.json`. Codex's folder is the user's own, so a link to a folder is
/// followed, but the file itself must be a regular file.
fn read(home: &CodexHome) -> Result<Found, InstallError> {
    match fs::metadata(home.path()) {
        Ok(metadata) if metadata.is_dir() => {}
        Ok(_) => return Err(bad_hooks(home.path(), &SettingsError::NotADirectory)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            if fs::symlink_metadata(home.path()).is_ok() {
                return Err(InstallError::BadCodexHooks {
                    path: home.path().to_owned(),
                    detail: "it is a link to a folder that does not exist; create the folder, \
                             or remove the link"
                        .to_owned(),
                });
            }
            return Ok(Found::Missing { has_dir: false });
        }
        Err(source) => {
            return Err(InstallError::Io {
                action: "inspect",
                path: home.path().to_owned(),
                source,
            });
        }
    }
    let path = home.hooks_file();
    let Some(metadata) = metadata_if_exists(&path)? else {
        return Ok(Found::Missing { has_dir: true });
    };
    if !metadata.is_file() {
        return Ok(Found::NotAFile);
    }
    let content =
        read_capped_following(&path)?.ok_or_else(|| bad_hooks(&path, &SettingsError::TooLarge))?;
    let text = String::from_utf8(content).map_err(|_| bad_hooks(&path, &SettingsError::NotUtf8))?;
    Ok(Found::File(TextFile::new(text, &metadata)))
}

/// Creates Codex's `hooks.json`, and Codex's folder first unless `has_dir`.
fn create_hooks(
    staging: &Path,
    home: &CodexHome,
    has_dir: bool,
    content: &[u8],
) -> Result<Written, InstallError> {
    if !has_dir {
        match fs::create_dir(home.path()) {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
                return Ok(Written::Raced);
            }
            Err(source) => {
                return Err(InstallError::Io {
                    action: "create the directory",
                    path: home.path().to_owned(),
                    source,
                });
            }
        }
    }
    let created = create_following(staging, &home.hooks_file(), content);
    if !has_dir && !matches!(created, Ok(Written::Done)) {
        // Archer made the directory a moment ago and nothing of Archer's is in it.
        let _ = fs::remove_dir(home.path());
    }
    created
}

fn bad_hooks(path: &Path, problem: &SettingsError) -> InstallError {
    InstallError::BadCodexHooks { path: path.to_owned(), detail: problem.to_string() }
}

#[cfg(test)]
mod tests {
    use std::ffi::OsString;
    use std::fs;
    use std::os::unix::fs::PermissionsExt;
    use std::path::{Path, PathBuf};
    use std::process::{Command, Stdio};
    use std::time::Duration;

    use tempfile::TempDir;

    use super::{CodexHome, check, init, instructions, uninstall_all};
    use crate::install::agent_cli::AgentCli;
    use crate::install::{
        CodexTrouble, Created, Deleted, InstallError, Instructions, Notice, Report, UserChange,
        UserUndone,
    };
    use crate::paths::Paths;

    /// A `codex` that registers an MCP server for `mcp add` in `$CODEX_HOME/config.toml`, as
    /// the real one does, and logs every run.
    const FAKE_CODEX: &str = r#"#!/bin/sh
printf '%s|%s\n' "$(pwd -P)" "$*" >> 'LOG'
case "$1 $2" in
"mcp add")
    name=$3
    shift 4
    command=$1
    shift
    args=''
    for arg in "$@"; do args="$args${args:+, }\"$arg\""; done
    mkdir -p "$CODEX_HOME"
    printf '[mcp_servers.%s]\ncommand = "%s"\nargs = [%s]\n' "$name" "$command" "$args" \
        >> "$CODEX_HOME/config.toml" ;;
esac
"#;

    /// Archer's state, Codex's folder and a fake `codex` in a temporary folder of their own.
    struct Fixture {
        dir: TempDir,
    }

    impl Fixture {
        fn new() -> Self {
            let fixture = Self { dir: TempDir::new().unwrap() };
            for dir in ["state", "codex-bin", "bin"] {
                fs::create_dir(fixture.root().join(dir)).unwrap();
            }
            write_script(
                &fixture.root().join("codex-bin/codex"),
                &FAKE_CODEX.replace("LOG", &fixture.root().join("codex.log").display().to_string()),
            );
            warm_up(&fixture.root().join("codex-bin/codex"));
            fs::remove_file(fixture.root().join("codex.log")).unwrap();
            fixture
        }

        fn root(&self) -> PathBuf {
            fs::canonicalize(self.dir.path()).unwrap()
        }

        fn home(&self) -> CodexHome {
            CodexHome(self.root().join("codex-home"))
        }

        fn paths(&self) -> Paths {
            let root = self.root();
            Paths::from_vars(|name| match name {
                "XDG_STATE_HOME" => Some(root.join("state").into_os_string()),
                _ => Some(root.join("elsewhere").into_os_string()),
            })
            .unwrap()
        }

        fn archer(&self) -> PathBuf {
            self.root().join("bin/archer")
        }

        /// The `PATH` that finds the fake `codex`, and the system's tools its script runs.
        fn cli(&self) -> OsString {
            with_system_tools(&self.root().join("codex-bin"))
        }

        fn init(&self, instructions: Instructions) -> Report<UserChange> {
            self.init_with(Some(AgentCli::on(&self.cli())), instructions).unwrap()
        }

        fn init_with(
            &self,
            cli: Option<AgentCli<'_>>,
            instructions: Instructions,
        ) -> Result<Report<UserChange>, InstallError> {
            init(&self.paths(), &self.home(), &[], &self.archer(), cli, instructions)
        }

        fn uninstall(&self) -> Report<UserUndone> {
            uninstall_all(&self.paths(), &self.home(), false).unwrap()
        }

        fn hooks(&self) -> PathBuf {
            self.home().hooks_file()
        }

        /// Gives Codex's `config.toml` `text`, creating Codex's folder if needed.
        fn configure(&self, text: &str) {
            fs::create_dir_all(self.home().path()).unwrap();
            fs::write(self.home().config_file(), text).unwrap();
        }

        /// The `config.toml` table of a server named `archer` that runs `command` with `args`.
        fn server(command: &Path, args: &str) -> String {
            format!("[mcp_servers.archer]\ncommand = \"{}\"\nargs = {args}\n", command.display())
        }

        /// What the fake `codex` was run with, one `<directory>|<arguments>` line a run.
        fn codex_log(&self) -> String {
            fs::read_to_string(self.root().join("codex.log")).unwrap_or_default()
        }

        /// The kind of each change the user-level manifest records.
        fn recorded(&self) -> Vec<String> {
            let path = self.root().join("state/archer/install/manifest.json");
            fs::read_to_string(path).map_or_else(
                |_| Vec::new(),
                |text| {
                    let manifest: serde_json::Value = serde_json::from_str(&text).unwrap();
                    manifest["changes"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .map(|change| change["kind"].as_str().unwrap().to_owned())
                        .collect()
                },
            )
        }

        fn add_line(&self) -> String {
            format!("/|mcp add archer -- {} mcp --agent codex\n", self.archer().display())
        }
    }

    const ARCHERS_ARGS: &str = "[\"mcp\", \"--agent\", \"codex\"]";

    fn write_script(path: &Path, content: &str) {
        fs::write(path, content).unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
    }

    /// Runs `program` once, with no arguments, through Archer's own start, which waits out
    /// Linux's "Text file busy" while a thread's fork still holds the new file open.
    fn warm_up(program: &Path) {
        // macOS can hold a new program's first run for seconds, past Archer's time limit.
        let mut command = Command::new(program);
        command.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
        crate::process::spawn(&mut command).unwrap().wait().unwrap();
    }

    fn with_system_tools(folder: &Path) -> OsString {
        let mut folders = vec![folder.to_owned()];
        folders.extend(["/usr/bin", "/bin"].map(PathBuf::from));
        std::env::join_paths(folders).unwrap()
    }

    fn json_at(path: &Path) -> serde_json::Value {
        serde_json::from_str(&fs::read_to_string(path).unwrap()).unwrap()
    }

    fn hook_changes(report: &Report<UserChange>) -> Vec<UserChange> {
        let changes = report.changes().into_iter();
        changes.filter(|change| matches!(change, UserChange::CodexHooks { .. })).collect()
    }

    #[test]
    fn another_codex_folder_is_refused_before_anything_changes() {
        let fixture = Fixture::new();
        fixture.init_with(None, Instructions::Decline).unwrap();
        let manifest_path = fixture.root().join("state/archer/install/manifest.json");
        let manifest = fs::read(&manifest_path).unwrap();
        let hooks = fs::read(fixture.hooks()).unwrap();
        let other = CodexHome(fixture.root().join("other-codex"));

        let uninstalled = uninstall_all(&fixture.paths(), &other, false).unwrap_err();
        let checked = check(&fixture.paths(), &other).unwrap_err();
        let initialised =
            init(&fixture.paths(), &other, &[], &fixture.archer(), None, Instructions::Decline)
                .unwrap_err();

        for error in [uninstalled, checked, initialised] {
            assert!(matches!(error, InstallError::OtherCodexHome { .. }), "{error:?}");
            let shown = error.to_string();
            assert!(shown.contains(fixture.home().path().to_str().unwrap()), "{shown}");
            assert!(shown.contains(other.path().to_str().unwrap()), "{shown}");
        }
        assert_eq!(fs::read(&manifest_path).unwrap(), manifest);
        assert_eq!(fs::read(fixture.hooks()).unwrap(), hooks);
        assert!(!other.path().exists());
    }

    #[test]
    fn codexs_folder_archer_created_still_goes_after_init_adds_a_hook_back() {
        let fixture = Fixture::new();
        fixture.init_with(None, Instructions::Decline).unwrap();
        let mut hooks = json_at(&fixture.hooks());
        hooks["hooks"].as_object_mut().unwrap().remove("Stop");
        fs::write(fixture.hooks(), hooks.to_string()).unwrap();
        fixture.init_with(None, Instructions::Decline).unwrap();

        let undone = fixture.uninstall();

        assert_eq!(
            undone.changes(),
            [UserUndone::CodexHooks { deleted: Deleted::FileAndDirectory }]
        );
        assert!(!fixture.home().path().exists());
        assert_eq!(fixture.recorded(), Vec::<String>::new());
    }

    #[test]
    fn codexs_folder_and_hooks_file_are_created_trusted_by_hand_and_removed_by_uninstall() {
        let fixture = Fixture::new();

        let report = fixture.init_with(None, Instructions::Decline).unwrap();

        let hooks = json_at(&fixture.hooks());
        let events: Vec<&String> = hooks["hooks"].as_object().unwrap().keys().collect();
        assert_eq!(events, ["PostToolUse", "Stop", "UserPromptSubmit", "SessionStart"]);
        assert_eq!(hooks["hooks"]["Stop"][0]["hooks"][0]["command"], "archer hook codex stop");
        assert!(matches!(
            &hook_changes(&report)[..],
            [UserChange::CodexHooks { created: Created::FileAndDirectory, .. }]
        ));
        assert!(report.notices().contains(&Notice::CodexHooksToTrust { path: fixture.hooks() }));
        assert_eq!(fixture.recorded(), ["codex_hooks"]);

        let undone = fixture.uninstall();

        assert!(
            undone
                .changes()
                .contains(&UserUndone::CodexHooks { deleted: Deleted::FileAndDirectory })
        );
        assert!(!fixture.home().path().exists());
    }

    #[test]
    fn a_second_init_leaves_the_hooks_and_asks_for_no_new_trust() {
        let fixture = Fixture::new();
        fixture.init(Instructions::Decline);
        let before = fs::read(fixture.hooks()).unwrap();

        let report = fixture.init(Instructions::Decline);

        assert_eq!(hook_changes(&report), []);
        assert!(report.notices().contains(&Notice::CodexHooksInstalled { path: fixture.hooks() }));
        assert!(
            !report
                .notices()
                .iter()
                .any(|notice| matches!(notice, Notice::CodexHooksToTrust { .. }))
        );
        assert_eq!(fs::read(fixture.hooks()).unwrap(), before);
        assert_eq!(fixture.recorded(), ["codex_hooks", "codex_mcp_server"]);
    }

    #[test]
    fn the_users_hooks_file_keeps_every_byte_and_its_mode_through_init_and_uninstall() {
        let fixture = Fixture::new();
        fs::create_dir(fixture.home().path()).unwrap();
        let original = "{\r\n    \"hooks\": {\r\n        \"Stop\": [\r\n            {\"hooks\": \
                        [{\"type\": \"command\", \"command\": \"notify-send done\"}]}\r\n        \
                        ]\r\n    },\r\n    \"x\": 1\r\n}\r\n";
        fs::write(fixture.hooks(), original).unwrap();
        fs::set_permissions(fixture.hooks(), fs::Permissions::from_mode(0o600)).unwrap();

        let report = fixture.init(Instructions::Decline);

        let hooks = json_at(&fixture.hooks());
        assert_eq!(hooks["hooks"]["Stop"].as_array().unwrap().len(), 2);
        assert_eq!(hooks["hooks"]["Stop"][0]["hooks"][0]["command"], "notify-send done");
        assert!(
            fs::read_to_string(fixture.hooks()).unwrap().contains("\r\n        \"PostToolUse\"")
        );
        assert!(matches!(
            &hook_changes(&report)[..],
            [UserChange::CodexHooks { created: Created::Nothing, .. }]
        ));

        let undone = fixture.uninstall();

        assert!(undone.changes().contains(&UserUndone::CodexHooks { deleted: Deleted::Nothing }));
        assert_eq!(fs::read_to_string(fixture.hooks()).unwrap(), original);
        assert_eq!(fs::metadata(fixture.hooks()).unwrap().permissions().mode() & 0o777, 0o600);
    }

    #[test]
    fn a_hook_that_looks_like_archers_is_reported_and_left_through_uninstall() {
        let fixture = Fixture::new();
        fs::create_dir(fixture.home().path()).unwrap();
        let lookalike = "/opt/archer/bin/archer hook codex stop";
        let original = serde_json::json!({
            "hooks": { "Stop": [{"hooks": [{"type": "command", "command": lookalike}]}] }
        })
        .to_string();
        fs::write(fixture.hooks(), &original).unwrap();

        let report = fixture.init(Instructions::Decline);

        assert!(report.notices().contains(&Notice::SimilarCodexHook {
            path: fixture.hooks(),
            event: super::HookEvent::Stop,
            command: lookalike.to_owned(),
        }));
        assert_eq!(json_at(&fixture.hooks())["hooks"]["Stop"].as_array().unwrap().len(), 1);

        fixture.uninstall();

        assert_eq!(fs::read_to_string(fixture.hooks()).unwrap(), original);
    }

    #[test]
    fn a_hooks_file_that_is_a_link_is_left_alone() {
        let fixture = Fixture::new();
        fs::create_dir(fixture.home().path()).unwrap();
        let target = fixture.root().join("dotfiles-hooks.json");
        fs::write(&target, "{}").unwrap();
        std::os::unix::fs::symlink(&target, fixture.hooks()).unwrap();

        let report = fixture.init(Instructions::Decline);

        assert_eq!(hook_changes(&report), []);
        assert!(report.notices().iter().any(|notice| matches!(
            notice,
            Notice::SettingsNotReplaceable { path, .. } if *path == fixture.hooks()
        )));
        assert_eq!(fs::read_to_string(&target).unwrap(), "{}");
        assert!(fs::symlink_metadata(fixture.hooks()).unwrap().file_type().is_symlink());
    }

    #[test]
    fn a_hooks_file_archer_cannot_read_is_refused_before_anything_changes() {
        let fixture = Fixture::new();
        fs::create_dir(fixture.home().path()).unwrap();
        fs::write(fixture.hooks(), "{\"hooks\": [").unwrap();

        let refused = fixture.init_with(None, Instructions::Add).unwrap_err();
        assert!(matches!(refused, InstallError::BadCodexHooks { .. }), "{refused:?}");
        assert_eq!(fixture.recorded(), Vec::<String>::new());
        assert_eq!(fs::read_to_string(fixture.hooks()).unwrap(), "{\"hooks\": [");
        assert!(!fixture.home().instructions_file().exists());
    }

    #[test]
    fn init_registers_archers_server_when_codex_has_none() {
        let fixture = Fixture::new();

        let report = fixture.init(Instructions::Decline);

        let command = fixture.archer().display().to_string();
        let codex_home = fixture.home().path().to_owned();
        assert!(report.changes().contains(&UserChange::CodexMcpServer { codex_home, command }));
        assert_eq!(fixture.codex_log(), fixture.add_line());
        assert!(fixture.recorded().contains(&"codex_mcp_server".to_owned()));
        let config = super::config::read(&fixture.home()).unwrap();
        assert!(config.archer_server.unwrap().runs(&fixture.archer().display().to_string()));
    }

    #[test]
    fn a_second_init_reads_the_server_from_config_toml_and_runs_no_codex() {
        let fixture = Fixture::new();
        fixture.init(Instructions::Decline);
        let config = fs::read(fixture.home().config_file()).unwrap();

        let report = fixture.init(Instructions::Decline);

        assert!(report.notices().contains(&Notice::CodexMcpServerAlreadyRegistered));
        assert_eq!(fixture.codex_log(), fixture.add_line());
        assert_eq!(fs::read(fixture.home().config_file()).unwrap(), config);
    }

    #[test]
    fn a_server_that_runs_this_archer_is_archers_even_when_not_recorded() {
        let fixture = Fixture::new();
        fixture.configure(&Fixture::server(&fixture.archer(), ARCHERS_ARGS));

        let report = fixture.init_with(Some(AgentCli::on(&fixture.cli())), Instructions::Decline);

        assert!(report.unwrap().notices().contains(&Notice::CodexMcpServerAlreadyRegistered));
        assert_eq!(fixture.codex_log(), "");
        assert!(fixture.recorded().contains(&"codex_mcp_server".to_owned()));
    }

    #[test]
    fn a_server_named_archer_that_runs_something_else_is_the_users_and_left_alone() {
        let fixture = Fixture::new();
        for args in [ARCHERS_ARGS, "[\"serve\"]"] {
            let theirs = if args == ARCHERS_ARGS {
                fixture.root().join("their/archer")
            } else {
                fixture.archer()
            };
            fixture.configure(&Fixture::server(&theirs, args));

            let report = fixture.init(Instructions::Decline);

            assert!(
                report.notices().contains(&Notice::CodexMcpServerTaken {
                    config: fixture.home().config_file()
                }),
                "{args}"
            );
            assert_eq!(fixture.codex_log(), "");
            assert!(!fixture.recorded().contains(&"codex_mcp_server".to_owned()));
        }

        let undone = fixture.uninstall();

        assert!(
            !undone
                .notices()
                .iter()
                .any(|notice| matches!(notice, Notice::CodexMcpServerKept { .. }))
        );
    }

    #[test]
    fn the_server_archer_registered_for_an_archer_that_moved_is_left_with_a_notice() {
        let fixture = Fixture::new();
        fixture.init(Instructions::Decline);
        let moved = fixture.root().join("moved/archer");

        let report = init(
            &fixture.paths(),
            &fixture.home(),
            &[],
            &moved,
            Some(AgentCli::on(&fixture.cli())),
            Instructions::Decline,
        )
        .unwrap();

        assert!(report.notices().contains(&Notice::CodexMcpServerOutdated {
            config: fixture.home().config_file(),
            command: fixture.archer().display().to_string(),
        }));
        assert_eq!(fixture.codex_log().matches("mcp add").count(), 1);
    }

    #[test]
    fn a_config_toml_archer_cannot_read_changes_nothing_about_mcp() {
        let fixture = Fixture::new();
        fixture.configure("[mcp_servers.archer\n");

        let report = fixture.init(Instructions::Decline);

        assert!(report.notices().iter().any(|notice| matches!(
            notice,
            Notice::CodexConfigUnreadable { config, .. } if *config == fixture.home().config_file()
        )), "{report:?}");
        assert_eq!(fixture.codex_log(), "");
        assert_eq!(
            fs::read_to_string(fixture.home().config_file()).unwrap(),
            "[mcp_servers.archer\n"
        );
    }

    #[test]
    fn inline_hooks_and_hooks_turned_off_in_config_toml_are_noticed() {
        let fixture = Fixture::new();
        fixture.configure("[features]\nhooks = false\n\n[[hooks.Stop]]\n");

        let report = fixture.init_with(None, Instructions::Decline).unwrap();

        let config = fixture.home().config_file();
        assert!(report.notices().contains(&Notice::CodexInlineHooks { config: config.clone() }));
        assert!(report.notices().contains(&Notice::CodexHooksDisabled { config }));
    }

    #[test]
    fn without_codex_on_path_nothing_is_registered_and_the_command_is_given() {
        let fixture = Fixture::new();
        let empty = fixture.root().join("empty-bin");
        fs::create_dir(&empty).unwrap();

        let report = fixture
            .init_with(Some(AgentCli::on(empty.as_os_str())), Instructions::Decline)
            .unwrap();

        let command =
            format!("codex mcp add archer -- {} mcp --agent codex", fixture.archer().display());
        assert!(
            report
                .notices()
                .contains(&Notice::CodexUnavailable { command, because: CodexTrouble::NoCodex }),
            "{report:?}"
        );
        assert!(!fixture.recorded().contains(&"codex_mcp_server".to_owned()));
    }

    #[test]
    fn a_codex_past_its_time_limit_is_stopped_and_its_server_stays_recorded() {
        let fixture = Fixture::new();
        let slow = fixture.root().join("slow-bin");
        fs::create_dir(&slow).unwrap();
        write_script(&slow.join("codex"), "#!/bin/sh\nsleep 30\n");
        let search_path = with_system_tools(&slow);
        let cli = AgentCli { search_path: &search_path, time_limit: Duration::from_millis(300) };
        let started = std::time::Instant::now();

        let report = fixture.init_with(Some(cli), Instructions::Decline).unwrap();

        assert!(started.elapsed() < Duration::from_secs(20), "{:?}", started.elapsed());
        assert!(report.notices().iter().any(|notice| matches!(
            notice,
            Notice::CodexUnavailable { because: CodexTrouble::TimedOut, .. }
        )));
        assert!(fixture.recorded().contains(&"codex_mcp_server".to_owned()));
    }

    #[test]
    fn a_failing_add_is_recorded_and_what_it_said_is_shown() {
        let fixture = Fixture::new();
        let failing = fixture.root().join("failing-bin");
        fs::create_dir(&failing).unwrap();
        write_script(&failing.join("codex"), "#!/bin/sh\necho 'config is read-only' >&2\nexit 1\n");
        warm_up(&failing.join("codex"));
        let search_path = with_system_tools(&failing);

        let report =
            fixture.init_with(Some(AgentCli::on(&search_path)), Instructions::Decline).unwrap();

        assert!(
            report.notices().iter().any(|notice| matches!(
                notice,
                Notice::CodexUnavailable { because: CodexTrouble::CodexFailed { detail }, .. }
                    if detail.contains("config is read-only")
            )),
            "{report:?}"
        );
        assert!(fixture.recorded().contains(&"codex_mcp_server".to_owned()));
    }

    #[test]
    fn uninstall_keeps_archers_server_until_its_table_is_removed_by_hand() {
        let fixture = Fixture::new();
        fixture.init(Instructions::Decline);

        let kept = fixture.uninstall();

        assert!(
            kept.notices()
                .contains(&Notice::CodexMcpServerKept { config: fixture.home().config_file() })
        );
        assert_eq!(fixture.recorded(), ["codex_mcp_server"]);
        assert!(fixture.home().config_file().exists(), "Archer never edits config.toml");
        assert!(
            kept.changes().contains(&UserUndone::CodexHooks { deleted: Deleted::File }),
            "the folder holds config.toml: {kept:?}"
        );

        fs::write(fixture.home().config_file(), "model = \"o4\"\n").unwrap();
        let gone = fixture.uninstall();

        assert_eq!(gone.notices(), []);
        assert_eq!(fixture.recorded(), Vec::<String>::new());
    }

    #[test]
    fn uninstall_leaves_a_server_named_archer_that_is_no_longer_archers_and_keeps_the_record() {
        let fixture = Fixture::new();
        fixture.init(Instructions::Decline);
        fixture.configure(&Fixture::server(Path::new("/usr/local/bin/their-archer"), "[]"));

        let kept = fixture.uninstall();

        assert!(
            kept.notices().contains(&Notice::CodexMcpServerNotArchers {
                config: fixture.home().config_file()
            })
        );
        assert_eq!(fixture.recorded(), ["codex_mcp_server"]);
    }

    #[test]
    fn uninstall_with_an_unreadable_config_keeps_the_record_and_forgetting_drops_it() {
        let fixture = Fixture::new();
        fixture.init(Instructions::Decline);
        fs::write(fixture.home().config_file(), "not toml [").unwrap();

        let kept = fixture.uninstall();

        assert!(
            kept.notices()
                .iter()
                .any(|notice| matches!(notice, Notice::CodexConfigUnreadable { .. }))
        );
        assert_eq!(fixture.recorded(), ["codex_mcp_server"]);

        let forgotten = uninstall_all(&fixture.paths(), &fixture.home(), true).unwrap();

        assert_eq!(
            forgotten.changes(),
            [UserUndone::CodexMcpServerForgotten { config: fixture.home().config_file() }]
        );
        assert_eq!(fixture.codex_log(), fixture.add_line());
        assert_eq!(fixture.recorded(), Vec::<String>::new());
    }

    #[test]
    fn a_codex_folder_that_became_a_link_is_never_removed() {
        let fixture = Fixture::new();
        fixture.init_with(None, Instructions::Decline).unwrap();
        let elsewhere = fixture.root().join("dotfiles-codex");
        fs::rename(fixture.home().path(), &elsewhere).unwrap();
        std::os::unix::fs::symlink(&elsewhere, fixture.home().path()).unwrap();

        let undone = fixture.uninstall();

        assert!(
            undone.changes().contains(&UserUndone::CodexHooks { deleted: Deleted::File }),
            "{undone:?}"
        );
        assert!(fs::symlink_metadata(fixture.home().path()).unwrap().file_type().is_symlink());
        assert!(elsewhere.is_dir());
        assert_eq!(fixture.recorded(), Vec::<String>::new());
    }

    #[test]
    fn a_codex_folder_that_is_a_dangling_link_is_refused_up_front() {
        let fixture = Fixture::new();
        std::os::unix::fs::symlink(fixture.root().join("nowhere"), fixture.home().path()).unwrap();

        let refused = super::check(&fixture.paths(), &fixture.home()).unwrap_err();

        assert!(
            matches!(&refused, InstallError::BadCodexHooks { detail, .. } if detail.contains("does not exist")),
            "{refused:?}"
        );
        assert_eq!(fixture.recorded(), Vec::<String>::new());
    }

    #[test]
    fn a_user_manifest_of_an_unknown_version_is_refused_up_front_naming_init_codex() {
        let fixture = Fixture::new();
        let manifest = fixture.root().join("state/archer/install/manifest.json");
        fs::create_dir_all(manifest.parent().unwrap()).unwrap();
        fs::write(&manifest, "{\"v\": 3, \"changes\": []}").unwrap();

        let refused = super::check(&fixture.paths(), &fixture.home()).unwrap_err();

        assert!(matches!(refused, InstallError::BadUserManifest { .. }), "{refused:?}");
        assert!(refused.to_string().contains("`archer init --codex`"), "{refused}");
        assert!(!fixture.home().path().exists());
    }

    /// The user-level manifest at `path` as Archer wrote it before version 2: `v` 1, and no
    /// record naming Codex's folder.
    fn write_as_version_1(path: &Path) -> String {
        let mut manifest: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(path).unwrap()).unwrap();
        manifest["v"] = 1.into();
        for change in manifest["changes"].as_array_mut().unwrap() {
            change.as_object_mut().unwrap().remove("codex_home");
        }
        let v1 = manifest.to_string();
        fs::write(path, &v1).unwrap();
        v1
    }

    #[test]
    fn a_user_manifest_of_version_1_is_read_for_codexs_folder_now_and_written_again_as_version_2() {
        let fixture = Fixture::new();
        fixture.init(Instructions::Add);
        let manifest = fixture.root().join("state/archer/install/manifest.json");
        let v1 = write_as_version_1(&manifest);

        super::check(&fixture.paths(), &fixture.home()).unwrap();
        assert!(super::installed(&fixture.paths()).unwrap());
        assert_eq!(fs::read_to_string(&manifest).unwrap(), v1, "reading writes nothing");
        fixture.init(Instructions::Add);
        assert_eq!(fs::read_to_string(&manifest).unwrap(), v1, "nothing changed, so nothing saved");
        fs::remove_file(fixture.hooks()).unwrap();
        fixture.init(Instructions::Add);

        let written: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(&manifest).unwrap()).unwrap();
        assert_eq!(written["v"], 2);
        let homes: Vec<_> = written["changes"]
            .as_array()
            .unwrap()
            .iter()
            .map(|change| &change["codex_home"])
            .collect();
        assert_eq!(homes.len(), 3, "{written}");
        assert!(homes.iter().all(|home| *home == &serde_json::json!(fixture.home().path())));
    }

    #[test]
    fn uninstall_undoes_what_a_user_manifest_of_version_1_records() {
        let fixture = Fixture::new();
        fixture.init_with(None, Instructions::Add).unwrap();
        write_as_version_1(&fixture.root().join("state/archer/install/manifest.json"));

        fixture.uninstall();

        assert_eq!(fixture.recorded(), Vec::<String>::new());
        assert!(!fixture.hooks().exists());
        assert!(!fixture.home().instructions_file().exists());
    }

    #[test]
    fn init_without_mcp_runs_no_codex() {
        let fixture = Fixture::new();

        fixture.init_with(None, Instructions::Decline).unwrap();

        assert_eq!(fixture.codex_log(), "");
        assert_eq!(fixture.recorded(), ["codex_hooks"]);
    }

    #[test]
    fn instructions_go_in_codexs_own_agents_md_and_leave_with_it() {
        let fixture = Fixture::new();

        let report = fixture.init_with(None, Instructions::Add).unwrap();

        let file = fixture.home().instructions_file();
        assert_eq!(fs::read_to_string(&file).unwrap(), instructions::BLOCK);
        assert!(report.changes().contains(&UserChange::CodexInstructions {
            codex_home: fixture.home().path().to_owned(),
            created: Created::File
        }));
        assert_eq!(fixture.recorded(), ["codex_hooks", "codex_instructions"]);

        let undone = fixture.uninstall();

        assert!(
            undone.changes().contains(&UserUndone::CodexInstructions { deleted: Deleted::File })
        );
        assert!(!file.exists());
        assert!(!fixture.home().path().exists());
    }

    #[test]
    fn the_users_agents_md_keeps_its_text_and_uninstall_removes_only_the_block() {
        let fixture = Fixture::new();
        fs::create_dir(fixture.home().path()).unwrap();
        let file = fixture.home().instructions_file();
        let original = "# My rules\n\nAlways run the tests.\n";
        fs::write(&file, original).unwrap();

        fixture.init_with(None, Instructions::Add).unwrap();

        let text = fs::read_to_string(&file).unwrap();
        assert!(text.starts_with(original), "{text}");
        assert!(text.ends_with(instructions::BLOCK), "{text}");

        fixture.uninstall();

        assert_eq!(fs::read_to_string(&file).unwrap(), original);
    }

    #[test]
    fn instructions_are_left_out_while_agents_override_md_hides_agents_md() {
        let fixture = Fixture::new();
        fs::create_dir(fixture.home().path()).unwrap();
        let override_file = fixture.home().path().join("AGENTS.override.md");
        fs::write(&override_file, "# Mine\n").unwrap();

        let report = fixture.init_with(None, Instructions::Add).unwrap();

        let path = fixture.home().instructions_file();
        assert!(report.notices().contains(&Notice::CodexInstructionsOverridden {
            path: path.clone(),
            override_file: override_file.clone(),
        }));
        assert!(!path.exists());
        assert_eq!(fs::read_to_string(override_file).unwrap(), "# Mine\n");
        assert!(!super::instructions::would_write(&fixture.home()).unwrap());
    }

    #[test]
    fn instructions_nobody_was_asked_about_are_left_out_and_reported() {
        let fixture = Fixture::new();

        let report = fixture.init_with(None, Instructions::Unasked).unwrap();

        let path = fixture.home().instructions_file();
        assert!(
            report.notices().contains(&Notice::CodexInstructionsNotAsked { path: path.clone() })
        );
        assert!(!path.exists());
    }

    #[test]
    fn codex_home_is_codex_home_or_dot_codex_in_home_and_never_relative() {
        let vars = |codex: Option<&str>, home: Option<&str>| {
            CodexHome::from_vars(|name| match name {
                "CODEX_HOME" => codex.map(OsString::from),
                "HOME" => home.map(OsString::from),
                _ => None,
            })
        };

        assert_eq!(
            vars(Some("/srv/codex"), Some("/home/ana")).unwrap().path(),
            Path::new("/srv/codex")
        );
        assert_eq!(vars(None, Some("/home/ana")).unwrap().path(), Path::new("/home/ana/.codex"));
        assert!(matches!(
            vars(Some("codex"), Some("/home/ana")),
            Err(InstallError::NoCodexHome { .. })
        ));
        assert!(matches!(vars(None, None), Err(InstallError::NoCodexHome { .. })));
    }

    #[test]
    fn a_codex_home_that_is_not_utf8_is_refused_before_anything_is_recorded() {
        use std::os::unix::ffi::OsStringExt;
        let not_utf8 = || OsString::from_vec(b"/srv/co\xffdex".to_vec());
        let vars = |codex: Option<OsString>, home: Option<OsString>| {
            CodexHome::from_vars(|name| match name {
                "CODEX_HOME" => codex.clone(),
                "HOME" => home.clone(),
                _ => None,
            })
        };

        let codex = vars(Some(not_utf8()), Some(OsString::from("/home/ana"))).unwrap_err();
        let home = vars(None, Some(not_utf8())).unwrap_err();

        assert!(matches!(codex, InstallError::NoCodexHome { .. }), "{codex:?}");
        assert_eq!(
            codex.to_string(),
            "Archer cannot tell where Codex keeps its files: CODEX_HOME is `/srv/co\u{fffd}dex`, \
             which is not valid UTF-8, so Archer could not record what it adds there; set it to \
             a path that is, or unset it for ~/.codex"
        );
        assert!(matches!(home, InstallError::NoCodexHome { .. }), "{home:?}");
        assert_eq!(
            home.to_string(),
            "Archer cannot tell where Codex keeps its files: HOME is `/srv/co\u{fffd}dex`, \
             which is not valid UTF-8, so Archer could not record what it adds to ~/.codex; set \
             CODEX_HOME to Codex's folder by a path that is"
        );
    }

    #[test]
    fn trouble_with_codex_is_one_flat_json_notice() {
        let notice = Notice::CodexUnavailable {
            command: "codex mcp add archer -- /bin/archer mcp --agent codex".to_owned(),
            because: CodexTrouble::CodexFailed { detail: "no".to_owned() },
        };

        assert_eq!(
            serde_json::to_value(notice).unwrap(),
            serde_json::json!({
                "kind": "codex_unavailable",
                "command": "codex mcp add archer -- /bin/archer mcp --agent codex",
                "because": "codex_failed",
                "detail": "no",
            })
        );
    }
}
