//! The Claude Code hooks `archer init` adds to a worktree's personal settings file, and the
//! lines in `info/exclude` that keep the files Archer creates for Claude Code out of git.
//!
//! The settings file is the user's. Archer changes it only through a new file renamed over
//! it, and only if it still holds what Archer read, so that a write by Claude Code at the
//! same moment is not lost: Archer reads it again and starts over.

pub(super) mod instructions;
pub(super) mod mcp;
mod settings;

use std::fs::{self, File, OpenOptions, Permissions};
use std::io::{self, Read, Write};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};

use serde::{Serialize, Serializer};
use serde_json::{Value, json};

use super::manifest::{Manifest, STAGED_PREFIX};
use super::{
    Change, Created, Deleted, ExcludeLine, InstallError, Notice, PerWorktree, Report, SettingsKey,
    Undo, WorktreeId, hook, metadata_if_exists, recorded,
};
use crate::git::{GitError, Repo};
use crate::paths;
use settings::{MAX_BYTES, SettingsError};

const SETTINGS_DIR: &str = ".claude";

const SETTINGS_FILE: &str = "settings.local.json";

/// How long Claude Code lets the commit hooks wait for a review. `delivery.wait_secs` is
/// capped below it, so the wait always ends first.
const COMMIT_HOOK_TIMEOUT_SECS: u64 = 600;

/// How long Claude Code lets the other hooks run. They never wait for anything.
const HOOK_TIMEOUT_SECS: u64 = 10;

/// Far longer than the path a worktree's `gitdir` file holds.
const MAX_GITDIR_BYTES: u64 = 64 * 1024;

/// The owner's write bit of a file's mode.
const OWNER_WRITE: u32 = 0o200;

/// The permission bits of a file's mode, without its type.
const MODE_BITS: u32 = 0o7777;

/// How often a file may change under Archer while it changes it before Archer gives up.
/// Each time means another program wrote it meanwhile, so this is never reached in practice.
const ATTEMPTS: usize = 10;

/// A Claude Code hook event Archer installs a hook for, and `archer hook claude` handles.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClaudeEvent {
    /// A tool call finished.
    PostToolUse,
    /// A tool call failed.
    PostToolUseFailure,
    /// Claude finished its turn.
    Stop,
    /// You sent a prompt.
    UserPromptSubmit,
    /// A session started or resumed.
    SessionStart,
}

impl ClaudeEvent {
    /// Every event, in the order Archer installs them.
    pub const ALL: [Self; 5] = [
        Self::PostToolUse,
        Self::PostToolUseFailure,
        Self::Stop,
        Self::UserPromptSubmit,
        Self::SessionStart,
    ];

    /// The event's name on Archer's command line, such as `post-tool-use`.
    #[must_use]
    pub fn argument(self) -> &'static str {
        match self {
            Self::PostToolUse => "post-tool-use",
            Self::PostToolUseFailure => "post-tool-use-failure",
            Self::Stop => "stop",
            Self::UserPromptSubmit => "user-prompt-submit",
            Self::SessionStart => "session-start",
        }
    }

    /// The event's name in Claude Code's settings and hook output, such as `PostToolUse`.
    #[must_use]
    pub fn hook_event_name(self) -> &'static str {
        match self {
            Self::PostToolUse => "PostToolUse",
            Self::PostToolUseFailure => "PostToolUseFailure",
            Self::Stop => "Stop",
            Self::UserPromptSubmit => "UserPromptSubmit",
            Self::SessionStart => "SessionStart",
        }
    }

    /// The command Archer installs for this event. It finds `archer` on `PATH`, so the
    /// settings stay readable and survive `archer` moving.
    fn command(self) -> String {
        format!("archer hook claude {}", self.argument())
    }

    /// Archer's matcher group for this event in Claude Code's settings.
    pub(super) fn group(self) -> Value {
        let command = self.command();
        match self {
            Self::PostToolUse | Self::PostToolUseFailure => json!({
                "matcher": "Bash",
                "hooks": [{
                    "type": "command",
                    "command": command,
                    "async": true,
                    "asyncRewake": true,
                    "timeout": COMMIT_HOOK_TIMEOUT_SECS,
                }],
            }),
            Self::Stop | Self::UserPromptSubmit | Self::SessionStart => json!({
                "hooks": [{ "type": "command", "command": command, "timeout": HOOK_TIMEOUT_SECS }],
            }),
        }
    }
}

impl Serialize for ClaudeEvent {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(self.hook_event_name())
    }
}

/// The personal settings file of `worktree`, which Claude Code reads and git does not
/// share.
pub(super) fn settings_path(worktree: &Path) -> PathBuf {
    worktree.join(SETTINGS_DIR).join(SETTINGS_FILE)
}

/// The repository's `info/exclude`, shared by all of its worktrees.
pub(super) fn exclude_path(repo: &Repo) -> PathBuf {
    repo.common_dir().join("info").join("exclude")
}

/// Checks, changing nothing, that Archer can add its hooks to the settings of `repo`'s
/// worktree, or will leave them alone and say why.
///
/// # Errors
///
/// [`InstallError::BadSettings`] when it cannot, and [`InstallError::Io`] or
/// [`InstallError::Git`] when the file cannot be read or git cannot say what it tracks.
pub(super) fn check(repo: &Repo) -> Result<(), InstallError> {
    let path = settings_path(repo.worktree());
    if repo.tracks(&path)? {
        return Ok(());
    }
    if let Found::File(settings) = read(repo.worktree())?
        && settings.replaceable().is_ok()
    {
        settings::add(&settings.text).map_err(|problem| bad_settings(&path, &problem))?;
    }
    Ok(())
}

/// Adds Archer's hooks to the settings of `repo`'s worktree, creating the file, and
/// excluding it from git, when there is none. Each change is recorded before it is made.
/// A file git tracks, or one a replacement would not be faithful to, is left alone.
///
/// # Errors
///
/// [`InstallError::BadSettings`] when the settings cannot be changed safely, and
/// [`InstallError::Io`] or [`InstallError::Git`] when a file cannot be changed or git
/// cannot say what it tracks or ignores.
pub(super) fn install(
    manifest: &mut Manifest,
    repo: &Repo,
    report: &mut Report<Change>,
) -> Result<(), InstallError> {
    let worktree = repo.worktree();
    let path = settings_path(worktree);
    if repo.tracks(&path)? {
        let hooks = settings::new_document().map_err(|problem| bad_settings(&path, &problem))?;
        report.notice(Notice::SettingsTracked { path, hooks });
        return Ok(());
    }
    let id = WorktreeId::of(repo)?;
    for _ in 0..ATTEMPTS {
        let written = match read(worktree)? {
            Found::File(settings) => {
                if let Err(problem) = settings.replaceable() {
                    let detail = problem.to_string();
                    report.notice(Notice::SettingsNotReplaceable { path, detail });
                    return Ok(());
                }
                let addition = settings::add(&settings.text)
                    .map_err(|problem| bad_settings(&path, &problem))?;
                for (event, command) in &addition.lookalikes {
                    let (event, command) = (*event, command.clone());
                    report.notice(Notice::SimilarClaudeHook { path: path.clone(), event, command });
                }
                let previous = recorded(manifest.changes(), PerWorktree::ClaudeHooks, &id);
                let Some(edited) = addition.text else {
                    // Recorded even when someone else added them, so that the hooks act here.
                    if previous.is_none() {
                        let change = Change::ClaudeHooks {
                            worktree: id,
                            created: Created::Nothing,
                            added_keys: Vec::new(),
                        };
                        manifest.record(change)?;
                    }
                    report.notice(Notice::ClaudeHooksInstalled { path });
                    return Ok(());
                };
                // A key Archer added before is still its own while it holds Archer's hooks;
                // otherwise the file may be one the user made since.
                let mut added_keys = addition.added_keys;
                if let Some((_, Change::ClaudeHooks { added_keys: before, .. })) = &previous {
                    added_keys
                        .extend(before.iter().filter(|key| addition.holding_archers.contains(key)));
                }
                let change = Change::ClaudeHooks {
                    worktree: id.clone(),
                    created: Created::Nothing,
                    added_keys,
                };
                record(manifest, previous, change, || {
                    let (old, new) = (settings.text.as_bytes(), edited.as_bytes());
                    replace(&staging(repo), &path, old, new, settings.mode)
                })?
            }
            Found::Missing { has_dir } => {
                exclude(manifest, repo, ExcludeLine::ClaudeSettings, &path, report)?;
                let document =
                    settings::new_document().map_err(|problem| bad_settings(&path, &problem))?;
                let created = if has_dir { Created::File } else { Created::FileAndDirectory };
                let mut added_keys = vec![SettingsKey::Hooks];
                added_keys.extend(ClaudeEvent::ALL.map(SettingsKey::Event));
                let change = Change::ClaudeHooks { worktree: id.clone(), created, added_keys };
                let previous = recorded(manifest.changes(), PerWorktree::ClaudeHooks, &id);
                record(manifest, previous, change, || {
                    create_settings(&staging(repo), worktree, has_dir, document.as_bytes())
                })?
            }
        };
        // Without a change, another program wrote the file meanwhile, and the next round
        // reads what it wrote.
        if let Some(change) = written {
            report.change(change);
            return Ok(());
        }
    }
    Err(kept_changing(&path))
}

/// Where a worktree Archer recorded is now.
pub(super) enum Located {
    At(PathBuf),
    /// Git no longer lists it.
    Gone,
    /// Git lists it, but it is not where git says, or git cannot say where it is.
    Unreachable,
}

/// Where the worktree `id` of `repo` is now. `current` is the worktree `repo` is.
///
/// # Errors
///
/// [`InstallError::Io`] or [`InstallError::Git`] when where it is cannot be read or git
/// cannot say what is there.
pub(super) fn locate(
    repo: &Repo,
    id: &WorktreeId,
    current: Option<&WorktreeId>,
) -> Result<Located, InstallError> {
    if current == Some(id) {
        return Ok(Located::At(repo.worktree().to_owned()));
    }
    let common = repo.common_dir();
    let path = match id {
        WorktreeId::Main => match common.parent() {
            Some(parent) if common.file_name().is_some_and(|name| name == ".git") => {
                parent.to_owned()
            }
            // Only the main worktree knows where it is when its git directory is elsewhere.
            _ => return Ok(Located::Unreachable),
        },
        WorktreeId::Linked(name) => {
            let admin = common.join("worktrees").join(name);
            if !admin.is_dir() {
                return Ok(Located::Gone);
            }
            let gitdir = admin.join("gitdir");
            let mut content = Vec::new();
            match File::open(&gitdir)
                .and_then(|file| file.take(MAX_GITDIR_BYTES).read_to_end(&mut content))
            {
                Ok(_) => {}
                Err(error) if error.kind() == io::ErrorKind::NotFound => {
                    return Ok(Located::Unreachable);
                }
                Err(source) => {
                    return Err(InstallError::Io { action: "read", path: gitdir, source });
                }
            }
            let Ok(text) = String::from_utf8(content) else {
                return Ok(Located::Unreachable);
            };
            let dot_git = admin.join(text.trim_end_matches(['\n', '\r']));
            let Some(worktree) = dot_git.parent() else {
                return Ok(Located::Unreachable);
            };
            worktree.to_owned()
        }
    };
    let Ok(path) = fs::canonicalize(&path) else {
        return Ok(Located::Unreachable);
    };
    Ok(if is_worktree_of(repo, &path)? { Located::At(path) } else { Located::Unreachable })
}

/// Every worktree git lists for `repo`, and where each is now: the main worktree unless the
/// repository is bare, and each folder of `<git common dir>/worktrees`.
///
/// # Errors
///
/// [`InstallError::Io`] when the list of linked worktrees cannot be read, and
/// [`InstallError::Git`] when git cannot say whether the repository is bare.
pub(super) fn listed_worktrees(
    repo: &Repo,
    current: Option<&WorktreeId>,
) -> Result<Vec<(WorktreeId, Located)>, InstallError> {
    let admin = repo.common_dir().join("worktrees");
    let mut ids = Vec::new();
    if repo.has_main_worktree()? {
        ids.push(WorktreeId::Main);
    }
    match fs::read_dir(&admin) {
        Ok(entries) => {
            for entry in entries {
                let entry = entry.map_err(|source| InstallError::Io {
                    action: "read",
                    path: admin.clone(),
                    source,
                })?;
                if !entry.path().is_dir() {
                    continue;
                }
                let name = entry.file_name().to_string_lossy().into_owned();
                ids.extend(WorktreeId::try_from(format!("{}{name}", super::LINKED_PREFIX)).ok());
            }
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(source) => return Err(InstallError::Io { action: "read", path: admin, source }),
    }
    let mut listed = Vec::new();
    for id in ids {
        let located = locate(repo, &id, current)?;
        listed.push((id, located));
    }
    Ok(listed)
}

/// Removes Archer's hooks from the settings of `worktree`, and says what went with them.
/// With `record`, what `init` created there and the keys it added: those keys go too once
/// nothing is left in them, the file once nothing else is left in it if Archer created it,
/// and `.claude` if Archer created that and it is empty. Without `record`, as for a
/// worktree `init` did not record, no key goes, and a file Archer cannot use is passed over
/// without a word.
///
/// # Errors
///
/// [`InstallError::Io`] when a file cannot be read, for a recorded worktree, or changed.
pub(super) fn uninstall(
    staging: &Path,
    worktree: &Path,
    record: Option<(Created, &[SettingsKey])>,
) -> Result<Undo<Deleted>, InstallError> {
    let path = settings_path(worktree);
    let dir = worktree.join(SETTINGS_DIR);
    let (created, droppable) = record.unwrap_or((Created::Nothing, &[]));
    let kept = |path: PathBuf, detail: String| {
        Ok(if record.is_some() {
            Undo::Kept(Notice::ClaudeHooksKept { path, detail })
        } else {
            Undo::Gone
        })
    };
    for _ in 0..ATTEMPTS {
        let found = match read(worktree) {
            Ok(found) => found,
            Err(InstallError::BadSettings { path, detail }) => return kept(path, detail),
            Err(_) if record.is_none() => return Ok(Undo::Gone),
            Err(error) => return Err(error),
        };
        let settings = match found {
            Found::Missing { has_dir } => {
                if has_dir && created == Created::FileAndDirectory {
                    remove_empty_dir(&dir)?;
                }
                return Ok(Undo::Gone);
            }
            Found::File(settings) => settings,
        };
        if let Err(problem) = settings.replaceable() {
            return kept(path, problem.to_string());
        }
        let removed = match settings::remove(&settings.text, droppable) {
            Ok(Some(removed)) => removed,
            Ok(None) => return Ok(Undo::Gone),
            Err(problem) => return kept(path, problem.to_string()),
        };
        let delete = removed.empty && created != Created::Nothing;
        let written = if delete {
            remove_unchanged(&path, settings.text.as_bytes())?
        } else {
            let (old, new) = (settings.text.as_bytes(), removed.text.as_bytes());
            replace(staging, &path, old, new, settings.mode)?
        };
        if written == Written::Done {
            let deleted =
                if delete { remove_dir_if_created(created, &dir)? } else { Deleted::Nothing };
            return Ok(Undo::Done(deleted));
        }
    }
    Err(kept_changing(&path))
}

/// Removes the line Archer added to `repo`'s `info/exclude`: the last one that is exactly
/// `line`, so that one the user wrote before it stays, and says what went with it. The file
/// goes too once it is empty if Archer created it, and so does `info` if Archer created
/// that and it is empty.
///
/// # Errors
///
/// [`InstallError::Io`] when the file cannot be read or changed.
pub(super) fn unexclude(
    repo: &Repo,
    line: ExcludeLine,
    created: Created,
) -> Result<Undo<Deleted>, InstallError> {
    let path = exclude_path(repo);
    let info = repo.common_dir().join("info");
    for _ in 0..ATTEMPTS {
        let Some((content, mode)) = read_exclude(&path)? else {
            if created == Created::FileAndDirectory {
                remove_empty_dir(&info)?;
            }
            return Ok(Undo::Gone);
        };
        let Some(without) = without_line(&content, line.as_str().as_bytes()) else {
            return Ok(Undo::Gone);
        };
        let delete = without.is_empty() && created != Created::Nothing;
        let written = if delete {
            remove_unchanged(&path, &content)?
        } else {
            replace(&staging(repo), &path, &content, &without, mode)?
        };
        if written == Written::Done {
            let deleted =
                if delete { remove_dir_if_created(created, &info)? } else { Deleted::Nothing };
            return Ok(Undo::Done(deleted));
        }
    }
    Err(kept_changing(&path))
}

/// Records `change` in place of `previous`, the record of the same kind for the same
/// worktree and its index, if there is one, then makes it with `write`. If `write` does not
/// make the change, the manifest is put back as it was.
fn record(
    manifest: &mut Manifest,
    previous: Option<(usize, Change)>,
    change: Change,
    write: impl FnOnce() -> Result<Written, InstallError>,
) -> Result<Option<Change>, InstallError> {
    manifest.put(previous.as_ref().map(|(index, _)| *index), change.clone())?;
    let written = write();
    if !matches!(written, Ok(Written::Done)) {
        // The error that stopped the change matters more than one putting the record back.
        // A record left behind is of a change never made, which `uninstall` finds nothing of.
        let _ = match previous {
            Some((index, previous)) => manifest.replace(index, previous),
            None => manifest.forget_last(),
        };
    }
    match written? {
        Written::Done => Ok(Some(change)),
        Written::Raced => Ok(None),
    }
}

/// Adds `line`, which keeps the file at `file` out of git, to `info/exclude`, creating the
/// file, and `info`, if they are missing, unless git already ignores it.
fn exclude(
    manifest: &mut Manifest,
    repo: &Repo,
    line: ExcludeLine,
    file: &Path,
    report: &mut Report<Change>,
) -> Result<(), InstallError> {
    if repo.ignores(file)? {
        return Ok(());
    }
    // A second record would make `uninstall` remove a second, identical line: the user's.
    let already = manifest
        .changes()
        .iter()
        .find(
            |change| matches!(change, Change::Excluded { line: excluded, .. } if *excluded == line),
        )
        .cloned();
    let path = exclude_path(repo);
    for _ in 0..ATTEMPTS {
        let found = read_exclude(&path)?;
        let created = match (&found, path.parent().is_some_and(Path::is_dir)) {
            (Some(_), _) => Created::Nothing,
            (None, true) => Created::File,
            (None, false) => Created::FileAndDirectory,
        };
        let change = already.clone().unwrap_or(Change::Excluded { line, created });
        if already.is_none() {
            manifest.record(change.clone())?;
        }
        let written = match found {
            Some((content, mode)) => {
                let with = with_line(&content, line.as_str().as_bytes());
                replace(&staging(repo), &path, &content, &with, mode)
            }
            None => create_exclude(
                &staging(repo),
                &path,
                created,
                &with_line(&[], line.as_str().as_bytes()),
            ),
        };
        if already.is_none() && !matches!(written, Ok(Written::Done)) {
            let _ = manifest.forget_last();
        }
        if written? == Written::Done {
            report.change(change);
            return Ok(());
        }
    }
    Err(kept_changing(&path))
}

/// Creates `info/exclude` at `path` holding `content`, and `info` first if Archer is to
/// create it.
fn create_exclude(
    staging: &Path,
    path: &Path,
    created: Created,
    content: &[u8],
) -> Result<Written, InstallError> {
    let Some(info) = path.parent() else {
        return Ok(Written::Raced);
    };
    if created == Created::FileAndDirectory {
        match fs::create_dir(info) {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
                return Ok(Written::Raced);
            }
            Err(source) => {
                return Err(InstallError::Io {
                    action: "create the directory",
                    path: info.to_owned(),
                    source,
                });
            }
        }
    }
    let written = create(staging, path, content);
    if created == Created::FileAndDirectory && !matches!(written, Ok(Written::Done)) {
        // Archer made the directory a moment ago and nothing of Archer's is in it.
        let _ = fs::remove_dir(info);
    }
    written
}

/// `content` with `line` after its last line. A last line with no newline gets one before
/// `line`, and `line` then gets none, so that [`without_line`] gives `content` back.
fn with_line(content: &[u8], line: &[u8]) -> Vec<u8> {
    let mut with = content.to_vec();
    if content.is_empty() || content.ends_with(b"\n") {
        with.extend_from_slice(line);
        with.push(b'\n');
    } else {
        with.push(b'\n');
        with.extend_from_slice(line);
    }
    with
}

/// `content` without its last line that is exactly `line`, or `None` if it has none. The
/// newline that ends the line goes with it, or, for a last line that has none, the one
/// before it.
fn without_line(content: &[u8], line: &[u8]) -> Option<Vec<u8>> {
    let mut start = content.len();
    loop {
        let before = content.get(..start)?;
        let found = before.windows(line.len()).rposition(|window| window == line)?;
        let end = found + line.len();
        let at_line_start = found == 0 || content.get(found - 1) == Some(&b'\n');
        let at_line_end = end == content.len() || content.get(end) == Some(&b'\n');
        if at_line_start && at_line_end {
            let range = match (content.get(end), found.checked_sub(1)) {
                (Some(_), _) => found..end + 1,
                (None, Some(newline)) => newline..end,
                (None, None) => found..end,
            };
            let mut without = content.to_vec();
            without.drain(range);
            return Some(without);
        }
        if found == 0 {
            return None;
        }
        start = end - 1;
    }
}

/// The settings of a worktree, as found.
enum Found {
    Missing {
        /// Whether `.claude` exists.
        has_dir: bool,
    },
    File(TextFile),
}

/// A file of the user's that Archer edits, as read: the settings, or the instructions.
struct TextFile {
    text: String,
    /// Its permission bits, which a replacement keeps.
    mode: u32,
    hard_links: u64,
}

/// Why a new file renamed over a [`TextFile`] would not be faithful to it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
enum Unfaithful {
    #[error("it is read-only")]
    ReadOnly,
    #[error("it has other hard links, which a replacement would not keep")]
    HardLinked,
}

impl TextFile {
    fn new(text: String, metadata: &fs::Metadata) -> Self {
        Self { text, mode: metadata.permissions().mode() & MODE_BITS, hard_links: metadata.nlink() }
    }

    /// Whether a new file renamed over this one would be faithful to it: one the user may
    /// write, and that no other name shares.
    fn replaceable(&self) -> Result<(), Unfaithful> {
        if self.mode & OWNER_WRITE == 0 {
            Err(Unfaithful::ReadOnly)
        } else if self.hard_links > 1 {
            Err(Unfaithful::HardLinked)
        } else {
            Ok(())
        }
    }
}

/// The settings of `worktree`. Only a real directory and a regular file in the worktree
/// are used, so that a link a repository brings cannot point Archer at a file elsewhere.
fn read(worktree: &Path) -> Result<Found, InstallError> {
    let dir = worktree.join(SETTINGS_DIR);
    match metadata_if_exists(&dir)? {
        None => return Ok(Found::Missing { has_dir: false }),
        Some(metadata) if !metadata.is_dir() => {
            return Err(bad_settings(&dir, &SettingsError::NotADirectory));
        }
        Some(_) => {}
    }
    let path = dir.join(SETTINGS_FILE);
    let Some(metadata) = metadata_if_exists(&path)? else {
        return Ok(Found::Missing { has_dir: true });
    };
    if !metadata.is_file() {
        return Err(bad_settings(&path, &SettingsError::NotAFile));
    }
    let content =
        read_capped(&path)?.ok_or_else(|| bad_settings(&path, &SettingsError::TooLarge))?;
    let text =
        String::from_utf8(content).map_err(|_| bad_settings(&path, &SettingsError::NotUtf8))?;
    Ok(Found::File(TextFile::new(text, &metadata)))
}

/// `info/exclude` and its mode, or `None` when there is none.
fn read_exclude(path: &Path) -> Result<Option<(Vec<u8>, u32)>, InstallError> {
    let not_usable = |detail: &str| InstallError::Io {
        action: "change",
        path: path.to_owned(),
        source: io::Error::other(detail.to_owned()),
    };
    let Some(metadata) = metadata_if_exists(path)? else {
        return Ok(None);
    };
    if !metadata.is_file() {
        return Err(not_usable("it is not a regular file"));
    }
    let content = read_capped(path)?.ok_or_else(|| not_usable("it is too large"))?;
    Ok(Some((content, metadata.permissions().mode() & MODE_BITS)))
}

/// The content of the file at `path`, or `None` when it is over [`MAX_BYTES`].
fn read_capped(path: &Path) -> Result<Option<Vec<u8>>, InstallError> {
    let mut content = Vec::new();
    File::open(path)
        .and_then(|file| file.take(MAX_BYTES as u64 + 1).read_to_end(&mut content))
        .map_err(|source| InstallError::Io { action: "read", path: path.to_owned(), source })?;
    Ok((content.len() <= MAX_BYTES).then_some(content))
}

/// Whether a write happened, or another program changed the file first and nothing was
/// written.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Written {
    Done,
    Raced,
}

/// Replaces the file at `path` with `content`, keeping its permission bits `mode`, through
/// a new file renamed over it, so that a reader sees the old file or the new one. Nothing
/// is written if the file no longer holds `expected`.
fn replace(
    staging: &Path,
    path: &Path,
    expected: &[u8],
    content: &[u8],
    mode: u32,
) -> Result<Written, InstallError> {
    let io_error = |source| InstallError::Io { action: "write", path: path.to_owned(), source };
    let temporary = write_temporary(staging, path, content, Some(mode)).map_err(io_error)?;
    let unchanged = holds(path, expected);
    if !matches!(unchanged, Ok(true)) {
        let _ = fs::remove_file(&temporary);
        return unchanged.map(|_| Written::Raced);
    }
    fs::rename(&temporary, path).map_err(|source| {
        // The new file is Archer's own and useless now; one left behind is inert.
        let _ = fs::remove_file(&temporary);
        io_error(source)
    })?;
    Ok(Written::Done)
}

/// Creates the file at `path` holding `content`, never replacing one that appeared.
fn create(staging: &Path, path: &Path, content: &[u8]) -> Result<Written, InstallError> {
    let io_error = |source| InstallError::Io { action: "create", path: path.to_owned(), source };
    let temporary = write_temporary(staging, path, content, None).map_err(io_error)?;
    let moved = hook::move_without_replacing(&temporary, path);
    if moved.is_err() {
        let _ = fs::remove_file(&temporary);
    }
    match moved {
        Ok(()) => Ok(Written::Done),
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => Ok(Written::Raced),
        Err(source) => Err(io_error(source)),
    }
}

/// Creates the settings file of `worktree`, and its directory unless `has_dir`.
fn create_settings(
    staging: &Path,
    worktree: &Path,
    has_dir: bool,
    content: &[u8],
) -> Result<Written, InstallError> {
    let dir = &worktree.join(SETTINGS_DIR);
    if !has_dir {
        match fs::create_dir(dir) {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
                return Ok(Written::Raced);
            }
            Err(source) => {
                return Err(InstallError::Io {
                    action: "create the directory",
                    path: dir.to_owned(),
                    source,
                });
            }
        }
    }
    let created = create(staging, &settings_path(worktree), content);
    if !has_dir && !matches!(created, Ok(Written::Done)) {
        // Archer made the directory a moment ago and nothing of Archer's is in it.
        let _ = fs::remove_dir(dir);
    }
    created
}

/// Removes the file at `path` if it still holds `expected`.
fn remove_unchanged(path: &Path, expected: &[u8]) -> Result<Written, InstallError> {
    if !holds(path, expected)? {
        return Ok(Written::Raced);
    }
    fs::remove_file(path).map_err(|source| InstallError::Io {
        action: "remove",
        path: path.to_owned(),
        source,
    })?;
    Ok(Written::Done)
}

/// Whether the file at `path` exists and holds exactly `expected`.
fn holds(path: &Path, expected: &[u8]) -> Result<bool, InstallError> {
    let mut current = Vec::new();
    let read = File::open(path)
        .and_then(|file| file.take(expected.len() as u64 + 1).read_to_end(&mut current));
    match read {
        Ok(_) => Ok(current == expected),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(source) => Err(InstallError::Io { action: "read", path: path.to_owned(), source }),
    }
}

/// Once the file Archer created in `dir` is deleted, removes `dir` too if Archer created it
/// and it is empty, and says what was deleted.
fn remove_dir_if_created(created: Created, dir: &Path) -> Result<Deleted, InstallError> {
    if created == Created::FileAndDirectory && remove_empty_dir(dir)? {
        return Ok(Deleted::FileAndDirectory);
    }
    Ok(Deleted::File)
}

/// Removes `dir` if it is empty, and says whether it removed it.
fn remove_empty_dir(dir: &Path) -> Result<bool, InstallError> {
    match fs::remove_dir(dir) {
        Ok(()) => Ok(true),
        Err(error)
            if matches!(
                error.kind(),
                io::ErrorKind::NotFound | io::ErrorKind::DirectoryNotEmpty
            ) =>
        {
            Ok(false)
        }
        Err(source) => {
            Err(InstallError::Io { action: "remove the directory", path: dir.to_owned(), source })
        }
    }
}

/// Archer's folder in the git directory of `repo`, where it writes a new file before moving
/// it into place.
pub(super) fn staging(repo: &Repo) -> PathBuf {
    paths::install_dir(repo.common_dir())
}

/// How many names a new file may try before Archer gives up on finding a free one.
const MAX_NAMES: u32 = 100;

/// Writes `content`, with the permission bits `mode` if given and otherwise those any new
/// file gets, to a new file that Archer then moves to `target`, and gives its path. The file
/// is in `staging`, where git never shows it, unless `staging` is on another file system
/// than `target`, which a move cannot cross: then it is beside `target`, where a run stopped
/// before the move leaves it in sight. Its name is one no file had: a name that is taken is
/// passed over, never reused.
fn write_temporary(
    staging: &Path,
    target: &Path,
    content: &[u8],
    mode: Option<u32>,
) -> io::Result<PathBuf> {
    let beside = target.parent().ok_or_else(|| io::Error::from(io::ErrorKind::InvalidInput))?;
    let same_device = match (fs::metadata(staging), fs::metadata(beside)) {
        (Ok(staging), Ok(beside)) => staging.dev() == beside.dev(),
        _ => false,
    };
    let process = std::process::id();
    for attempt in 0..MAX_NAMES {
        let path = if same_device {
            staging.join(format!("{STAGED_PREFIX}{process}.{attempt}"))
        } else {
            let mut name = target.as_os_str().to_owned();
            name.push(format!(".archer-new.{process}.{attempt}"));
            PathBuf::from(name)
        };
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        if mode.is_some() {
            options.mode(0o600);
        }
        let mut file = match options.open(&path) {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(error),
        };
        let written = file
            .write_all(content)
            .and_then(|()| {
                mode.map_or(Ok(()), |mode| file.set_permissions(Permissions::from_mode(mode)))
            })
            .and_then(|()| file.sync_all());
        return match written {
            Ok(()) => Ok(path),
            Err(error) => {
                let _ = fs::remove_file(&path);
                Err(error)
            }
        };
    }
    Err(io::Error::new(io::ErrorKind::AlreadyExists, "every name Archer tried is taken"))
}

/// Whether `worktree` is still a worktree of `repo`: it may have been removed, or replaced
/// by something else.
fn is_worktree_of(repo: &Repo, worktree: &Path) -> Result<bool, InstallError> {
    if !worktree.is_dir() {
        return Ok(false);
    }
    match Repo::discover(worktree) {
        Ok(found) => Ok(found.common_dir() == repo.common_dir() && found.worktree() == worktree),
        Err(GitError::NotARepository { .. }) => Ok(false),
        Err(error) => Err(error.into()),
    }
}

fn bad_settings(path: &Path, problem: &SettingsError) -> InstallError {
    InstallError::BadSettings { path: path.to_owned(), detail: problem.to_string() }
}

fn kept_changing(path: &Path) -> InstallError {
    InstallError::Io {
        action: "change",
        path: path.to_owned(),
        source: io::Error::other("it kept changing while Archer changed it; try again"),
    }
}

#[cfg(test)]
mod tests {
    use std::fs;

    use tempfile::TempDir;

    use super::{STAGED_PREFIX, Written, replace, with_line, without_line};

    const LINE: &[u8] = b"/.claude/settings.local.json";

    #[test]
    fn an_exclude_line_comes_out_exactly_as_it_went_in() {
        for original in [&b""[..], b"\n", b"# git ls-files\n*.o\n", b"*.o", b"*.o\r\n"] {
            let with = with_line(original, LINE);

            assert_eq!(without_line(&with, LINE).as_deref(), Some(original), "{original:?}");
        }
        assert_eq!(with_line(b"*.o", LINE), b"*.o\n/.claude/settings.local.json");
    }

    #[test]
    fn only_the_last_exact_line_is_removed() {
        let content = b"/.claude/settings.local.json\nx/.claude/settings.local.json\n\
                        /.claude/settings.local.json.bak\n/.claude/settings.local.json\n*.o\n";

        let without = without_line(content, LINE).unwrap();

        assert_eq!(
            without,
            b"/.claude/settings.local.json\nx/.claude/settings.local.json\n\
              /.claude/settings.local.json.bak\n*.o\n"
        );
        assert_eq!(without_line(b"x/.claude/settings.local.json\n", LINE), None);
        assert_eq!(without_line(b"", LINE), None);
    }

    #[test]
    fn a_file_another_program_changed_meanwhile_is_not_replaced() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("settings.local.json");
        fs::write(&path, "{\"theirs\": 1}").unwrap();

        let written = replace(dir.path(), &path, b"{}", b"{\"hooks\": {}}", 0o644).unwrap();

        assert_eq!(written, Written::Raced);
        assert_eq!(fs::read_to_string(&path).unwrap(), "{\"theirs\": 1}");
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1, "a temporary file was left");
    }

    #[test]
    fn a_new_file_is_written_in_the_staging_folder_under_a_name_no_file_has() {
        let dir = TempDir::new().unwrap();
        let staging = dir.path().join("staging");
        fs::create_dir(&staging).unwrap();
        let taken = staging.join(format!("{STAGED_PREFIX}{}.0", std::process::id()));
        fs::write(&taken, "someone's").unwrap();
        let path = dir.path().join("settings.local.json");
        fs::write(&path, "{}").unwrap();

        assert_eq!(replace(&staging, &path, b"{}", b"{\"a\": 1}", 0o644).unwrap(), Written::Done);

        assert_eq!(fs::read_to_string(&path).unwrap(), "{\"a\": 1}");
        assert_eq!(fs::read_to_string(&taken).unwrap(), "someone's");
        assert_eq!(fs::read_dir(&staging).unwrap().count(), 1);
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 2);
    }
}
