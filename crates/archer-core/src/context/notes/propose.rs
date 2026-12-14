//! Proposing a note: a file in exactly the format [`super::load`] reads, written to
//! [`PROPOSALS_DIR`], which reviews never read. It becomes a note only when the user moves it
//! into the notes folder, so an agent cannot steer the review of its own changes.

use std::collections::HashSet;
use std::fs::File;
use std::io::{self, Write};
use std::os::fd::OwnedFd;
use std::path::Path;

use rustix::fs::{AtFlags, Dir, FileType, Mode, OFlags};
use rustix::io::Errno;

use super::{FENCE, NOTE_EXTENSION, NoteKind, list};
use crate::escape;
use crate::glob::Glob;

/// Where proposed notes are written, relative to the worktree's root. The notes loader
/// never reads it, whatever `notes.dir` says.
pub const PROPOSALS_DIR: &str = ".archer/proposed-notes";

/// The most text a proposed note may hold, in bytes of UTF-8.
pub const MAX_TEXT_BYTES: usize = 8 * 1024;

/// The most patterns its scope may hold.
pub const MAX_SCOPE_PATTERNS: usize = 32;

/// The longest scope pattern, in bytes, so that the largest note stays well within the
/// 16 KiB a note may be.
const MAX_PATTERN_BYTES: usize = 256;

/// A file name is made of at most this many bytes of the text's first words.
const MAX_NAME_BYTES: usize = 48;

/// The most numbered names tried, `name-2` to `name-999`, before giving up.
const MAX_NAME_NUMBER: usize = 999;

/// `0o755`, spelled with flags because the type of a mode differs between systems.
const FOLDER_MODE: Mode =
    Mode::RWXU.union(Mode::RGRP).union(Mode::XGRP).union(Mode::ROTH).union(Mode::XOTH);
/// `0o644`.
const FILE_MODE: Mode = Mode::RUSR.union(Mode::WUSR).union(Mode::RGRP).union(Mode::ROTH);

/// A note to propose.
#[derive(Debug, Clone, Copy)]
pub struct NewNote<'a> {
    /// The paths or globs it applies to, relative to the repository's root. Empty when it is
    /// found only by links and search.
    pub scope: &'a [String],
    /// What kind of knowledge it holds.
    pub kind: NoteKind,
    /// Its text, which becomes the note's body.
    pub text: &'a str,
}

/// Why a note could not be proposed.
#[derive(Debug, thiserror::Error)]
pub enum ProposeError {
    /// A scope pattern cannot be written so that it reads back as given.
    #[error("the scope \"{}\" {reason}", escape::for_display(pattern))]
    Scope {
        /// The pattern, as given.
        pattern: String,
        /// What is wrong with it.
        reason: String,
    },
    /// The scope has more patterns than [`MAX_SCOPE_PATTERNS`].
    #[error("the scope has {count} patterns; give at most {MAX_SCOPE_PATTERNS}")]
    ScopeTooLong {
        /// How many it has.
        count: usize,
    },
    /// The text is empty, too long or holds control characters.
    #[error("the note's text {0}")]
    Text(&'static str),
    /// A folder on the way to the proposals cannot be used.
    #[error("{} {reason}", escape::for_display(path))]
    Folder {
        /// The repository-relative path of the folder.
        path: String,
        /// What is wrong with it.
        reason: &'static str,
    },
    /// Every name the note could have is taken.
    #[error(
        "{} and every numbered name up to {MAX_NAME_NUMBER} are taken; start the text \
         with other words",
        escape::for_display(path)
    )]
    NoFreeName {
        /// The repository-relative path of the first name tried.
        path: String,
    },
    /// A folder or the file could not be opened, created or written.
    #[error("could not write {}: {source}", escape::for_display(path))]
    Io {
        /// The repository-relative path.
        path: String,
        /// The underlying error.
        #[source]
        source: io::Error,
    },
}

/// Writes `note` as a new file in [`PROPOSALS_DIR`] of `worktree`, and returns its
/// repository-relative path. `notes_dir` is the vault, `notes.dir`, whose note names it
/// avoids.
///
/// It never replaces a file and never follows a link: the folders are walked by descriptor,
/// so a folder swapped for a link meanwhile cannot redirect the write. The name comes from
/// the first words of the text, numbered if a note or a proposal has it already, so that a
/// proposal moved into the vault changes no `[[name]]` link.
///
/// # Errors
///
/// [`ProposeError`] says what was refused or failed. On failure, nothing it created is left:
/// neither the file nor the folders.
pub fn propose(
    worktree: &Path,
    notes_dir: &str,
    note: &NewNote<'_>,
) -> Result<String, ProposeError> {
    check_scope(note.scope)?;
    let text = checked_text(note.text)?;
    let content = content(note.scope, note.kind, text);
    let mut taken: HashSet<String> = list(worktree, notes_dir, &mut Vec::new())
        .1
        .into_iter()
        .map(|file| file.name.to_lowercase())
        .collect();
    let folders = Folders::open(worktree, PROPOSALS_DIR)?;
    let created = proposal_names(folders.innermost(), &mut taken)
        .and_then(|()| create_in(folders.innermost(), PROPOSALS_DIR, &taken, text, &content));
    match created {
        Ok(path) => Ok(path),
        Err(error) => {
            folders.remove_created();
            Err(error)
        }
    }
}

/// Adds the lower-case names of the proposals in `folder` to `taken`.
fn proposal_names(folder: &OwnedFd, taken: &mut HashSet<String>) -> Result<(), ProposeError> {
    let unreadable = |errno: Errno| ProposeError::Io {
        path: PROPOSALS_DIR.to_owned(),
        source: io::Error::from(errno),
    };
    for entry in Dir::read_from(folder).map_err(unreadable)? {
        let entry = entry.map_err(unreadable)?;
        if let Some(name) =
            entry.file_name().to_str().ok().and_then(|n| n.strip_suffix(NOTE_EXTENSION))
        {
            taken.insert(name.to_lowercase());
        }
    }
    Ok(())
}

/// Creates the file for `text` in the open `folder`, whose repository-relative path is
/// `folder_path`, under the first name not `taken`, and returns its repository-relative
/// path. A file or link already at a name is never opened, so the next name is tried.
fn create_in(
    folder: &OwnedFd,
    folder_path: &str,
    taken: &HashSet<String>,
    text: &str,
    content: &str,
) -> Result<String, ProposeError> {
    let stem = name_of(text);
    let flags = OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    for number in 1..=MAX_NAME_NUMBER {
        let name = if number == 1 { stem.clone() } else { format!("{stem}-{number}") };
        if taken.contains(&name) {
            continue;
        }
        let file_name = format!("{name}{NOTE_EXTENSION}");
        let path = format!("{folder_path}/{file_name}");
        match rustix::fs::openat(folder, file_name.as_str(), flags, FILE_MODE) {
            Ok(fd) => {
                return match File::from(fd).write_all(content.as_bytes()) {
                    Ok(()) => Ok(path),
                    Err(source) => {
                        let _ = rustix::fs::unlinkat(folder, file_name.as_str(), AtFlags::empty());
                        Err(ProposeError::Io { path, source })
                    }
                };
            }
            Err(Errno::EXIST) => {}
            Err(errno) => return Err(ProposeError::Io { path, source: io::Error::from(errno) }),
        }
    }
    Err(ProposeError::NoFreeName { path: format!("{folder_path}/{stem}{NOTE_EXTENSION}") })
}

/// The folders from the worktree down to a folder inside it, each opened by descriptor
/// from the one before.
struct Folders {
    root: OwnedFd,
    /// Each folder on the path, in order.
    opened: Vec<Opened>,
}

struct Opened {
    name: String,
    handle: OwnedFd,
    /// Whether this walk created it.
    created: bool,
}

impl Folders {
    /// Opens `relative`, a `/`-separated path inside `worktree`, creating what is missing.
    /// No component may be a link, `..` or git's own folder.
    fn open(worktree: &Path, relative: &str) -> Result<Folders, ProposeError> {
        let root = rustix::fs::open(
            worktree,
            OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC,
            Mode::empty(),
        )
        .map_err(|errno| ProposeError::Io {
            path: ".".to_owned(),
            source: io::Error::from(errno),
        })?;
        let mut folders = Folders { root, opened: Vec::new() };
        let mut path = String::new();
        for name in relative.split('/').filter(|name| !name.is_empty() && *name != ".") {
            if !path.is_empty() {
                path.push('/');
            }
            path.push_str(name);
            let refused = |reason| ProposeError::Folder { path: path.clone(), reason };
            let step = if name == ".." {
                Err(refused("leaves the repository"))
            } else if name.eq_ignore_ascii_case(".git") {
                Err(refused("is git's own folder, where Archer never writes"))
            } else {
                folders.step(name, &path)
            };
            if let Err(error) = step {
                folders.remove_created();
                return Err(error);
            }
        }
        Ok(folders)
    }

    /// Opens `name` in the innermost folder, creating it if missing.
    fn step(&mut self, name: &str, path: &str) -> Result<(), ProposeError> {
        let directory = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
        let parent = self.innermost();
        let mut created = false;
        let opened = match rustix::fs::openat(parent, name, directory, Mode::empty()) {
            Err(Errno::NOENT) => {
                match rustix::fs::mkdirat(parent, name, FOLDER_MODE) {
                    Ok(()) => created = true,
                    Err(Errno::EXIST) => {}
                    Err(errno) => {
                        return Err(ProposeError::Io {
                            path: path.to_owned(),
                            source: io::Error::from(errno),
                        });
                    }
                }
                rustix::fs::openat(parent, name, directory, Mode::empty())
            }
            other => other,
        };
        match opened {
            Ok(handle) => {
                self.opened.push(Opened { name: name.to_owned(), handle, created });
                Ok(())
            }
            Err(errno) => {
                if created {
                    let _ = rustix::fs::unlinkat(parent, name, AtFlags::REMOVEDIR);
                }
                Err(unusable(parent, name, path, errno))
            }
        }
    }

    fn innermost(&self) -> &OwnedFd {
        self.opened.last().map_or(&self.root, |opened| &opened.handle)
    }

    /// Removes the folders this walk created, deepest first, each through its parent's
    /// handle. A folder no longer empty stays.
    fn remove_created(&self) {
        let parents = std::iter::once(&self.root).chain(self.opened.iter().map(|o| &o.handle));
        let pairs: Vec<(&OwnedFd, &Opened)> = parents.zip(&self.opened).collect();
        for (parent, opened) in pairs.into_iter().rev() {
            if opened.created {
                let _ = rustix::fs::unlinkat(parent, opened.name.as_str(), AtFlags::REMOVEDIR);
            }
        }
    }
}

/// Why `name` in `parent` could not be opened as a folder. Looking again only chooses the
/// words: the open itself never followed a link.
fn unusable(parent: &OwnedFd, name: &str, path: &str, errno: Errno) -> ProposeError {
    let folder = |reason| ProposeError::Folder { path: path.to_owned(), reason };
    match rustix::fs::statat(parent, name, AtFlags::SYMLINK_NOFOLLOW) {
        Ok(stat) if FileType::from_raw_mode(stat.st_mode) == FileType::Symlink => {
            folder("is a symbolic link, which Archer does not follow; make it a real folder")
        }
        Ok(stat) if FileType::from_raw_mode(stat.st_mode) != FileType::Directory => {
            folder("is not a folder")
        }
        _ => ProposeError::Io { path: path.to_owned(), source: io::Error::from(errno) },
    }
}

fn check_scope(scope: &[String]) -> Result<(), ProposeError> {
    if scope.len() > MAX_SCOPE_PATTERNS {
        return Err(ProposeError::ScopeTooLong { count: scope.len() });
    }
    for pattern in scope {
        let refuse = |reason: &str| ProposeError::Scope {
            pattern: pattern.clone(),
            reason: reason.to_owned(),
        };
        if pattern.is_empty() {
            return Err(refuse("is empty"));
        }
        if pattern.len() > MAX_PATTERN_BYTES {
            return Err(refuse(&format!("is longer than {MAX_PATTERN_BYTES} bytes")));
        }
        if pattern.trim() != pattern {
            return Err(refuse("starts or ends with a space"));
        }
        if pattern.contains('"') {
            return Err(refuse("holds a double quote"));
        }
        if pattern.chars().any(char::is_control) {
            return Err(refuse("holds a control character"));
        }
        Glob::new(pattern).map_err(|error| refuse(&format!("is not a valid glob: {error}")))?;
    }
    Ok(())
}

/// `text` trimmed, as the loader reads a body, once it is known to be a note's text.
fn checked_text(text: &str) -> Result<&str, ProposeError> {
    if text.len() > MAX_TEXT_BYTES {
        return Err(ProposeError::Text("is longer than 8 KiB"));
    }
    if text.chars().any(|c| c.is_control() && c != '\n' && c != '\t') {
        return Err(ProposeError::Text(
            "holds a control character other than newline and tab; write plain text",
        ));
    }
    let text = text.trim();
    if text.is_empty() {
        return Err(ProposeError::Text("is empty"));
    }
    Ok(text)
}

/// The file: frontmatter with the scope, as one quoted list, and the type, then the text.
fn content(scope: &[String], kind: NoteKind, text: &str) -> String {
    let scope = if scope.is_empty() {
        String::new()
    } else {
        let quoted: Vec<String> = scope.iter().map(|pattern| format!("\"{pattern}\"")).collect();
        format!("scope: [{}]\n", quoted.join(", "))
    };
    format!("{FENCE}\n{scope}type: {}\n{FENCE}\n{text}\n", kind.as_str())
}

/// A file name from the first words of the first line of `text`, in lower-case ASCII
/// joined by `-`, or `note` when it has none.
fn name_of(text: &str) -> String {
    let first_line = text.lines().next().unwrap_or_default();
    let mut name = String::new();
    for word in first_line.split(|c: char| !c.is_ascii_alphanumeric()).filter(|w| !w.is_empty()) {
        let separator = usize::from(!name.is_empty());
        if name.len() + separator + word.len() > MAX_NAME_BYTES {
            if name.is_empty() {
                name.push_str(&word[..MAX_NAME_BYTES].to_ascii_lowercase());
            }
            break;
        }
        if separator == 1 {
            name.push('-');
        }
        name.push_str(&word.to_ascii_lowercase());
    }
    if name.is_empty() { "note".to_owned() } else { name }
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;
    use std::fs;
    use std::os::unix::fs::symlink;

    use tempfile::TempDir;

    use super::{Folders, NewNote, PROPOSALS_DIR, ProposeError, create_in, propose};
    use crate::context::notes::{NoteKind, load};
    use crate::glob::Glob;

    const NOTES_DIR: &str = ".archer/notes";

    fn note<'a>(scope: &'a [String], kind: NoteKind, text: &'a str) -> NewNote<'a> {
        NewNote { scope, kind, text }
    }

    fn scope(patterns: &[&str]) -> Vec<String> {
        patterns.iter().map(|pattern| (*pattern).to_owned()).collect()
    }

    #[test]
    fn a_proposal_is_never_read_as_a_note_and_reads_back_once_moved_into_the_vault() {
        let worktree = TempDir::new().unwrap();
        let patterns = scope(&["payments/**", "api/refund.py"]);

        let path = propose(
            worktree.path(),
            NOTES_DIR,
            &note(
                &patterns,
                NoteKind::Invariant,
                "\nA refund never exceeds the captured amount.\nSee [[captures]].\n\n",
            ),
        )
        .unwrap();

        assert_eq!(path, ".archer/proposed-notes/a-refund-never-exceeds-the-captured-amount.md");
        assert_eq!(load(worktree.path(), NOTES_DIR).notes, []);
        assert_eq!(load(worktree.path(), ".archer").notes, []);
        assert_eq!(
            fs::read_to_string(worktree.path().join(&path)).unwrap(),
            "---\n\
             scope: [\"payments/**\", \"api/refund.py\"]\n\
             type: invariant\n\
             ---\n\
             A refund never exceeds the captured amount.\nSee [[captures]].\n"
        );
        fs::create_dir_all(worktree.path().join(NOTES_DIR)).unwrap();
        fs::rename(worktree.path().join(&path), worktree.path().join(NOTES_DIR).join("refunds.md"))
            .unwrap();
        let loaded = load(worktree.path(), NOTES_DIR);
        assert_eq!(loaded.problems, []);
        let [read] = loaded.notes.as_slice() else { panic!("one note: {loaded:?}") };
        assert_eq!(
            read.scope,
            [Glob::new("payments/**").unwrap(), Glob::new("api/refund.py").unwrap()]
        );
        assert_eq!(read.kind, NoteKind::Invariant);
        assert_eq!(read.body, "A refund never exceeds the captured amount.\nSee [[captures]].");
        assert_eq!(read.links, ["captures"]);
    }

    #[test]
    fn a_proposal_without_scope_has_only_its_type() {
        let worktree = TempDir::new().unwrap();

        let path = propose(
            worktree.path(),
            NOTES_DIR,
            &note(&[], NoteKind::Gotcha, "# Retries\nThey double."),
        )
        .unwrap();

        assert_eq!(path, ".archer/proposed-notes/retries.md");
        assert_eq!(
            fs::read_to_string(worktree.path().join(&path)).unwrap(),
            "---\ntype: gotcha\n---\n# Retries\nThey double.\n"
        );
    }

    #[test]
    fn a_proposal_never_overwrites_and_takes_a_name_no_note_or_proposal_has() {
        let worktree = TempDir::new().unwrap();
        let notes = worktree.path().join(NOTES_DIR);
        let proposals = worktree.path().join(PROPOSALS_DIR);
        fs::create_dir_all(notes.join("payments")).unwrap();
        fs::create_dir_all(&proposals).unwrap();
        fs::write(notes.join("payments/retries.md"), "---\ntype: gotcha\n---\nx\n").unwrap();
        fs::write(proposals.join("retries-2.md"), "mine").unwrap();

        let first =
            propose(worktree.path(), NOTES_DIR, &note(&[], NoteKind::Gotcha, "Retries")).unwrap();
        let second =
            propose(worktree.path(), NOTES_DIR, &note(&[], NoteKind::Gotcha, "Retries")).unwrap();

        assert_eq!(first, ".archer/proposed-notes/retries-3.md");
        assert_eq!(second, ".archer/proposed-notes/retries-4.md");
        assert_eq!(fs::read_to_string(proposals.join("retries-2.md")).unwrap(), "mine");
    }

    #[test]
    fn names_past_the_vaults_first_2000_notes_are_taken_too() {
        let worktree = TempDir::new().unwrap();
        let notes = worktree.path().join(NOTES_DIR);
        fs::create_dir_all(&notes).unwrap();
        for index in 0..2000 {
            fs::write(notes.join(format!("a{index:04}.md")), "").unwrap();
        }
        fs::write(notes.join("zebra.md"), "---\ntype: gotcha\n---\nx\n").unwrap();

        let path =
            propose(worktree.path(), NOTES_DIR, &note(&[], NoteKind::Gotcha, "Zebra")).unwrap();

        assert_eq!(path, ".archer/proposed-notes/zebra-2.md");
    }

    #[test]
    fn a_link_in_the_proposals_place_is_not_followed_or_replaced() {
        let worktree = TempDir::new().unwrap();
        let proposals = worktree.path().join(PROPOSALS_DIR);
        fs::create_dir_all(&proposals).unwrap();
        let target = worktree.path().join("target.txt");
        symlink(&target, proposals.join("retries.md")).unwrap();

        let path =
            propose(worktree.path(), NOTES_DIR, &note(&[], NoteKind::Gotcha, "Retries")).unwrap();

        assert_eq!(path, ".archer/proposed-notes/retries-2.md");
        assert!(!target.exists());
    }

    #[test]
    fn a_folder_swapped_for_a_link_after_it_is_opened_still_gets_the_file() {
        let worktree = TempDir::new().unwrap();
        let outside = TempDir::new().unwrap();
        let folders = Folders::open(worktree.path(), PROPOSALS_DIR).unwrap();
        let proposals = worktree.path().join(PROPOSALS_DIR);
        let moved = worktree.path().join("moved");
        fs::rename(&proposals, &moved).unwrap();
        symlink(outside.path(), &proposals).unwrap();

        let path = create_in(folders.innermost(), PROPOSALS_DIR, &HashSet::new(), "Retries", "x\n")
            .unwrap();

        assert_eq!(path, ".archer/proposed-notes/retries.md");
        assert_eq!(fs::read_to_string(moved.join("retries.md")).unwrap(), "x\n");
        assert_eq!(fs::read_dir(outside.path()).unwrap().count(), 0);
    }

    #[test]
    fn a_proposals_folder_that_is_a_link_is_refused_and_nothing_is_left() {
        let worktree = TempDir::new().unwrap();
        let elsewhere = TempDir::new().unwrap();
        fs::create_dir(worktree.path().join(".archer")).unwrap();
        symlink(elsewhere.path(), worktree.path().join(PROPOSALS_DIR)).unwrap();

        let error =
            propose(worktree.path(), NOTES_DIR, &note(&[], NoteKind::Gotcha, "Text")).unwrap_err();

        assert_eq!(
            error.to_string(),
            ".archer/proposed-notes is a symbolic link, which Archer does not follow; make it a \
             real folder"
        );
        assert_eq!(fs::read_dir(elsewhere.path()).unwrap().count(), 0);
    }

    #[test]
    fn an_archer_folder_that_is_a_link_out_of_the_worktree_is_refused() {
        let outside = TempDir::new().unwrap();
        let worktree = TempDir::new().unwrap();
        symlink(outside.path(), worktree.path().join(".archer")).unwrap();

        let error =
            propose(worktree.path(), NOTES_DIR, &note(&[], NoteKind::Gotcha, "Text")).unwrap_err();

        assert!(
            matches!(&error, ProposeError::Folder { path, .. } if path == ".archer"),
            "{error}"
        );
        assert_eq!(fs::read_dir(outside.path()).unwrap().count(), 0);
    }

    #[test]
    fn git_folders_and_parent_folders_are_never_walked_and_what_was_created_is_removed() {
        let worktree = TempDir::new().unwrap();

        for (relative, expected) in [
            ("a/.git/b", "a/.git is git's own folder, where Archer never writes"),
            ("a/.GiT", "a/.GiT is git's own folder, where Archer never writes"),
            ("a/../b", "a/.. leaves the repository"),
        ] {
            let Err(error) = Folders::open(worktree.path(), relative) else {
                panic!("{relative} was opened");
            };

            assert_eq!(error.to_string(), expected);
        }
        assert_eq!(fs::read_dir(worktree.path()).unwrap().count(), 0);
    }

    #[test]
    fn a_file_where_a_folder_must_be_is_refused() {
        let worktree = TempDir::new().unwrap();
        fs::write(worktree.path().join(".archer"), "").unwrap();

        let error =
            propose(worktree.path(), NOTES_DIR, &note(&[], NoteKind::Gotcha, "Text")).unwrap_err();

        assert_eq!(error.to_string(), ".archer is not a folder");
    }

    #[test]
    fn when_no_name_is_free_the_folders_it_created_are_removed() {
        let worktree = TempDir::new().unwrap();
        let notes = worktree.path().join(NOTES_DIR);
        fs::create_dir_all(&notes).unwrap();
        fs::write(notes.join("note.md"), "").unwrap();
        for number in 2..=999 {
            fs::write(notes.join(format!("note-{number}.md")), "").unwrap();
        }

        let error =
            propose(worktree.path(), NOTES_DIR, &note(&[], NoteKind::Gotcha, "✓")).unwrap_err();

        assert!(matches!(error, ProposeError::NoFreeName { .. }), "{error}");
        assert!(!worktree.path().join(PROPOSALS_DIR).exists());
        assert!(notes.is_dir());
    }

    #[test]
    fn text_that_is_empty_too_long_or_holds_control_characters_is_refused() {
        let worktree = TempDir::new().unwrap();
        let long = "a".repeat(8 * 1024 + 1);

        for (text, expected) in [
            (" \n\t", "the note's text is empty"),
            (long.as_str(), "the note's text is longer than 8 KiB"),
            (
                "Fine\u{1b}[2J",
                "the note's text holds a control character other than newline and tab; write \
                 plain text",
            ),
        ] {
            let error = propose(worktree.path(), NOTES_DIR, &note(&[], NoteKind::Gotcha, text))
                .unwrap_err();

            assert_eq!(error.to_string(), expected);
        }
        assert!(!worktree.path().join(".archer").exists());
    }

    #[test]
    fn text_of_exactly_8_kib_is_taken() {
        let worktree = TempDir::new().unwrap();
        let text = "a".repeat(8 * 1024);

        let path =
            propose(worktree.path(), NOTES_DIR, &note(&[], NoteKind::Gotcha, &text)).unwrap();

        assert_eq!(path.len(), ".archer/proposed-notes/".len() + 48 + ".md".len());
        assert!(
            fs::read_to_string(worktree.path().join(&path))
                .unwrap()
                .ends_with(&format!("{text}\n"))
        );
    }

    #[test]
    fn a_scope_that_would_not_read_back_as_given_is_refused() {
        let worktree = TempDir::new().unwrap();

        for (pattern, expected) in [
            ("", "the scope \"\" is empty"),
            (" a.py", "the scope \" a.py\" starts or ends with a space"),
            ("a\".py", "the scope \"a\".py\" holds a double quote"),
            ("a\n.py", "the scope \"a\\n.py\" holds a control character"),
        ] {
            let patterns = scope(&[pattern]);
            let error =
                propose(worktree.path(), NOTES_DIR, &note(&patterns, NoteKind::Gotcha, "Text"))
                    .unwrap_err();

            assert_eq!(error.to_string(), expected);
        }
        let bad_glob = scope(&["src/[a"]);
        let error = propose(worktree.path(), NOTES_DIR, &note(&bad_glob, NoteKind::Gotcha, "Text"))
            .unwrap_err();
        assert!(
            error.to_string().starts_with("the scope \"src/[a\" is not a valid glob"),
            "{error}"
        );
        assert!(!worktree.path().join(".archer").exists());
    }

    #[test]
    fn the_name_comes_from_the_first_words_or_is_note() {
        let worktree = TempDir::new().unwrap();
        let propose_text = |text: &str| {
            propose(worktree.path(), NOTES_DIR, &note(&[], NoteKind::Convention, text)).unwrap()
        };

        assert_eq!(
            propose_text("## Use `thiserror`, never anyhow!"),
            ".archer/proposed-notes/use-thiserror-never-anyhow.md"
        );
        assert_eq!(propose_text("Ünïcödé — ✓"), ".archer/proposed-notes/n-c-d.md");
        assert_eq!(propose_text("— ✓"), ".archer/proposed-notes/note.md");
    }
}
