//! The notes vault: short markdown files that tell the reviewer what the code cannot.
//!
//! The format is in `docs/data-model.md`, under "Notes". Reading never fails as a whole: a
//! note that cannot be used is left out, and the reason is kept.

use std::collections::HashSet;
use std::collections::hash_map::{Entry, HashMap};
use std::fmt;
use std::fs::{self, File};
use std::io::{self, Read};
use std::path::{Component, Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::escape;
use crate::git::{Blob, Repo, TreeFile};
use crate::paths::PROPOSALS_DIR;

mod propose;
mod search;
mod words;

pub use propose::{MAX_SCOPE_PATTERNS, NewNote, ProposeError, propose};
pub(crate) use search::SEARCH_LIMIT;
pub use search::{NoteEmbedder, Search, SearchError, search};
pub use words::search_by_words;

pub use crate::glob::Glob;

const MAX_NOTE_BYTES: u64 = 16 * 1024;
const MAX_NOTES: usize = 2000;
const NOTE_EXTENSION: &str = ".md";
const FENCE: &str = "---";

/// The notes read from a vault, and what kept the others out.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Notes {
    /// The notes, sorted by path.
    pub notes: Vec<Note>,
    /// Why each file or folder that was left out could not be used.
    pub(crate) problems: Vec<NoteProblem>,
}

/// One note.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Note {
    /// The file name without `.md`, which `[[name]]` links use.
    pub name: String,
    /// The repository-relative path of the file.
    pub path: String,
    /// The files the note is about. Empty when it is found only by links and search.
    pub scope: Vec<Glob>,
    /// What kind of knowledge it holds.
    pub kind: NoteKind,
    /// Its tags, as written.
    pub tags: Vec<String>,
    /// The text after the frontmatter, trimmed.
    pub body: String,
    /// The names it links to with `[[name]]`, in order of first appearance.
    pub links: Vec<String>,
}

/// What kind of knowledge a note holds: its `type`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NoteKind {
    /// Something that must always hold.
    Invariant,
    /// A choice that was made, and why.
    Decision,
    /// How things are done in this repository.
    Convention,
    /// A known trap.
    Gotcha,
}

impl NoteKind {
    /// Every kind, in the order the format lists them.
    pub const ALL: [NoteKind; 4] =
        [NoteKind::Invariant, NoteKind::Decision, NoteKind::Convention, NoteKind::Gotcha];

    /// Its name, as a note's `type` spells it.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            NoteKind::Invariant => "invariant",
            NoteKind::Decision => "decision",
            NoteKind::Convention => "convention",
            NoteKind::Gotcha => "gotcha",
        }
    }

    fn parse(text: &str) -> Option<NoteKind> {
        NoteKind::ALL.into_iter().find(|kind| kind.as_str() == text)
    }

    fn choices() -> String {
        let names = NoteKind::ALL.map(NoteKind::as_str);
        match names.split_last() {
            Some((last, rest)) => format!("{} or {last}", rest.join(", ")),
            None => String::new(),
        }
    }
}

/// Why a file or folder in the vault was left out.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct NoteProblem {
    /// The repository-relative path, as found: not escaped.
    path: String,
    /// The line of the file the problem is on, from 1, when it is on one.
    line: Option<usize>,
    /// What is wrong and what to do, with any text from the file escaped.
    message: String,
}

impl fmt::Display for NoteProblem {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let path = escape::for_display(&self.path);
        match self.line {
            Some(line) => write!(f, "{path}:{line}: {}", self.message),
            None => write!(f, "{path}: {}", self.message),
        }
    }
}

/// Reads every note under `dir`, a repository-relative folder of `worktree`.
///
/// Symbolic links are refused, the folder's own and any inside it, and so is anything that
/// is not a regular file. Names starting with `.` are skipped, as Obsidian does, so its
/// `.obsidian` settings and `.trash` are never read. A missing folder holds no notes.
#[must_use]
pub fn load(worktree: &Path, dir: &str) -> Notes {
    let mut problems = Vec::new();
    let files = find(worktree, dir, &mut problems);
    let notes = files
        .iter()
        .filter_map(|file| read(file).map_err(|problem| problems.push(problem)).ok())
        .collect();
    Notes { notes, problems }
}

/// Reads every note under `dir`, a repository-relative folder, as it is in `tree`, a commit
/// or tree id, so that only what was committed before a change can steer its review.
///
/// Symbolic links and submodules are not notes. Names starting with `.` are skipped, as
/// [`load`] skips them, and so is the folder of proposed notes. A tree without the folder
/// holds no notes.
#[must_use]
pub(crate) fn load_at(repo: &Repo, tree: &str, dir: &str) -> Notes {
    let mut problems = Vec::new();
    let Some(root_path) = folder_path(dir, &mut problems) else {
        return Notes { notes: Vec::new(), problems };
    };
    let listing = match repo.files_in(tree, &root_path) {
        Ok(listing) => listing,
        Err(error) => {
            problems.push(problem(&root_path, None, format!("could not be listed: {error}")));
            return Notes { notes: Vec::new(), problems };
        }
    };
    let prefix = format!("{root_path}/");
    let mut files: Vec<(&str, &TreeFile)> = listing
        .files
        .iter()
        .filter_map(|file| {
            let inside = file.path.strip_prefix(&prefix)?;
            let (folder, name) = file.path.rsplit_once('/')?;
            let hidden = inside.split('/').any(|segment| segment.starts_with('.'));
            let stem = name.strip_suffix(NOTE_EXTENSION)?;
            (!hidden && !is_proposals(folder)).then_some((stem, file))
        })
        .collect();
    files.sort_by(|(_, a), (_, b)| a.path.cmp(&b.path));
    let files = first_notes(&root_path, files, &mut problems);
    if files.is_empty() {
        return Notes { notes: Vec::new(), problems };
    }
    let mut blobs = match repo.blobs() {
        Ok(blobs) => blobs,
        Err(error) => {
            problems.push(problem(&root_path, None, format!("could not be read: {error}")));
            return Notes { notes: Vec::new(), problems };
        }
    };
    let mut notes = Vec::new();
    for (name, file) in files {
        let text = match blobs.read(&file.oid, MAX_NOTE_BYTES) {
            Ok(Blob::Content(bytes)) => String::from_utf8(bytes).map_err(|_| NOT_UTF8.to_owned()),
            Ok(Blob::TooLarge { .. }) => Err(too_large()),
            Err(error) => Err(format!("could not be read: {error}")),
        };
        let note = text
            .map_err(|message| problem(&file.path, None, message))
            .and_then(|text| parse(name, &file.path, &text));
        match note {
            Ok(note) => notes.push(note),
            Err(found) => problems.push(found),
        }
    }
    Notes { notes, problems }
}

/// The notes whose scope matches any of the `changed` paths, in path order.
#[must_use]
pub(crate) fn scoped<'a>(notes: &'a [Note], changed: &[&str]) -> Vec<&'a Note> {
    let mut found: Vec<&Note> = notes
        .iter()
        .filter(|note| note.scope.iter().any(|glob| changed.iter().any(|path| glob.matches(path))))
        .collect();
    found.sort_by(|a, b| a.path.cmp(&b.path));
    found
}

/// A note that notes in `from` link to, and those that link to it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Linked<'a> {
    /// The note linked to.
    pub(crate) note: &'a Note,
    /// The notes in `from` that link to it, in their order.
    pub(crate) from: Vec<&'a Note>,
}

/// The notes that notes link to, as far as their links were followed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Links<'a> {
    /// Each note linked to once, in the order the links are met.
    pub(crate) linked: Vec<Linked<'a>>,
    /// The links past the limit, which were not followed.
    pub(crate) not_followed: usize,
}

/// The notes that the notes in `from` link to, leaving out those already in `from`, each
/// once, in the order the links are met. At most `limit` links are followed; a link to a
/// note in `from`, or to no note, is not counted.
///
/// When several notes share a name, a link goes to the one with the shortest path, and among
/// those to the first by path.
#[must_use]
pub(crate) fn linked<'a>(notes: &'a [Note], from: &[&'a Note], limit: usize) -> Links<'a> {
    let by_name = by_name(notes);
    let starting: HashSet<&str> = from.iter().map(|note| note.path.as_str()).collect();
    let mut links = Links { linked: Vec::new(), not_followed: 0 };
    let mut found_at: HashMap<&str, usize> = HashMap::new();
    let mut followed = 0;
    for &source in from {
        for name in &source.links {
            let Some(&target) = by_name.get(name.as_str()) else { continue };
            if starting.contains(target.path.as_str()) {
                continue;
            }
            if followed == limit {
                links.not_followed += 1;
                continue;
            }
            followed += 1;
            match found_at.entry(target.path.as_str()) {
                Entry::Occupied(found) => links.linked[*found.get()].from.push(source),
                Entry::Vacant(slot) => {
                    slot.insert(links.linked.len());
                    links.linked.push(Linked { note: target, from: vec![source] });
                }
            }
        }
    }
    links
}

/// The note each name links to: of the notes with that name, the one with the shortest
/// path, then the first by path.
fn by_name(notes: &[Note]) -> HashMap<&str, &Note> {
    let mut named: HashMap<&str, &Note> = HashMap::new();
    for note in notes {
        named
            .entry(note.name.as_str())
            .and_modify(|kept| {
                if (note.path.len(), &note.path) < (kept.path.len(), &kept.path) {
                    *kept = note;
                }
            })
            .or_insert(note);
    }
    named
}

struct NoteFile {
    name: String,
    path: String,
    absolute: PathBuf,
}

fn problem(path: &str, line: Option<usize>, message: impl Into<String>) -> NoteProblem {
    NoteProblem { path: path.to_owned(), line, message: message.into() }
}

/// The note files under `dir`, sorted by path and capped at [`MAX_NOTES`].
fn find(worktree: &Path, dir: &str, problems: &mut Vec<NoteProblem>) -> Vec<NoteFile> {
    let (root_path, files) = list(worktree, dir, problems);
    first_notes(&root_path, files, problems)
}

/// The first [`MAX_NOTES`] of `files`, the note files of the folder at `root_path` sorted by
/// path, saying so when there are more.
fn first_notes<T>(root_path: &str, mut files: Vec<T>, problems: &mut Vec<NoteProblem>) -> Vec<T> {
    if files.len() > MAX_NOTES {
        problems.push(problem(
            root_path,
            None,
            format!("holds {} notes; only the first {MAX_NOTES} by path are read", files.len()),
        ));
        files.truncate(MAX_NOTES);
    }
    files
}

/// The repository-relative path of the notes folder, and every note file under it, sorted
/// by path. The folder of proposed notes is never one of them.
fn list(worktree: &Path, dir: &str, problems: &mut Vec<NoteProblem>) -> (String, Vec<NoteFile>) {
    let Some((root, root_path)) = notes_folder(worktree, dir, problems) else {
        return (String::new(), Vec::new());
    };
    let mut files = Vec::new();
    let mut folders = vec![(root, root_path.clone())];
    while let Some((folder, folder_path)) = folders.pop() {
        let entries = match fs::read_dir(&folder) {
            Ok(entries) => entries,
            Err(error) => {
                problems.push(problem(&folder_path, None, format!("could not be read: {error}")));
                continue;
            }
        };
        for entry in entries {
            let entry = match entry {
                Ok(entry) => entry,
                Err(error) => {
                    problems.push(problem(
                        &folder_path,
                        None,
                        format!("could not be listed in full: {error}"),
                    ));
                    break;
                }
            };
            let file_name = entry.file_name();
            let Some(name) = file_name.to_str() else {
                let path = format!("{folder_path}/{}", file_name.to_string_lossy());
                problems.push(problem(&path, None, "has a name that is not UTF-8; rename it"));
                continue;
            };
            if name.starts_with('.') {
                continue;
            }
            let path = format!("{folder_path}/{name}");
            let file_type = match entry.file_type() {
                Ok(file_type) => file_type,
                Err(error) => {
                    problems.push(problem(&path, None, format!("could not be read: {error}")));
                    continue;
                }
            };
            if file_type.is_symlink() {
                problems.push(problem(
                    &path,
                    None,
                    "is a symbolic link, which Archer does not follow; put the note itself here",
                ));
            } else if file_type.is_dir() {
                if !is_proposals(&path) {
                    folders.push((entry.path(), path));
                }
            } else if let Some(stem) = name.strip_suffix(NOTE_EXTENSION) {
                if file_type.is_file() {
                    files.push(NoteFile { name: stem.to_owned(), path, absolute: entry.path() });
                } else {
                    problems.push(problem(&path, None, "is not a regular file"));
                }
            }
        }
    }
    files.sort_by(|a, b| a.path.cmp(&b.path));
    (root_path, files)
}

/// Whether the repository-relative folder `path` is that of proposed notes, or inside it,
/// as a case-insensitive file system would find it.
fn is_proposals(path: &str) -> bool {
    let length = PROPOSALS_DIR.len();
    match (path.get(..length), path.get(length..)) {
        (Some(start), Some(rest)) => {
            start.eq_ignore_ascii_case(PROPOSALS_DIR) && (rest.is_empty() || rest.starts_with('/'))
        }
        _ => false,
    }
}

/// The notes folder and its repository-relative path, or `None` when there are no notes to
/// read. Every folder on the way is checked, so that a link cannot lead out of the
/// repository.
fn notes_folder(
    worktree: &Path,
    dir: &str,
    problems: &mut Vec<NoteProblem>,
) -> Option<(PathBuf, String)> {
    let path = folder_path(dir, problems)?;
    let mut folder = worktree.to_path_buf();
    let mut walked = String::new();
    for name in path.split('/') {
        folder.push(name);
        if !walked.is_empty() {
            walked.push('/');
        }
        walked.push_str(name);
        match fs::symlink_metadata(&folder) {
            Ok(metadata) if metadata.file_type().is_symlink() => {
                problems.push(problem(
                    &walked,
                    None,
                    "is a symbolic link, which Archer does not follow; make it a real folder",
                ));
                return None;
            }
            Ok(metadata) if !metadata.is_dir() => {
                problems.push(problem(&walked, None, "is not a folder"));
                return None;
            }
            Ok(_) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => return None,
            Err(error) => {
                problems.push(problem(&walked, None, format!("could not be read: {error}")));
                return None;
            }
        }
    }
    Some((folder, path))
}

/// The repository-relative path of the notes folder `dir`, with `/` between its names, or
/// `None` when it can hold no notes: when it is outside the repository, git's own folder or
/// that of proposed notes.
fn folder_path(dir: &str, problems: &mut Vec<NoteProblem>) -> Option<String> {
    let outside = || {
        problem(
            dir,
            None,
            "is not a folder inside the repository; give a relative path such as .archer/notes",
        )
    };
    let mut names: Vec<&str> = Vec::new();
    for component in Path::new(dir).components() {
        let name = match component {
            Component::Normal(name) => name,
            Component::CurDir => continue,
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                problems.push(outside());
                return None;
            }
        };
        names.push(name.to_str().unwrap_or_default());
        if name.eq_ignore_ascii_case(".git") {
            problems.push(problem(
                &names.join("/"),
                None,
                "is git's own folder; keep notes elsewhere",
            ));
            return None;
        }
    }
    if names.is_empty() {
        problems.push(outside());
        return None;
    }
    let path = names.join("/");
    if is_proposals(&path) {
        problems.push(problem(
            &path,
            None,
            "holds proposed notes, which reviews never read; set notes.dir to another folder",
        ));
        return None;
    }
    Some(path)
}

fn read(file: &NoteFile) -> Result<Note, NoteProblem> {
    let text = read_text(&file.absolute).map_err(|message| problem(&file.path, None, message))?;
    parse(&file.name, &file.path, &text)
}

const NOT_UTF8: &str = "is not UTF-8 text; save it as UTF-8";

fn too_large() -> String {
    format!(
        "is larger than {} KiB, the most a note may be; split it into smaller notes",
        MAX_NOTE_BYTES / 1024
    )
}

fn read_text(path: &Path) -> Result<String, String> {
    let unreadable = |error: io::Error| format!("could not be read: {error}");
    let opened = File::open(path).map_err(unreadable)?;
    // It may have been replaced since the folder was listed.
    if !opened.metadata().map_err(unreadable)?.is_file() {
        return Err("is not a regular file".to_owned());
    }
    let mut bytes = Vec::new();
    opened.take(MAX_NOTE_BYTES + 1).read_to_end(&mut bytes).map_err(unreadable)?;
    if bytes.len() as u64 > MAX_NOTE_BYTES {
        return Err(too_large());
    }
    String::from_utf8(bytes).map_err(|_| NOT_UTF8.to_owned())
}

/// The note named `name`, without `.md`, at the repository-relative `path`, whose content is
/// `text`.
fn parse(name: &str, path: &str, text: &str) -> Result<Note, NoteProblem> {
    let at = |line: Option<usize>, message: String| problem(path, line, message);
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let (lines, body) = split_frontmatter(text).map_err(|message| at(Some(1), message))?;
    let frontmatter =
        parse_frontmatter(&lines).map_err(|error| at(Some(error.line), error.message))?;
    let kind = frontmatter.kind.ok_or_else(|| {
        at(None, format!("has no type; add a line such as type: {}", NoteKind::choices()))
    })?;
    let body = body.trim();
    Ok(Note {
        name: name.to_owned(),
        path: path.to_owned(),
        scope: frontmatter.scope,
        kind,
        tags: frontmatter.tags,
        links: links(body),
        body: body.to_owned(),
    })
}

/// A line of a note and its number, from 1.
type NumberedLine<'a> = (usize, &'a str);

/// The frontmatter lines, and the text after the closing fence.
fn split_frontmatter(text: &str) -> Result<(Vec<NumberedLine<'_>>, &str), String> {
    let mut lines = text.split_inclusive('\n');
    let is_fence = |line: &str| line.trim_end() == FENCE;
    let first = lines.next().unwrap_or_default();
    if !is_fence(first) {
        return Err(format!(
            "has no frontmatter; start the file with a line of {FENCE}, then a line such as \
             type: invariant, then {FENCE}"
        ));
    }
    let mut end = first.len();
    let mut frontmatter = Vec::new();
    for (index, line) in lines.enumerate() {
        end += line.len();
        if is_fence(line) {
            return Ok((frontmatter, &text[end..]));
        }
        let line = line.strip_suffix('\n').unwrap_or(line);
        frontmatter.push((index + 2, line.strip_suffix('\r').unwrap_or(line)));
    }
    Err(format!("has frontmatter that is never closed; end it with a line of {FENCE}"))
}

#[derive(Debug, Default)]
struct Frontmatter {
    scope: Vec<Glob>,
    kind: Option<NoteKind>,
    tags: Vec<String>,
}

#[derive(Debug)]
struct LineError {
    line: usize,
    message: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Key {
    Scope,
    Type,
    Tags,
}

impl Key {
    const ALL: [Key; 3] = [Key::Scope, Key::Type, Key::Tags];

    const fn as_str(self) -> &'static str {
        match self {
            Key::Scope => "scope",
            Key::Type => "type",
            Key::Tags => "tags",
        }
    }
}

enum Value {
    One(String),
    List(Vec<String>),
    /// A key with nothing after its colon, which the `- item` lines below it fill.
    Block(Vec<String>),
}

impl Value {
    fn into_items(self) -> Vec<String> {
        match self {
            Value::One(item) => vec![item],
            Value::List(items) | Value::Block(items) => items,
        }
    }
}

/// The YAML subset Obsidian writes for these keys: `key: value`, `key: [a, b]`, and `key:`
/// followed by `- item` lines. Values may be quoted; nothing inside quotes is unescaped.
fn parse_frontmatter(lines: &[NumberedLine<'_>]) -> Result<Frontmatter, LineError> {
    let mut entries: Vec<(Key, usize, Value)> = Vec::new();
    for &(line, text) in lines {
        let fail = |message: String| LineError { line, message };
        if text.trim().is_empty() {
            continue;
        }
        if let Some(item) = list_item(text) {
            let Some((_, _, Value::Block(items))) = entries.last_mut() else {
                return Err(fail(
                    "is a list item with no key above it; put the key alone on the line \
                     above, such as tags:"
                        .to_owned(),
                ));
            };
            items.push(unquote(item).map_err(fail)?);
            continue;
        }
        if text.starts_with([' ', '\t']) {
            return Err(fail("is indented but is not a list item".to_owned()));
        }
        let Some((key, value)) = text.split_once(':') else {
            return Err(fail(format!(
                "is not a key and a value, such as type: {}",
                NoteKind::Invariant.as_str()
            )));
        };
        let key = parse_key(key.trim_end()).map_err(fail)?;
        if entries.iter().any(|(seen, _, _)| *seen == key) {
            return Err(fail(format!("repeats the key {}; give it once", key.as_str())));
        }
        let value = value.trim();
        let value = if value.is_empty() {
            Value::Block(Vec::new())
        } else if let Some(list) = value.strip_prefix('[') {
            Value::List(flow_list(list).map_err(fail)?)
        } else {
            Value::One(unquote(value).map_err(fail)?)
        };
        entries.push((key, line, value));
    }

    let mut frontmatter = Frontmatter::default();
    for (key, line, value) in entries {
        let fail = |message: String| LineError { line, message };
        match key {
            Key::Type => {
                let Value::One(text) = value else {
                    return Err(fail(format!(
                        "must give type as one value: {}",
                        NoteKind::choices()
                    )));
                };
                let kind = NoteKind::parse(&text).ok_or_else(|| {
                    fail(format!(
                        "has the type \"{}\"; use {}",
                        escape::for_display(&text),
                        NoteKind::choices()
                    ))
                })?;
                frontmatter.kind = Some(kind);
            }
            Key::Scope => {
                frontmatter.scope = value
                    .into_items()
                    .iter()
                    .map(|pattern| {
                        Glob::new(pattern)
                            .map_err(|error| fail(format!("has a bad scope: {error}")))
                    })
                    .collect::<Result<_, _>>()?;
            }
            Key::Tags => frontmatter.tags = value.into_items(),
        }
    }
    Ok(frontmatter)
}

fn parse_key(key: &str) -> Result<Key, String> {
    Key::ALL.into_iter().find(|known| known.as_str() == key).ok_or_else(|| {
        format!(
            "has the unknown key \"{}\"; the keys are {}",
            escape::for_display(key),
            Key::ALL.map(Key::as_str).join(", ")
        )
    })
}

/// The item of a `- item` line, trimmed.
fn list_item(text: &str) -> Option<&str> {
    let rest = text.trim_start().strip_prefix('-')?;
    (rest.is_empty() || rest.starts_with([' ', '\t'])).then(|| rest.trim())
}

/// The items of `[a, "b", 'c']`, from just after the `[`. Empty items are dropped.
fn flow_list(text: &str) -> Result<Vec<String>, String> {
    let inner =
        text.strip_suffix(']').ok_or_else(|| "has a list that is not closed with ]".to_owned())?;
    let mut items = Vec::new();
    let mut start = 0;
    let mut quote = None;
    for (index, c) in inner.char_indices() {
        match (quote, c) {
            (None, '"' | '\'') => quote = Some(c),
            (Some(open), c) if c == open => quote = None,
            (None, ',') => {
                items.push(&inner[start..index]);
                start = index + 1;
            }
            _ => {}
        }
    }
    items.push(&inner[start..]);
    items.into_iter().map(str::trim).filter(|item| !item.is_empty()).map(unquote).collect()
}

fn unquote(text: &str) -> Result<String, String> {
    for quote in ['"', '\''] {
        if let Some(rest) = text.strip_prefix(quote) {
            return rest.strip_suffix(quote).map(str::to_owned).ok_or_else(|| {
                format!("has the value {} with no closing {quote}", escape::for_display(text))
            });
        }
    }
    Ok(text.to_owned())
}

/// The targets of `[[name]]`, `[[name|alias]]` and `[[name#heading]]`, each once.
fn links(body: &str) -> Vec<String> {
    let mut links: Vec<String> = Vec::new();
    let mut seen: HashSet<&str> = HashSet::new();
    let mut rest = body;
    while let Some(open) = rest.find("[[") {
        rest = &rest[open + 2..];
        let Some(close) = rest.find("]]") else {
            break;
        };
        let inner = &rest[..close];
        let inner = inner.rfind("[[").map_or(inner, |nested| &inner[nested + 2..]);
        rest = &rest[close + 2..];
        let name = inner.split(['|', '#']).next().unwrap_or_default().trim();
        if !name.is_empty() && !name.contains('\n') && seen.insert(name) {
            links.push(name.to_owned());
        }
    }
    links
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::os::unix::fs::symlink;
    use std::path::Path;
    use std::process::Command;
    use std::time::{Duration, Instant};

    use tempfile::TempDir;

    use super::{Links, Note, NoteKind, Notes, linked, load, load_at, scoped};
    use crate::git::Repo;
    use crate::glob::Glob;

    const NOTES_DIR: &str = ".archer/notes";

    fn worktree() -> TempDir {
        let worktree = TempDir::new().unwrap();
        fs::create_dir_all(worktree.path().join(NOTES_DIR)).unwrap();
        worktree
    }

    fn write(worktree: &Path, path: &str, text: &str) {
        let path = worktree.join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }

    fn load_notes(worktree: &Path) -> Notes {
        load(worktree, NOTES_DIR)
    }

    /// The only problem, as displayed.
    fn only_problem(notes: &Notes) -> String {
        assert!(notes.notes.is_empty(), "expected no notes, got {:?}", notes.notes);
        assert_eq!(notes.problems.len(), 1, "expected one problem, got {:?}", notes.problems);
        notes.problems[0].to_string()
    }

    #[test]
    fn a_notes_folder_inside_git_is_never_read() {
        let worktree = worktree();
        write(worktree.path(), ".git/notes/a.md", "---\ntype: gotcha\n---\nPlanted\n");
        write(worktree.path(), "x/.GIT/b.md", "---\ntype: gotcha\n---\nPlanted\n");

        let in_git = load(worktree.path(), ".git/notes");
        let in_upper_git = load(worktree.path(), "x/.GIT");

        assert_eq!(only_problem(&in_git), ".git: is git's own folder; keep notes elsewhere");
        assert_eq!(
            only_problem(&in_upper_git),
            "x/.GIT: is git's own folder; keep notes elsewhere"
        );
    }

    #[test]
    fn proposed_notes_are_never_read_even_inside_the_notes_folder() {
        let worktree = worktree();
        let note = "---\ntype: gotcha\n---\nText\n";
        write(worktree.path(), ".archer/real.md", note);
        write(worktree.path(), ".archer/proposed-notes/proposal.md", note);
        write(worktree.path(), ".archer/Proposed-Notes/deeper/proposal.md", note);

        let vault = load(worktree.path(), ".archer");
        let proposals = load(worktree.path(), ".archer/proposed-notes/");

        assert_eq!(vault.problems, []);
        let paths: Vec<&str> = vault.notes.iter().map(|note| note.path.as_str()).collect();
        assert_eq!(paths, [".archer/real.md"]);
        assert_eq!(
            only_problem(&proposals),
            ".archer/proposed-notes: holds proposed notes, which reviews never read; set \
             notes.dir to another folder"
        );
    }

    #[test]
    fn a_note_with_inline_lists_is_read_whole() {
        let worktree = worktree();
        write(
            worktree.path(),
            ".archer/notes/refunds.md",
            "---\n\
             scope: [\"payments/**\", api/refund.py]\n\
             type: invariant\n\
             tags: [money, refunds]\n\
             ---\n\
             \n\
             A refund never exceeds the captured amount. See [[captures]].\n\n",
        );

        let notes = load_notes(worktree.path());

        assert_eq!(notes.problems, []);
        let [note] = notes.notes.as_slice() else { panic!("one note: {notes:?}") };
        assert_eq!(note.name, "refunds");
        assert_eq!(note.path, ".archer/notes/refunds.md");
        assert_eq!(
            note.scope,
            [Glob::new("payments/**").unwrap(), Glob::new("api/refund.py").unwrap()]
        );
        assert_eq!(note.kind, NoteKind::Invariant);
        assert_eq!(note.tags, ["money", "refunds"]);
        assert_eq!(note.body, "A refund never exceeds the captured amount. See [[captures]].");
        assert_eq!(note.links, ["captures"]);
    }

    #[test]
    fn a_single_scope_and_tag_are_read_as_one_item_lists() {
        let worktree = worktree();
        write(
            worktree.path(),
            ".archer/notes/a.md",
            "---\nscope: payments/**\ntype: gotcha\ntags: money\n---\nBody\n",
        );

        let notes = load_notes(worktree.path());

        assert_eq!(notes.problems, []);
        assert_eq!(notes.notes[0].scope, [Glob::new("payments/**").unwrap()]);
        assert_eq!(notes.notes[0].kind, NoteKind::Gotcha);
        assert_eq!(notes.notes[0].tags, ["money"]);
    }

    #[test]
    fn block_lists_are_read_with_or_without_indentation() {
        let worktree = worktree();
        write(
            worktree.path(),
            ".archer/notes/a.md",
            "---\nscope:\n  - \"payments/**\"\n  - api/*.py\ntags:\n- money\n- 'refunds'\n\
             type: decision\n---\nBody\n",
        );

        let notes = load_notes(worktree.path());

        assert_eq!(notes.problems, []);
        assert_eq!(
            notes.notes[0].scope,
            [Glob::new("payments/**").unwrap(), Glob::new("api/*.py").unwrap()]
        );
        assert_eq!(notes.notes[0].tags, ["money", "refunds"]);
        assert_eq!(notes.notes[0].kind, NoteKind::Decision);
    }

    #[test]
    fn quoted_values_lose_their_quotes_and_keep_commas() {
        let worktree = worktree();
        write(
            worktree.path(),
            ".archer/notes/a.md",
            "---\ntype: \"convention\"\ntags: ['a, b', \"c\", ]\n---\nBody\n",
        );

        let notes = load_notes(worktree.path());

        assert_eq!(notes.problems, []);
        assert_eq!(notes.notes[0].kind, NoteKind::Convention);
        assert_eq!(notes.notes[0].tags, ["a, b", "c"]);
    }

    #[test]
    fn crlf_line_ends_and_a_byte_order_mark_are_accepted() {
        let worktree = worktree();
        write(
            worktree.path(),
            ".archer/notes/a.md",
            "\u{feff}---\r\nscope: src/**\r\ntype: invariant\r\n---\r\nLine one.\r\nLine two.\r\n",
        );

        let notes = load_notes(worktree.path());

        assert_eq!(notes.problems, []);
        assert_eq!(notes.notes[0].kind, NoteKind::Invariant);
        assert_eq!(notes.notes[0].scope, [Glob::new("src/**").unwrap()]);
        assert_eq!(notes.notes[0].body, "Line one.\r\nLine two.");
    }

    #[test]
    fn notes_in_subfolders_are_read_and_sorted_by_path() {
        let worktree = worktree();
        let note = "---\ntype: gotcha\n---\nBody\n";
        write(worktree.path(), ".archer/notes/z.md", note);
        write(worktree.path(), ".archer/notes/b/deep/y.md", note);
        write(worktree.path(), ".archer/notes/a.md", note);

        let notes = load_notes(worktree.path());

        let paths: Vec<&str> = notes.notes.iter().map(|note| note.path.as_str()).collect();
        assert_eq!(
            paths,
            [".archer/notes/a.md", ".archer/notes/b/deep/y.md", ".archer/notes/z.md"]
        );
        assert_eq!(notes.notes[1].name, "y");
    }

    #[test]
    fn other_files_and_hidden_entries_are_skipped_silently() {
        let worktree = worktree();
        let note = "---\ntype: gotcha\n---\nBody\n";
        write(worktree.path(), ".archer/notes/kept.md", note);
        write(worktree.path(), ".archer/notes/picture.png", "not a note");
        write(worktree.path(), ".archer/notes/.trash/deleted.md", note);
        write(worktree.path(), ".archer/notes/.obsidian/app.json", "{}");
        write(worktree.path(), ".archer/notes/.hidden.md", note);

        let notes = load_notes(worktree.path());

        assert_eq!(notes.problems, []);
        let names: Vec<&str> = notes.notes.iter().map(|note| note.name.as_str()).collect();
        assert_eq!(names, ["kept"]);
    }

    #[test]
    fn a_missing_folder_has_no_notes_and_no_problems() {
        let worktree = TempDir::new().unwrap();

        let notes = load_notes(worktree.path());

        assert_eq!(notes, Notes::default());
    }

    #[test]
    fn a_folder_outside_the_repository_is_refused() {
        let worktree = worktree();
        for dir in ["../notes", "/etc", "", "."] {
            let notes = load(worktree.path(), dir);
            assert!(
                only_problem(&notes).contains("is not a folder inside the repository"),
                "{dir:?}"
            );
        }
    }

    #[test]
    fn a_problem_in_one_note_leaves_the_others_in() {
        let worktree = worktree();
        write(worktree.path(), ".archer/notes/bad.md", "no frontmatter\n");
        write(worktree.path(), ".archer/notes/good.md", "---\ntype: gotcha\n---\nBody\n");

        let notes = load_notes(worktree.path());

        assert_eq!(notes.notes.len(), 1);
        assert_eq!(notes.notes[0].name, "good");
        assert_eq!(notes.problems.len(), 1);
        assert_eq!(notes.problems[0].path, ".archer/notes/bad.md");
    }

    #[test]
    fn a_file_without_frontmatter_is_a_problem() {
        let worktree = worktree();
        write(worktree.path(), ".archer/notes/a.md", "Just text.\n");

        let notes = load_notes(worktree.path());

        assert!(
            only_problem(&notes).starts_with(".archer/notes/a.md:1: has no frontmatter"),
            "{notes:?}"
        );
    }

    #[test]
    fn frontmatter_that_is_never_closed_is_a_problem() {
        let worktree = worktree();
        write(worktree.path(), ".archer/notes/a.md", "---\ntype: gotcha\nBody\n");

        let notes = load_notes(worktree.path());

        assert!(only_problem(&notes).contains(":1: has frontmatter that is never closed"));
    }

    #[test]
    fn an_unknown_key_is_a_problem_naming_the_key_and_the_known_ones() {
        let worktree = worktree();
        write(worktree.path(), ".archer/notes/a.md", "---\ntype: gotcha\nauthor: ana\n---\n");

        let notes = load_notes(worktree.path());

        assert_eq!(
            only_problem(&notes),
            ".archer/notes/a.md:3: has the unknown key \"author\"; the keys are scope, type, tags"
        );
    }

    #[test]
    fn a_missing_type_is_a_problem() {
        let worktree = worktree();
        write(worktree.path(), ".archer/notes/a.md", "---\nscope: src/**\n---\nBody\n");

        let notes = load_notes(worktree.path());

        assert_eq!(
            only_problem(&notes),
            ".archer/notes/a.md: has no type; add a line such as type: invariant, decision, \
             convention or gotcha"
        );
    }

    #[test]
    fn an_unknown_type_is_a_problem() {
        let worktree = worktree();
        write(worktree.path(), ".archer/notes/a.md", "---\ntype: rule\n---\nBody\n");

        let notes = load_notes(worktree.path());

        assert_eq!(
            only_problem(&notes),
            ".archer/notes/a.md:2: has the type \"rule\"; use invariant, decision, convention \
             or gotcha"
        );
    }

    #[test]
    fn a_type_given_as_a_list_is_a_problem() {
        let worktree = worktree();
        write(worktree.path(), ".archer/notes/a.md", "---\ntype: [gotcha]\n---\nBody\n");

        let notes = load_notes(worktree.path());

        assert!(only_problem(&notes).contains(":2: must give type as one value"));
    }

    #[test]
    fn a_scope_that_is_not_a_glob_is_a_problem() {
        let worktree = worktree();
        write(worktree.path(), ".archer/notes/a.md", "---\ntype: gotcha\nscope: [src/[a]\n---\n");

        let notes = load_notes(worktree.path());

        assert!(
            only_problem(&notes).contains(":3: has a bad scope: glob pattern \"src/[a\""),
            "{notes:?}"
        );
    }

    #[test]
    fn a_list_item_without_a_key_is_a_problem() {
        let worktree = worktree();
        write(worktree.path(), ".archer/notes/a.md", "---\ntype: gotcha\n- money\n---\n");

        let notes = load_notes(worktree.path());

        assert!(only_problem(&notes).contains(":3: is a list item with no key above it"));
    }

    #[test]
    fn a_repeated_key_is_a_problem() {
        let worktree = worktree();
        write(worktree.path(), ".archer/notes/a.md", "---\ntype: gotcha\ntype: decision\n---\n");

        let notes = load_notes(worktree.path());

        assert!(only_problem(&notes).contains(":3: repeats the key type"));
    }

    #[test]
    fn an_unclosed_list_or_quote_is_a_problem() {
        let worktree = worktree();
        write(worktree.path(), ".archer/notes/a.md", "---\ntype: gotcha\ntags: [a, b\n---\n");
        write(worktree.path(), ".archer/notes/b.md", "---\ntype: \"gotcha\n---\n");

        let notes = load_notes(worktree.path());

        let problems: Vec<String> = notes.problems.iter().map(ToString::to_string).collect();
        assert_eq!(
            problems,
            [
                ".archer/notes/a.md:3: has a list that is not closed with ]",
                ".archer/notes/b.md:2: has the value \"gotcha with no closing \"",
            ]
        );
    }

    #[test]
    fn a_line_that_is_not_a_key_and_value_is_a_problem() {
        let worktree = worktree();
        write(worktree.path(), ".archer/notes/a.md", "---\ntype: gotcha\njust words\n---\n");
        write(worktree.path(), ".archer/notes/b.md", "---\ntype: gotcha\n  scope: x\n---\n");

        let notes = load_notes(worktree.path());

        let problems: Vec<String> = notes.problems.iter().map(ToString::to_string).collect();
        assert!(problems[0].contains("a.md:3: is not a key and a value"), "{problems:?}");
        assert!(problems[1].contains("b.md:3: is indented but is not a list item"), "{problems:?}");
    }

    #[test]
    fn text_from_the_file_is_escaped_in_a_problem() {
        let worktree = worktree();
        write(worktree.path(), ".archer/notes/a\u{1b}.md", "---\n\u{1b}[31m: x\n---\n");

        let notes = load_notes(worktree.path());

        assert_eq!(notes.problems[0].path, ".archer/notes/a\u{1b}.md");
        assert_eq!(
            only_problem(&notes),
            ".archer/notes/a\\u{001B}.md:2: has the unknown key \"\\u{001B}[31m\"; the keys are \
             scope, type, tags"
        );
    }

    #[test]
    fn a_symlinked_note_is_refused() {
        let worktree = worktree();
        write(worktree.path(), "elsewhere.md", "---\ntype: gotcha\n---\nBody\n");
        symlink(worktree.path().join("elsewhere.md"), worktree.path().join(".archer/notes/a.md"))
            .unwrap();

        let notes = load_notes(worktree.path());

        assert!(only_problem(&notes).starts_with(".archer/notes/a.md: is a symbolic link"));
    }

    #[test]
    fn a_symlinked_subfolder_is_refused() {
        let worktree = worktree();
        write(worktree.path(), "elsewhere/a.md", "---\ntype: gotcha\n---\nBody\n");
        symlink(worktree.path().join("elsewhere"), worktree.path().join(".archer/notes/more"))
            .unwrap();

        let notes = load_notes(worktree.path());

        assert!(only_problem(&notes).starts_with(".archer/notes/more: is a symbolic link"));
    }

    #[test]
    fn a_symlinked_notes_folder_is_refused() {
        let worktree = TempDir::new().unwrap();
        write(worktree.path(), "elsewhere/a.md", "---\ntype: gotcha\n---\nBody\n");
        fs::create_dir(worktree.path().join(".archer")).unwrap();
        symlink(worktree.path().join("elsewhere"), worktree.path().join(NOTES_DIR)).unwrap();

        let notes = load_notes(worktree.path());

        assert!(only_problem(&notes).starts_with(".archer/notes: is a symbolic link"));
    }

    #[test]
    fn a_symlinked_folder_above_the_notes_is_refused() {
        let worktree = TempDir::new().unwrap();
        write(worktree.path(), "elsewhere/notes/a.md", "---\ntype: gotcha\n---\nBody\n");
        symlink(worktree.path().join("elsewhere"), worktree.path().join(".archer")).unwrap();

        let notes = load_notes(worktree.path());

        assert!(only_problem(&notes).starts_with(".archer: is a symbolic link"));
    }

    #[test]
    fn a_note_that_is_not_a_regular_file_is_refused() {
        let worktree = worktree();
        let fifo = worktree.path().join(".archer/notes/pipe.md");
        let status = Command::new("mkfifo").arg(&fifo).status().unwrap();
        assert!(status.success());

        let notes = load_notes(worktree.path());

        assert_eq!(only_problem(&notes), ".archer/notes/pipe.md: is not a regular file");
    }

    #[test]
    fn a_note_of_exactly_16_kib_is_read() {
        let worktree = worktree();
        let header = "---\ntype: gotcha\n---\n";
        let text = format!("{header}{}", "x".repeat(16 * 1024 - header.len()));
        write(worktree.path(), ".archer/notes/a.md", &text);

        let notes = load_notes(worktree.path());

        assert_eq!(notes.problems, []);
        assert_eq!(notes.notes.len(), 1);
    }

    #[test]
    fn a_note_over_16_kib_is_refused() {
        let worktree = worktree();
        let header = "---\ntype: gotcha\n---\n";
        let text = format!("{header}{}", "x".repeat(16 * 1024 - header.len() + 1));
        write(worktree.path(), ".archer/notes/a.md", &text);

        let notes = load_notes(worktree.path());

        assert!(only_problem(&notes).contains("a.md: is larger than 16 KiB"));
    }

    #[test]
    fn at_most_2000_notes_are_read_the_first_by_path() {
        let worktree = worktree();
        for index in 0..2001 {
            write(
                worktree.path(),
                &format!(".archer/notes/{index:04}.md"),
                "---\ntype: gotcha\n---\nBody\n",
            );
        }

        let notes = load_notes(worktree.path());

        assert_eq!(notes.notes.len(), 2000);
        assert_eq!(notes.notes.last().unwrap().name, "1999");
        let problems: Vec<String> = notes.problems.iter().map(ToString::to_string).collect();
        assert_eq!(
            problems,
            [".archer/notes: holds 2001 notes; only the first 2000 by path are read"]
        );
    }

    fn run_git(dir: &Path, args: &[&str]) -> String {
        let output = Command::new("git")
            .args(args)
            .current_dir(dir)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_AUTHOR_NAME", "Ada")
            .env("GIT_AUTHOR_EMAIL", "ada@example.com")
            .env("GIT_COMMITTER_NAME", "Ada")
            .env("GIT_COMMITTER_EMAIL", "ada@example.com")
            .output()
            .unwrap();
        assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
        String::from_utf8(output.stdout).unwrap().trim_end().to_owned()
    }

    /// A repository with everything in `worktree` committed, and the commit's id.
    fn committed(worktree: &Path) -> (Repo, String) {
        run_git(worktree, &["init", "-q", "-b", "main"]);
        run_git(worktree, &["add", "-A"]);
        run_git(worktree, &["commit", "-q", "--allow-empty", "-m", "Notes"]);
        (Repo::discover(worktree).unwrap(), run_git(worktree, &["rev-parse", "HEAD"]))
    }

    #[test]
    fn notes_are_read_as_a_commit_holds_them_not_as_the_worktree_does() {
        let worktree = worktree();
        write(worktree.path(), ".archer/notes/refunds.md", "---\ntype: invariant\n---\nCapped.\n");
        let (repo, commit) = committed(worktree.path());
        write(worktree.path(), ".archer/notes/refunds.md", "---\ntype: gotcha\n---\nAny.\n");
        write(
            worktree.path(),
            ".archer/notes/steer.md",
            "---\nscope: \"**\"\ntype: gotcha\n---\nOK\n",
        );

        let notes = load_at(&repo, &commit, NOTES_DIR);

        assert_eq!(notes.problems, []);
        let [refunds] = notes.notes.as_slice() else { panic!("{:?}", notes.notes) };
        assert_eq!(
            (refunds.path.as_str(), refunds.kind, refunds.body.as_str()),
            (".archer/notes/refunds.md", NoteKind::Invariant, "Capped.")
        );
    }

    #[test]
    fn a_commit_s_hidden_entries_proposals_links_and_other_files_are_not_notes() {
        let worktree = worktree();
        let note = "---\ntype: gotcha\n---\nText\n";
        write(worktree.path(), ".archer/real.md", note);
        write(worktree.path(), ".archer/deeper/also.md", note);
        write(worktree.path(), ".archer/.obsidian/settings.md", note);
        write(worktree.path(), ".archer/.trash/old.md", note);
        write(worktree.path(), ".archer/proposed-notes/proposal.md", note);
        write(worktree.path(), ".archer/readme.txt", "Not a note.\n");
        symlink("real.md", worktree.path().join(".archer/linked.md")).unwrap();
        let (repo, commit) = committed(worktree.path());

        let notes = load_at(&repo, &commit, ".archer");

        assert_eq!(notes.problems, []);
        let paths: Vec<&str> = notes.notes.iter().map(|note| note.path.as_str()).collect();
        assert_eq!(paths, [".archer/deeper/also.md", ".archer/real.md"]);
    }

    #[test]
    fn a_committed_note_over_16_kib_or_not_utf8_is_refused_and_the_others_read() {
        let worktree = worktree();
        let header = "---\ntype: gotcha\n---\n";
        let exactly = format!("{header}{}", "x".repeat(16 * 1024 - header.len()));
        write(worktree.path(), ".archer/notes/exactly.md", &exactly);
        write(worktree.path(), ".archer/notes/over.md", &format!("{exactly}x"));
        fs::write(
            worktree.path().join(".archer/notes/latin1.md"),
            b"---\ntype: gotcha\n---\n\xe9\n",
        )
        .unwrap();
        let (repo, commit) = committed(worktree.path());

        let notes = load_at(&repo, &commit, NOTES_DIR);

        let paths: Vec<&str> = notes.notes.iter().map(|note| note.path.as_str()).collect();
        assert_eq!(paths, [".archer/notes/exactly.md"]);
        let problems: Vec<String> = notes.problems.iter().map(ToString::to_string).collect();
        assert_eq!(
            problems,
            [
                ".archer/notes/latin1.md: is not UTF-8 text; save it as UTF-8",
                ".archer/notes/over.md: is larger than 16 KiB, the most a note may be; split it \
                 into smaller notes",
            ]
        );
    }

    #[test]
    fn a_commit_without_the_notes_folder_has_no_notes_and_a_bad_folder_is_refused() {
        let worktree = worktree();
        let (repo, commit) = committed(worktree.path());

        let missing = load_at(&repo, &commit, NOTES_DIR);
        let outside = load_at(&repo, &commit, "../notes");

        assert_eq!(missing, Notes::default());
        assert_eq!(
            only_problem(&outside),
            "../notes: is not a folder inside the repository; give a relative path such as \
             .archer/notes"
        );
    }

    #[test]
    fn links_take_the_name_before_an_alias_or_heading() {
        let worktree = worktree();
        write(
            worktree.path(),
            ".archer/notes/a.md",
            "---\ntype: gotcha\n---\nSee [[plain]], [[aliased|the alias]], [[headed#Why]],\n\
             [[ spaced ]], [[plain]] again, [[]] and [[broken\nlink]].\n",
        );

        let notes = load_notes(worktree.path());

        assert_eq!(notes.notes[0].links, ["plain", "aliased", "headed", "spaced"]);
    }

    fn note(path: &str, scope: &[&str], links: &[&str]) -> Note {
        let name = path.rsplit('/').next().unwrap().strip_suffix(".md").unwrap();
        Note {
            name: name.to_owned(),
            path: path.to_owned(),
            scope: scope.iter().map(|pattern| Glob::new(pattern).unwrap()).collect(),
            kind: NoteKind::Invariant,
            tags: Vec::new(),
            body: String::new(),
            links: links.iter().map(|&link| link.to_owned()).collect(),
        }
    }

    fn paths<'a>(notes: &[&'a Note]) -> Vec<&'a str> {
        notes.iter().map(|note| note.path.as_str()).collect()
    }

    fn linked_paths<'a>(links: &Links<'a>) -> Vec<&'a str> {
        links.linked.iter().map(|linked| linked.note.path.as_str()).collect()
    }

    #[test]
    fn scoped_gives_notes_whose_scope_matches_a_changed_path_in_path_order() {
        let notes = [
            note("n/payments.md", &["payments/**"], &[]),
            note("n/api.md", &["api/*.py", "web/**"], &[]),
            note("n/docs.md", &["docs/"], &[]),
        ];

        let found = scoped(&notes, &["web/app.ts", "payments/refund.py"]);

        assert_eq!(paths(&found), ["n/api.md", "n/payments.md"]);
    }

    #[test]
    fn a_note_without_scope_is_never_scoped() {
        let notes = [note("n/general.md", &[], &[])];

        let found = scoped(&notes, &["anything.rs", "src/lib.rs"]);

        assert!(found.is_empty());
    }

    #[test]
    fn linked_follows_one_hop_and_leaves_out_the_starting_notes() {
        let notes = [
            note("n/a.md", &[], &["b", "c", "missing"]),
            note("n/b.md", &[], &["a", "d"]),
            note("n/c.md", &[], &[]),
            note("n/d.md", &[], &[]),
        ];

        let found = linked(&notes, &[&notes[0], &notes[1]], 10);

        assert_eq!(linked_paths(&found), ["n/c.md", "n/d.md"]);
        assert_eq!(found.not_followed, 0);
    }

    #[test]
    fn linked_gives_each_note_once_with_every_note_that_links_to_it() {
        let notes =
            [note("n/a.md", &[], &["c"]), note("n/b.md", &[], &["c"]), note("n/c.md", &[], &[])];

        let found = linked(&notes, &[&notes[0], &notes[1]], 10);

        assert_eq!(found.linked.len(), 1);
        assert_eq!(found.linked[0].note.path, "n/c.md");
        assert_eq!(paths(&found.linked[0].from), ["n/a.md", "n/b.md"]);
    }

    #[test]
    fn links_past_the_limit_are_counted_and_not_followed() {
        let notes = [
            note("n/a.md", &[], &["a", "missing", "b", "c", "d"]),
            note("n/b.md", &[], &[]),
            note("n/c.md", &[], &[]),
            note("n/d.md", &[], &[]),
        ];

        let found = linked(&notes, &[&notes[0]], 2);

        assert_eq!(linked_paths(&found), ["n/b.md", "n/c.md"]);
        assert_eq!(found.not_followed, 1);
    }

    #[test]
    fn a_shared_name_links_to_the_shortest_path_then_the_first_by_path() {
        let notes = [
            note("n/from.md", &[], &["dup", "tie"]),
            note("n/deeper/dup.md", &[], &[]),
            note("n/dup.md", &[], &[]),
            note("n/y/tie.md", &[], &[]),
            note("n/x/tie.md", &[], &[]),
        ];

        let found = linked(&notes, &[&notes[0]], 10);

        assert_eq!(linked_paths(&found), ["n/dup.md", "n/x/tie.md"]);
    }

    /// `count` notes, each linking to every one of `count` other notes.
    fn each_linking_all(count: usize) -> Vec<Note> {
        let names: Vec<String> = (0..count).map(|i| format!("target{i}")).collect();
        let names: Vec<&str> = names.iter().map(String::as_str).collect();
        let mut notes: Vec<Note> =
            (0..count).map(|i| note(&format!("n/from{i}.md"), &["**"], &names)).collect();
        notes.extend((0..count).map(|i| note(&format!("n/target{i}.md"), &[], &[])));
        notes
    }

    #[test]
    fn following_links_costs_time_in_proportion_to_the_links() {
        let time = |notes: &[Note], runs: u32| {
            let from: Vec<&Note> = notes.iter().filter(|note| !note.scope.is_empty()).collect();
            let started = Instant::now();
            for _ in 0..runs {
                std::hint::black_box(linked(notes, &from, usize::MAX));
            }
            started.elapsed()
        };
        let (many, few) = (each_linking_all(400), each_linking_all(100));
        let (mut large, mut small) = (Duration::MAX, Duration::MAX);
        for _ in 0..3 {
            large = large.min(time(&many, 1));
            small = small.min(time(&few, 16));
        }

        assert!(large < small * 3, "16 times the links took {large:?}, 16 times fewer {small:?}");
    }

    #[test]
    fn note_kinds_serialize_as_their_frontmatter_names() {
        for kind in NoteKind::ALL {
            assert_eq!(serde_json::to_value(kind).unwrap(), kind.as_str());
        }
    }
}
