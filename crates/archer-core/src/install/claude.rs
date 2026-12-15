//! The Claude Code hooks `archer init` adds to a worktree's personal settings file, and the
//! lines in `info/exclude` that keep the files Archer creates for Claude Code out of git.
//!
//! The settings file is the user's. Archer changes it only through a new file renamed over
//! it, and only if it still holds what Archer read, so that a write by Claude Code at the
//! same moment is not lost: Archer reads it again and starts over.

pub(super) mod instructions;
pub(super) mod mcp;

use std::fs::{self, File};
use std::io::{self, Read};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use serde_json::{Value, json};

use super::file::{
    ATTEMPTS, MODE_BITS, TextFile, Written, create, kept_changing, read_capped,
    remove_dir_if_created, remove_empty_dir, remove_unchanged, replace,
};
use super::hook_settings::{self, HookEvent, Schema, SettingsError};
use super::manifest::Manifest;
use super::{
    Change, Created, Deleted, ExcludeLine, InstallError, Notice, PerWorktree, Report, SettingsKey,
    Undo, WorktreeId, metadata_if_exists, recorded,
};
use crate::agent::Agent;
use crate::git::{GitError, Repo};
use crate::paths;

const SETTINGS_DIR: &str = ".claude";

const SETTINGS_FILE: &str = "settings.local.json";

/// How long Claude Code lets the commit hooks wait for a review. `delivery.wait_secs` is
/// capped below it, so the wait always ends first.
const COMMIT_HOOK_TIMEOUT_SECS: u64 = 600;

/// How long Claude Code lets the other hooks run. They never wait for anything.
const HOOK_TIMEOUT_SECS: u64 = 10;

/// Far longer than the path a worktree's `gitdir` file holds.
const MAX_GITDIR_BYTES: u64 = 64 * 1024;

/// How Claude Code's settings hold Archer's hooks: one for each event Archer handles.
pub(super) const SCHEMA: Schema = Schema { agent: Agent::Claude, events: &EVENTS, group };

/// The events Archer hooks in Claude Code.
const EVENTS: [HookEvent; 5] = [
    HookEvent::PostToolUse,
    HookEvent::PostToolUseFailure,
    HookEvent::Stop,
    HookEvent::UserPromptSubmit,
    HookEvent::SessionStart,
];

/// Archer's matcher group for `event` in Claude Code's settings, running `command`.
fn group(event: HookEvent, command: &str) -> Value {
    match event {
        HookEvent::PostToolUse | HookEvent::PostToolUseFailure => json!({
            "matcher": "Bash",
            "hooks": [{
                "type": "command",
                "command": command,
                "async": true,
                "asyncRewake": true,
                "timeout": COMMIT_HOOK_TIMEOUT_SECS,
            }],
        }),
        HookEvent::Stop | HookEvent::UserPromptSubmit | HookEvent::SessionStart => json!({
            "hooks": [{ "type": "command", "command": command, "timeout": HOOK_TIMEOUT_SECS }],
        }),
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
        hook_settings::add(&SCHEMA, &settings.text)
            .map_err(|problem| bad_settings(&path, &problem))?;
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
    manifest: &mut Manifest<Change>,
    repo: &Repo,
    report: &mut Report<Change>,
) -> Result<(), InstallError> {
    let worktree = repo.worktree();
    let path = settings_path(worktree);
    if repo.tracks(&path)? {
        let hooks = hook_settings::new_document(&SCHEMA)
            .map_err(|problem| bad_settings(&path, &problem))?;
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
                let addition = hook_settings::add(&SCHEMA, &settings.text)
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
                // A key Archer added before, and the file it created, are still its own while
                // they hold Archer's hooks; otherwise the file may be one the user made since.
                let mut added_keys = addition.added_keys;
                let mut created = Created::Nothing;
                if let Some((_, Change::ClaudeHooks { added_keys: before, created: made, .. })) =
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
                let change = Change::ClaudeHooks { worktree: id.clone(), created, added_keys };
                manifest.record_while(previous, change, || {
                    let (old, new) = (settings.text.as_bytes(), edited.as_bytes());
                    replace(&staging(repo), &path, old, new, settings.mode)
                })?
            }
            Found::Missing { has_dir } => {
                exclude(manifest, repo, ExcludeLine::ClaudeSettings, &path, report)?;
                let document = hook_settings::new_document(&SCHEMA)
                    .map_err(|problem| bad_settings(&path, &problem))?;
                let created = if has_dir { Created::File } else { Created::FileAndDirectory };
                let added_keys = SCHEMA.all_keys();
                let change = Change::ClaudeHooks { worktree: id.clone(), created, added_keys };
                let previous = recorded(manifest.changes(), PerWorktree::ClaudeHooks, &id);
                manifest.record_while(previous, change, || {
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
        let removed = match hook_settings::remove(&SCHEMA, &settings.text, droppable) {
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

/// Adds `line`, which keeps the file at `file` out of git, to `info/exclude`, creating the
/// file, and `info`, if they are missing, unless git already ignores it.
fn exclude(
    manifest: &mut Manifest<Change>,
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

/// Archer's folder in the git directory of `repo`, where it writes a new file before moving
/// it into place.
pub(super) fn staging(repo: &Repo) -> PathBuf {
    paths::install_dir(repo.common_dir())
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

#[cfg(test)]
mod tests {
    use super::{with_line, without_line};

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
}
