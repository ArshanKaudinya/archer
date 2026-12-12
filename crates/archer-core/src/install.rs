//! Installing and removing what `archer init` adds to a repository, recorded in a manifest.
//!
//! Both commands hold an exclusive lock beside the manifest from start to end, so runs at
//! the same time take turns. [`init`] inspects every hook before it changes anything, so a
//! refusal leaves the repository as it was. Each change is recorded in the manifest before
//! it is made, and its record removed if it fails: a crash in between leaves a record of a
//! change that did not happen, which [`uninstall`] skips, never a change it does not know
//! about. [`uninstall`] undoes only what the manifest records, only while the files are as
//! Archer left them, and saves the manifest after each change it undoes.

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
use hook::Plan;
pub use hook::{Hook, HookManager};
use manifest::Manifest;

/// Far larger than any file Archer writes, so a larger one has been changed.
const MAX_WRITTEN_BYTES: u64 = 1 << 20;

/// One change `archer init` made to a repository, by hook name, so that it still applies
/// after the repository moves. Both commands act on the hooks directory git uses now. The
/// manifest records these, and both commands report them.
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
    /// `uninstall` could not move a file back to `from`, because something else is there.
    /// It stays at `to`, and its record stays too.
    OriginalTaken {
        /// Where the file was before `init`.
        from: PathBuf,
        /// Where it is now.
        to: PathBuf,
    },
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
            Self::OriginalTaken { from, to } => write!(
                f,
                "Left your hook at {}: something else is at {}. Move it back yourself once \
                 that is sorted out.",
                shown(to),
                shown(from)
            ),
        }
    }
}

/// One thing a command did or reported.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Entry {
    /// A change it made or undid.
    Change(Change),
    /// Anything else it has to say.
    Notice(Notice),
}

/// What [`init`] or [`uninstall`] did, in order: one hook after the other for `init`, and
/// newest change first for `uninstall`. It serializes as `{"v": 1, "changes": […],
/// "notices": […]}`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Report {
    entries: Vec<Entry>,
}

impl Report {
    /// Everything the command did or reported, in order.
    #[must_use]
    pub fn entries(&self) -> &[Entry] {
        &self.entries
    }

    fn changes(&self) -> Vec<Change> {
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

    fn change(&mut self, change: Change) {
        self.entries.push(Entry::Change(change));
    }

    fn notice(&mut self, notice: Notice) {
        self.entries.push(Entry::Notice(notice));
    }
}

impl Serialize for Report {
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

/// Installs Archer's git hooks in `repo`, so that they run the `archer` at `archer`, and
/// records each change in the manifest. A hook already installed is left as it is, unless
/// it is unchanged but out of date, when it is rewritten.
///
/// Nothing is changed for a hook that a hook manager owns, that git does not run, or that
/// is in a directory git tracks; the report says why, and what to add instead.
///
/// # Errors
///
/// [`InstallError::SharedHooksDir`], [`InstallError::ChainedHookTaken`] or
/// [`InstallError::NoHooksDir`] before anything is changed. [`InstallError::Io`] when a
/// file cannot be changed, after the changes before it were made and recorded; [`uninstall`]
/// undoes them.
pub fn init(repo: &Repo, archer: &Path) -> Result<Report, InstallError> {
    let hooks_dir = hooks_dir(repo, true)?;
    if !hooks_dir.starts_with(repo.common_dir()) && !hooks_dir.starts_with(repo.worktree()) {
        return Err(InstallError::SharedHooksDir { path: hooks_dir });
    }
    if repo.tracks(&hooks_dir)? {
        let mut report = Report::default();
        for hook in Hook::ALL {
            report.notice(Notice::HooksDirTracked {
                path: hook.path(&hooks_dir),
                line: hook.manual_line().to_owned(),
            });
        }
        return Ok(report);
    }
    let mut manifest = Manifest::open(&paths::install_manifest(repo.common_dir()))?;
    let installed = install_hooks(&mut manifest, &hooks_dir, archer);
    let closed = manifest.close();
    let report = installed?;
    closed?;
    Ok(report)
}

/// Undoes what the manifest records, newest first, saving the manifest after each change,
/// and removes the manifest once nothing is left in it. A file that changed since, or that
/// cannot go back because its place is taken, is kept, reported, and stays in the
/// manifest. A file that is already gone is dropped from it.
///
/// # Errors
///
/// [`InstallError::BadManifest`] when the manifest cannot be read or records a file other
/// than Archer's hooks in the hooks directory, and [`InstallError::Io`] when a file cannot
/// be inspected, removed or moved. What was undone before that stays undone and out of the
/// manifest, and running `uninstall` again finishes the rest.
pub fn uninstall(repo: &Repo) -> Result<Report, InstallError> {
    let manifest_path = paths::install_manifest(repo.common_dir());
    if metadata_if_exists(&manifest_path)?.is_none() {
        return Ok(Report::default());
    }
    let hooks_dir = hooks_dir(repo, false)?;
    let mut manifest = Manifest::open(&manifest_path)?;
    let undone = undo_all(&mut manifest, &hooks_dir);
    let closed = manifest.close();
    let report = undone?;
    closed?;
    Ok(report)
}

fn install_hooks(
    manifest: &mut Manifest,
    hooks_dir: &Path,
    archer: &Path,
) -> Result<Report, InstallError> {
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
    report: &mut Report,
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

fn undo_all(manifest: &mut Manifest, hooks_dir: &Path) -> Result<Report, InstallError> {
    let mut report = Report::default();
    for index in (0..manifest.changes().len()).rev() {
        let change = manifest.changes()[index].clone();
        match undo(&change, hooks_dir)? {
            Undo::Done => {
                manifest.remove(index)?;
                report.change(change);
            }
            Undo::Gone => manifest.remove(index)?,
            Undo::Kept(notice) => report.notice(notice),
        }
    }
    Ok(report)
}

enum Undo {
    Done,
    /// There was nothing left to undo.
    Gone,
    Kept(Notice),
}

fn undo(change: &Change, hooks_dir: &Path) -> Result<Undo, InstallError> {
    match change {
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
            Ok(Undo::Done)
        }
        Change::Moved { hook } => {
            let (from, to) = (&hook.path(hooks_dir), &hook.chained_path(hooks_dir));
            if metadata_if_exists(to)?.is_none() {
                return Ok(Undo::Gone);
            }
            match hook::move_without_replacing(to, from) {
                Ok(()) => Ok(Undo::Done),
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

    use super::{Change, Hook, InstallError, Notice, Report, init, uninstall};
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
            fs::create_dir(fixture.root().join("repo")).unwrap();
            fs::create_dir(fixture.root().join("home")).unwrap();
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
            self.root().join("fake-archer")
        }

        fn archer_log(&self) -> String {
            fs::read_to_string(self.root().join("archer.log")).unwrap_or_default()
        }

        fn manifest(&self) -> Option<String> {
            fs::read_to_string(paths::install_manifest(&self.worktree().join(".git"))).ok()
        }

        fn init(&self) -> Report {
            init(&self.repo(), &self.archer()).unwrap()
        }

        fn uninstall(&self) -> Report {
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

    fn wrote(hook: Hook) -> impl Fn(&Change) -> bool {
        move |change| matches!(change, Change::Wrote { hook: wrote, .. } if *wrote == hook)
    }

    #[test]
    fn a_fresh_repository_gets_both_hooks_executable_and_recorded() {
        let fixture = Fixture::new();

        let report = fixture.init();

        let hooks = fixture.hooks();
        assert_eq!(report.changes().len(), 2, "{report:?}");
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

        let report = fixture.init();

        assert_eq!(report.changes(), []);
        assert_eq!(
            report.notices(),
            [
                Notice::AlreadyInstalled { path: fixture.hooks().join("post-commit") },
                Notice::AlreadyInstalled { path: fixture.hooks().join("post-rewrite") },
            ]
        );
        assert_eq!(fixture.manifest(), manifest);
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

        assert_eq!(report.changes().len(), 3, "{report:?}");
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

        assert_eq!(report.changes(), []);
        let Notice::HooksDirTracked { path, line } = &report.notices()[0] else {
            panic!("{report:?}");
        };
        assert_eq!(*path, husky.join("post-commit"));
        assert_eq!(line, "if command -v archer >/dev/null 2>&1; then archer notify commit; fi");
        assert_eq!(report.notices().len(), 2);
        let names: Vec<_> =
            fs::read_dir(&husky).unwrap().map(|entry| entry.unwrap().file_name()).collect();
        assert_eq!(names, ["pre-commit"]);
        assert_eq!(fixture.manifest(), None);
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

        assert!(
            matches!(report.changes().as_slice(), [change] if wrote(Hook::PostRewrite)(change))
        );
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

        assert_eq!(report.changes(), []);
        assert_eq!(fs::read_to_string(underscore.join("post-commit")).unwrap(), stub);
        assert!(!underscore.join("post-rewrite").exists());
        assert!(!underscore.join("post-commit.archer-chained").exists());
        assert_eq!(fixture.manifest(), None);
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
}
