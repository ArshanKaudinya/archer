//! Installing and removing what `archer init` adds to a repository, recorded in a manifest:
//! the git hooks, and the Claude Code hooks in the worktree's personal settings.
//!
//! Both commands hold an exclusive lock beside the manifest from start to end, so runs at
//! the same time take turns. [`init`] inspects every hook and the Claude Code settings
//! before it changes anything, so a refusal leaves the repository as it was. Each change is
//! recorded in the manifest before it is made, and its record removed if it fails: a crash
//! in between leaves a record of a change that did not happen, which [`uninstall`] skips,
//! never a change it does not know about. [`uninstall`] undoes only what the manifest
//! records: a git hook only while it is as Archer left it, and Claude Code hooks told by
//! their command. It saves the manifest after each change it undoes.

mod claude;
mod hook;
mod manifest;

use std::fmt;
use std::fs::{self, File};
use std::io::{self, Read};
use std::path::{Path, PathBuf};

use serde::ser::SerializeStruct;
use serde::{Deserialize, Serialize, Serializer};

use crate::escape;
use crate::git::{GitError, Repo};
use crate::paths;
pub use claude::ClaudeEvent;
use hook::Plan;
pub use hook::{Hook, HookManager};
use manifest::Manifest;

/// Far larger than any file Archer writes, so a larger one has been changed.
const MAX_WRITTEN_BYTES: u64 = 1 << 20;

/// One change `archer init` made to a repository. Git hooks are recorded by name, so that
/// the record still applies after the repository moves: both commands act on the hooks
/// directory git uses now. The manifest records these, and `init` reports them.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum Change {
    /// Archer wrote its hook where there was none.
    Wrote {
        /// The hook.
        hook: Hook,
        /// What Archer wrote, so that it is removed only while unchanged.
        blake3: ContentHash,
    },
    /// Archer moved someone else's hook to `<hook>.archer-chained` to put its own in its
    /// place.
    Moved {
        /// The hook.
        hook: Hook,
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
    /// Archer added `line` to the repository's `info/exclude`, so that git ignores the
    /// settings file it created.
    Excluded {
        /// The line.
        line: ExcludeLine,
        /// What Archer created for it.
        created: Created,
    },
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

/// A key of Claude Code's settings that Archer may add: `hooks`, or an event in it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub enum SettingsKey {
    /// `hooks`.
    Hooks,
    /// An event in `hooks`, such as `Stop`.
    Event(ClaudeEvent),
}

impl TryFrom<String> for SettingsKey {
    type Error = String;

    fn try_from(name: String) -> Result<Self, Self::Error> {
        if name == "hooks" {
            return Ok(Self::Hooks);
        }
        ClaudeEvent::ALL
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
}

/// A line Archer adds to `info/exclude`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ExcludeLine {
    /// The worktree's personal Claude Code settings.
    #[serde(rename = "/.claude/settings.local.json")]
    ClaudeSettings,
}

impl ExcludeLine {
    /// The line, as it is in the file.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::ClaudeSettings => "/.claude/settings.local.json",
        }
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
        event: ClaudeEvent,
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
}

impl fmt::Display for Notice {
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
/// as `{"v": 1, "changes": […], "notices": […]}`.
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
        let mut report = serializer.serialize_struct("Report", 3)?;
        report.serialize_field("v", &1)?;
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
/// its Claude Code hooks in the worktree's personal settings, and records each change in
/// the manifest. A git hook already installed is left as it is, unless it is unchanged but
/// out of date, when it is rewritten. A settings file Archer creates is excluded from git
/// unless git already ignores it, and a settings file git tracks is left alone.
///
/// Nothing is changed for a git hook that a hook manager owns, that git does not run, or
/// that is in a directory git tracks; the report says why, and what to add instead.
///
/// # Errors
///
/// [`InstallError::SharedHooksDir`], [`InstallError::ChainedHookTaken`],
/// [`InstallError::NoHooksDir`] or [`InstallError::BadSettings`] before anything is
/// changed. [`InstallError::Io`] when a file cannot be changed, after the changes before it
/// were made and recorded; [`uninstall`] undoes them.
pub fn init(repo: &Repo, archer: &Path) -> Result<Report<Change>, InstallError> {
    let hooks_dir = hooks_dir(repo, true)?;
    if !hooks_dir.starts_with(repo.common_dir()) && !hooks_dir.starts_with(repo.worktree()) {
        return Err(InstallError::SharedHooksDir { path: hooks_dir });
    }
    let tracked = repo.tracks(&hooks_dir)?;
    let mut manifest = Manifest::open(&paths::install_manifest(repo.common_dir()))?;
    let installed = install_all(&mut manifest, repo, &hooks_dir, tracked, archer);
    let closed = manifest.close();
    let report = installed?;
    closed?;
    Ok(report)
}

/// The personal Claude Code settings file of `worktree`, where `init` adds Archer's hooks.
#[must_use]
pub fn claude_settings(worktree: &Path) -> PathBuf {
    claude::settings_path(worktree)
}

/// The file of `repo` where `init` adds the line that keeps a settings file it created out
/// of git.
#[must_use]
pub fn exclude_file(repo: &Repo) -> PathBuf {
    claude::exclude_path(repo)
}

/// Whether `archer init` has changed anything in `repo` that the manifest still records.
/// It only reads, and takes no lock, so that an agent's hook can afford to ask.
///
/// # Errors
///
/// [`InstallError::BadManifest`] when the manifest cannot be used, and
/// [`InstallError::Io`] when it cannot be read.
pub fn is_installed(repo: &Repo) -> Result<bool, InstallError> {
    manifest::records_any_change(&paths::install_manifest(repo.common_dir()))
}

/// Undoes what the manifest records, newest first, saving the manifest after each change,
/// and removes the manifest once nothing is left in it. A file that changed since, or that
/// cannot go back because its place is taken, is kept, reported, and stays in the
/// manifest. A file or worktree that is already gone is dropped from it.
///
/// Archer's Claude Code hooks, told by their command, are removed from the settings of
/// every recorded worktree that still exists, and from this worktree's even when it is not
/// recorded. Nothing else in a settings file changes.
///
/// # Errors
///
/// [`InstallError::BadManifest`] when the manifest cannot be read or records a file other
/// than Archer's hooks in the hooks directory, and [`InstallError::Io`] when a file cannot
/// be inspected, removed or moved. What was undone before that stays undone and out of the
/// manifest, and running `uninstall` again finishes the rest.
pub fn uninstall(repo: &Repo) -> Result<Report<Undone>, InstallError> {
    let manifest_path = paths::install_manifest(repo.common_dir());
    if metadata_if_exists(&manifest_path)?.is_none() {
        return Ok(Report::default());
    }
    let hooks_dir = hooks_dir(repo, false)?;
    let mut manifest = Manifest::open(&manifest_path)?;
    let undone = undo_all(&mut manifest, &hooks_dir, repo);
    let closed = manifest.close();
    let report = undone?;
    closed?;
    Ok(report)
}

fn install_all(
    manifest: &mut Manifest,
    repo: &Repo,
    hooks_dir: &Path,
    tracked: bool,
    archer: &Path,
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
        install_hooks(manifest, hooks_dir, archer)?
    };
    claude::install(manifest, repo, &mut report)?;
    Ok(report)
}

fn install_hooks(
    manifest: &mut Manifest,
    hooks_dir: &Path,
    archer: &Path,
) -> Result<Report<Change>, InstallError> {
    let mut plans = Vec::new();
    for hook in Hook::ALL {
        let recorded = last_wrote(manifest, hook).map(|(_, hash)| hash);
        let expected = hook.script(archer, has_moved(manifest, hook));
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
                if let Some((index, old)) = last_wrote(manifest, hook) {
                    let script = hook.script(archer, has_moved(manifest, hook));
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
                let script = hook.script(archer, has_moved(manifest, hook));
                let change = Change::Wrote { hook, blake3: ContentHash::of(&script) };
                make(change, manifest, &mut report, || hook::write(&path, &script))?;
            }
            Plan::Chain => {
                let aside = hook.chained_path(hooks_dir);
                let moved = Change::Moved { hook };
                make(moved, manifest, &mut report, || {
                    hook::move_without_replacing(&path, &aside).map_err(|source| InstallError::Io {
                        action: "move aside the hook",
                        path: path.clone(),
                        source,
                    })
                })?;
                let script = hook.script(archer, true);
                let change = Change::Wrote { hook, blake3: ContentHash::of(&script) };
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

/// The index and hash of the latest record of Archer writing `hook`.
fn last_wrote(manifest: &Manifest, hook: Hook) -> Option<(usize, ContentHash)> {
    manifest.changes().iter().enumerate().rev().find_map(|(index, change)| match change {
        Change::Wrote { hook: wrote, blake3 } if *wrote == hook => Some((index, blake3.clone())),
        _ => None,
    })
}

/// Whether the manifest says Archer moved the user's `hook` aside.
fn has_moved(manifest: &Manifest, hook: Hook) -> bool {
    manifest.changes().contains(&Change::Moved { hook })
}

/// Records `change`, then makes it with `perform`, which either makes it or leaves things
/// as they were. When it fails, the record goes too.
fn make(
    change: Change,
    manifest: &mut Manifest,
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
    manifest: &mut Manifest,
    hooks_dir: &Path,
    repo: &Repo,
) -> Result<Report<Undone>, InstallError> {
    let mut report = Report::default();
    let current = match WorktreeId::of(repo) {
        Ok(id) => Some(id),
        Err(InstallError::UnknownWorktree { .. }) => None,
        Err(error) => return Err(error),
    };
    if let Some(current) = &current
        && claude::recorded(manifest.changes(), current).is_none()
        && let Undo::Done(deleted) = claude::uninstall(repo.worktree(), None)?
    {
        report.change(Undone::ClaudeHooks { worktree: current.clone(), deleted });
    }
    for index in (0..manifest.changes().len()).rev() {
        match undo(&manifest.changes()[index], hooks_dir, repo, current.as_ref())? {
            Undo::Done(undone) => {
                manifest.remove(index)?;
                report.change(undone);
            }
            Undo::Gone => manifest.remove(index)?,
            Undo::Kept(notice) => report.notice(notice),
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

fn undo(
    change: &Change,
    hooks_dir: &Path,
    repo: &Repo,
    current: Option<&WorktreeId>,
) -> Result<Undo<Undone>, InstallError> {
    match change {
        Change::ClaudeHooks { worktree, created, added_keys } => {
            let undo = match claude::locate(repo, worktree, current)? {
                Some(path) => claude::uninstall(&path, Some((*created, added_keys)))?,
                None => Undo::Gone,
            };
            Ok(undo.map(|deleted| Undone::ClaudeHooks { worktree: worktree.clone(), deleted }))
        }
        Change::Excluded { line, created } => Ok(claude::unexclude(repo, *line, *created)?
            .map(|deleted| Undone::Excluded { line: *line, deleted })),
        Change::Wrote { hook, blake3 } => {
            let path = &hook.path(hooks_dir);
            let Some(metadata) = metadata_if_exists(path)? else {
                return Ok(Undo::Gone);
            };
            if !metadata.is_file() || metadata.len() > MAX_WRITTEN_BYTES {
                return Ok(Undo::Kept(Notice::Edited { path: path.clone() }));
            }
            let mut content = Vec::new();
            File::open(path)
                .and_then(|file| file.take(MAX_WRITTEN_BYTES).read_to_end(&mut content))
                .map_err(|source| InstallError::Io {
                    action: "read",
                    path: path.clone(),
                    source,
                })?;
            if ContentHash::of(&content) != *blake3 {
                return Ok(Undo::Kept(Notice::Edited { path: path.clone() }));
            }
            fs::remove_file(path).map_err(|source| InstallError::Io {
                action: "remove",
                path: path.clone(),
                source,
            })?;
            Ok(Undo::Done(Undone::Wrote { hook: *hook }))
        }
        Change::Moved { hook } => {
            let (from, to) = (&hook.path(hooks_dir), &hook.chained_path(hooks_dir));
            if metadata_if_exists(to)?.is_none() {
                return Ok(Undo::Gone);
            }
            match hook::move_without_replacing(to, from) {
                Ok(()) => Ok(Undo::Done(Undone::Moved { hook: *hook })),
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
                    Ok(Undo::Kept(Notice::OriginalTaken { from: from.clone(), to: to.clone() }))
                }
                Err(source) => {
                    Err(InstallError::Io { action: "move back", path: to.clone(), source })
                }
            }
        }
    }
}

/// The hooks directory of `repo`, canonical, so that where it is can be told. When it is
/// the repository's own and missing, as after `git init --template=`, it is created if
/// `create_own` is set: an empty hooks directory is git's own default.
fn hooks_dir(repo: &Repo, create_own: bool) -> Result<PathBuf, InstallError> {
    let path = repo.hooks_dir()?;
    match fs::canonicalize(&path) {
        Ok(canonical) if canonical.is_dir() => Ok(canonical),
        Ok(_) => Err(InstallError::NoHooksDir { path }),
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            let own = repo.common_dir().join("hooks");
            let is_own = path.file_name() == own.file_name()
                && path
                    .parent()
                    .and_then(|parent| fs::canonicalize(parent).ok())
                    .is_some_and(|parent| parent == repo.common_dir());
            if !(create_own && is_own) {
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

fn hook_name(path: &Path) -> String {
    path.file_name().map_or_else(|| shown(path), |name| shown(Path::new(name)))
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::os::unix::fs::PermissionsExt;
    use std::path::{Path, PathBuf};
    use std::process::Command;

    use tempfile::TempDir;

    use super::{
        Change, ClaudeEvent, Created, Deleted, ExcludeLine, Hook, InstallError, Notice, Report,
        SettingsKey, Undone, WorktreeId, claude_settings, exclude_file, init, is_installed,
        uninstall,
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
            for dir in ["repo", "home", "bin"] {
                fs::create_dir(fixture.root().join(dir)).unwrap();
            }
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
            init(&self.repo(), &self.archer()).unwrap()
        }

        fn uninstall(&self) -> Report<Undone> {
            uninstall(&self.repo()).unwrap()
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

    fn write_script(path: &Path, content: &str, mode: u32) {
        fs::write(path, content).unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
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
        assert_eq!(report.changes().len(), 4, "{report:?}");
        assert!(wrote(Hook::PostCommit)(&report.changes()[0]), "{report:?}");
        assert!(wrote(Hook::PostRewrite)(&report.changes()[1]), "{report:?}");
        assert_eq!(report.notices(), []);
        for hook in ["post-commit", "post-rewrite"] {
            assert_eq!(mode(&hooks.join(hook)), 0o755, "{hook}");
        }
        let manifest: serde_json::Value =
            serde_json::from_str(&fixture.manifest().unwrap()).unwrap();
        assert_eq!(manifest["v"], 1);
        assert_eq!(manifest["changes"][0]["kind"], "wrote");
        assert_eq!(manifest["changes"][0]["hook"], "post-commit");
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
        assert_eq!(report.changes()[0], Change::Moved { hook: Hook::PostCommit }, "{report:?}");
        fixture.commit("First");
        assert_eq!(fixture.archer_log(), "archer notify commit\n");
        assert!(touched.exists(), "the existing hook did not run");

        let report = fixture.uninstall();

        assert_eq!(report.changes().len(), 5, "{report:?}");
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

        let error = init(&fixture.repo(), &fixture.archer()).unwrap_err();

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

        let report = init(&fixture.repo(), &moved).unwrap();

        let hook = fixture.hooks().join("post-commit");
        assert_eq!(report.changes(), []);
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

        let report = init(&fixture.repo(), &fixture.root().join("moved-archer")).unwrap();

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
        assert_eq!(fixture.recorded(), ["excluded", "claude_hooks"]);
    }

    #[test]
    fn init_from_a_linked_worktree_installs_in_the_shared_hooks_directory() {
        let fixture = Fixture::new();
        fixture.commit("First");
        let linked = fixture.root().join("linked");
        fixture.git(&["worktree", "add", "-q", "-b", "side", linked.to_str().unwrap()]);

        init(&Repo::discover(&linked).unwrap(), &fixture.archer()).unwrap();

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
        assert_eq!(
            report.notices(),
            [
                Notice::Edited { path: hook.clone() },
                Notice::OriginalTaken { from: hook, to: chained.clone() }
            ]
        );
        assert_eq!(fs::read_to_string(chained).unwrap(), "#!/bin/sh\n");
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

        let error = init(&fixture.repo(), &fixture.archer()).unwrap_err();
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

        let error = init(&fixture.repo(), &fixture.archer()).unwrap_err();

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
            (r#"{"v":2,"changes":[]}"#.to_owned(), "its version is not 1"),
            (
                format!(
                    r#"{{"v":1,"changes":[{{"kind":"wrote","hook":"post-commit","blake3":"{hash}","path":"/x"}}]}}"#
                ),
                "unknown field",
            ),
            (
                format!(
                    r#"{{"v":1,"changes":[{{"kind":"wrote","hook":"pre-commit","blake3":"{hash}"}}]}}"#
                ),
                "unknown variant `pre-commit`",
            ),
            (
                r#"{"v":1,"changes":[{"kind":"moved","hook":"../../victim"}]}"#.to_owned(),
                "unknown variant",
            ),
            (
                r#"{"v":1,"changes":[{"kind":"wrote","hook":"post-commit","blake3":"abc"}]}"#
                    .to_owned(),
                "is not a BLAKE3 hash",
            ),
            (
                r#"{"v":1,"changes":[{"kind":"deleted","hook":"post-commit"}]}"#.to_owned(),
                "unknown variant",
            ),
        ] {
            fs::write(&manifest, &content).unwrap();

            let error = uninstall(&fixture.repo()).unwrap_err();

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
        let again = init(&repo, &fixture.archer()).unwrap();
        let removed = uninstall(&repo).unwrap();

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

            std::thread::scope(|scope| {
                for _ in 0..RUNS {
                    scope.spawn(|| {
                        start.wait();
                        let _ = init(&repo, &fixture.archer());
                    });
                }
            });
            uninstall(&repo).unwrap();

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

        assert!(uninstall(&fixture.repo()).is_err());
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
        assert_eq!(fixture.recorded(), ["excluded", "claude_hooks"]);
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

        let error = init(&fixture.repo(), &fixture.archer()).unwrap_err();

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
        let events: serde_json::Map<_, _> = super::ClaudeEvent::ALL
            .into_iter()
            .map(|event| (event.hook_event_name().to_owned(), serde_json::json!([event.group()])))
            .collect();
        serde_json::json!({ "hooks": events })
    }

    fn all_keys() -> Vec<SettingsKey> {
        let mut keys = vec![SettingsKey::Hooks];
        keys.extend(ClaudeEvent::ALL.map(SettingsKey::Event));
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
            report.changes()[2..],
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
            removed.changes(),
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
        assert_eq!(merged["hooks"]["Stop"][1], super::ClaudeEvent::Stop.group());
        assert_eq!(merged["hooks"]["PreToolUse"].as_array().unwrap().len(), 1);
        assert_eq!(merged["hooks"]["SessionStart"], archers_settings()["hooks"]["SessionStart"]);
        assert_eq!(mode(&fixture.settings()), 0o640);
        assert_eq!(
            report.changes()[2..],
            [Change::ClaudeHooks {
                worktree: WorktreeId::Main,
                created: Created::Nothing,
                added_keys: [
                    ClaudeEvent::PostToolUse,
                    ClaudeEvent::PostToolUseFailure,
                    ClaudeEvent::UserPromptSubmit,
                    ClaudeEvent::SessionStart,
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

            let error = init(&fixture.repo(), &fixture.archer()).unwrap_err();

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

        let error = init(&fixture.repo(), &fixture.archer()).unwrap_err();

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
        assert_eq!(fixture.manifest(), None);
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

        assert_eq!(report.changes(), []);
        assert!(
            report.notices().contains(&Notice::ClaudeHooksInstalled { path: fixture.settings() })
        );
        assert_eq!(fs::read(fixture.settings()).unwrap(), settings);
        assert!(is_installed(&fixture.repo()).unwrap());
        assert_eq!(fixture.recorded(), ["claude_hooks"]);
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
        assert_eq!(fixture.recorded(), ["wrote", "wrote", "claude_hooks"]);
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
        init(&linked_repo, &fixture.archer()).unwrap();
        init(&Repo::discover(&gone).unwrap(), &fixture.archer()).unwrap();
        fs::remove_dir_all(&gone).unwrap();

        let report = uninstall(&linked_repo).unwrap();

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
        fs::write(&manifest, r#"{"v":1,"changes":[{"kind":"moved","hook":"post-commit"}]}"#)
            .unwrap();

        let report = fixture.uninstall();

        assert!(report.changes().contains(&Undone::ClaudeHooks {
            worktree: WorktreeId::Main,
            deleted: Deleted::Nothing
        }));
        let without_record_of_added_keys: serde_json::Map<String, serde_json::Value> =
            ClaudeEvent::ALL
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

        fixture.uninstall();

        assert_eq!(fs::read_to_string(fixture.settings()).unwrap(), "{}");
        assert_eq!(fixture.manifest(), None);
    }

    #[test]
    fn uninstall_leaves_settings_it_cannot_read_and_reports_them() {
        let fixture = Fixture::new();
        fixture.init();
        fs::write(fixture.settings(), "{ broken").unwrap();

        let report = fixture.uninstall();

        let notices = report.notices();
        let [Notice::ClaudeHooksKept { path, detail }] = notices.as_slice() else {
            panic!("{report:?}");
        };
        assert_eq!(*path, fixture.settings());
        assert!(detail.starts_with("it is not valid JSON"), "{detail}");
        assert!(!fixture.hooks().join("post-commit").exists());
        assert_eq!(fs::read_to_string(fixture.settings()).unwrap(), "{ broken");
        assert_eq!(fixture.recorded(), ["claude_hooks"]);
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

            let error = uninstall(&fixture.repo()).unwrap_err();

            assert!(matches!(error, InstallError::BadManifest { .. }), "{content}: {error:?}");
        }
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
    fn a_moved_repository_is_restored_whole_by_uninstall() {
        let fixture = Fixture::new();
        let exclude = fs::read(fixture.exclude()).unwrap();
        fixture.init();
        let moved = fixture.root().join("moved");
        fs::rename(fixture.worktree(), &moved).unwrap();

        let report = uninstall(&Repo::discover(&moved).unwrap()).unwrap();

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
        let only_a_hook = r#"{"v":1,"changes":[{"kind":"moved","hook":"post-commit"}]}"#;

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
        let [.., Notice::SettingsNotReplaceable { detail, .. }] = notices.as_slice() else {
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
                event: ClaudeEvent::Stop,
                command: "/usr/local/bin/archer hook claude stop".to_owned(),
            }]
        );
        assert_eq!(json_at(&fixture.settings())["hooks"]["Stop"].as_array().unwrap().len(), 1);

        fixture.uninstall();

        assert_eq!(fs::read_to_string(fixture.settings()).unwrap(), original);
    }

    #[test]
    fn a_temporary_file_a_crash_left_does_not_keep_the_settings_directory() {
        let fixture = Fixture::new();
        fixture.init();
        fs::write(fixture.worktree().join(".claude/settings.local.json.archer-new"), "{").unwrap();

        fixture.uninstall();

        assert!(!fixture.worktree().join(".claude").exists());
    }
}
