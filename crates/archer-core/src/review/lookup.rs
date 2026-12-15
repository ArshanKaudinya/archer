//! The lookups the whole-change pass plans, and running them on the reviewed code.
//!
//! The model names what to look up; Archer reads it, without the model, from the commit
//! under review through git, from the code index and from the notes the context read. A
//! lookup follows the review's rules: it reads only regular files that the review does not
//! leave out, through git, never the worktree. A lookup that names nothing there, or
//! something it may not read, is answered with a short `not found` item, never an error.
//! Everything read comes from the repository, so it is escaped for the prompt and capped.

use std::cell::{OnceCell, RefCell};
use std::collections::{HashMap, HashSet};
use std::fmt::Write as _;
use std::time::Duration;

use serde::Deserialize;

use crate::context::item::{Item, Source};
use crate::context::line_history::commit_lines;
use crate::context::notes::{self, Note, NoteEmbedder, Search};
use crate::context::{MAX_FOLLOWED_LINKS, governing_revision, note_item};
use crate::diff::{Change, FileDiff, escape_for_prompt, escape_path};
use crate::engine::{read_archerignore, skip_reason};
use crate::git::{Blob, BlobId, BlobReader, CommitId, GitError, LineHistoryError, Repo};
use crate::glob::GlobList;
use crate::index::{self, IndexSummary, IndexedTree, Language};
use crate::model::ModelError;
use crate::queue::Target;
use crate::store::Store;
use crate::time::Timestamp;
use crate::truncate;

/// The most lookups one plan may ask for, as its schema says.
pub(crate) const MAX_LOOKUPS: usize = 4;
const MAX_FILE_LINES: u32 = 200;
const MAX_REFERENCES: usize = 20;
/// Uses of a name read from the index, of which those in files the review leaves out are
/// set aside before the first 20 are shown.
const REFERENCES_READ: usize = 100;
const MAX_NOTES: usize = notes::SEARCH_LIMIT;
const MAX_COMMITS: usize = 5;
const MAX_NAME_BYTES: usize = 256;
const MAX_TITLE_BYTES: usize = 200;
const MAX_LINE_BYTES: usize = 240;
const MAX_BLOB_BYTES: u64 = 1 << 20;
const HISTORY_TIME_LIMIT: Duration = Duration::from_secs(5);
/// What stands between a line's number and its text in what `read_file` answers.
const NUMBER_SEPARATOR: char = '\t';

/// One thing the model asked to look up, as the plan's schema states it.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum Lookup {
    /// Lines `start` to `end` of a file as the change leaves it, at most 200.
    ReadFile { path: String, start: u32, end: u32 },
    /// Up to 20 places in the reviewed code that use a name, from the code index.
    FindReferences { name: String },
    /// Up to 3 notes, by scope, links and meaning.
    SearchNotes { query: String },
    /// Up to 5 earlier commits on lines of a file.
    LineHistory { path: String, start: u32, end: u32 },
}

/// How the title of a `read_file` lookup's answer starts.
const READ_FILE: &str = "read_file ";
/// How the title of a `find_references` lookup's answer starts.
const FIND_REFERENCES: &str = "find_references ";

/// Whether `answer`, a lookup's answer, is the repository's code: lines of a file, or the
/// places that use a name, rather than notes or the history of lines.
pub(crate) fn answers_with_code(answer: &Item) -> bool {
    [READ_FILE, FIND_REFERENCES].iter().any(|start| answer.title().starts_with(start))
}

impl Lookup {
    /// What it asks for, as an item's title, escaped for the prompt.
    fn title(&self) -> String {
        let title = match self {
            Lookup::ReadFile { path, start, end } => {
                format!("{READ_FILE}{}, lines {start} to {end}", escape_path(path))
            }
            Lookup::FindReferences { name } => {
                format!("{FIND_REFERENCES}{}", escape_for_prompt(name))
            }
            Lookup::SearchNotes { query } => format!("search_notes {}", escape_for_prompt(query)),
            Lookup::LineHistory { path, start, end } => {
                format!("line_history {}, lines {start} to {end}", escape_path(path))
            }
        };
        truncate::to_bytes_marked(&title, MAX_TITLE_BYTES)
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Plan {
    lookups: Vec<Lookup>,
}

/// The lookups of the model's plan, or what is wrong with it.
pub(super) fn parse_plan(content: &str) -> Result<Vec<Lookup>, String> {
    let plan: Plan = serde_json::from_str(content).map_err(|error| error.to_string())?;
    if plan.lookups.len() > MAX_LOOKUPS {
        return Err(format!("{} lookups, more than the {MAX_LOOKUPS} allowed", plan.lookups.len()));
    }
    Ok(plan.lookups)
}

/// What lookups read: the code under review, its code index, and the notes the context
/// read, each opened the first time a lookup needs it and kept for the rest.
pub(crate) struct Sources<'a> {
    repo: &'a Repo,
    target: &'a Target,
    notes: &'a [Note],
    embedder: &'a dyn Fn() -> Result<NoteEmbedder, ModelError>,
    now: Timestamp,
    index: OnceCell<Result<IndexedTree, String>>,
    /// The revision whose `.archerignore` and `.gitattributes` the review follows, and that
    /// `.archerignore`, as the context read them.
    rules: OnceCell<Result<(String, GlobList), String>>,
    /// One `git cat-file` for every read.
    blobs: RefCell<Option<BlobReader>>,
    /// The embedding model, or `None` when it could not be reached.
    connected: OnceCell<Option<NoteEmbedder>>,
}

impl<'a> Sources<'a> {
    /// The sources of the review of `target` in `repo`, whose notes, as the context read
    /// them, are `notes`, searched by meaning with the model `embedder` connects to.
    pub(crate) fn new(
        repo: &'a Repo,
        target: &'a Target,
        notes: &'a [Note],
        embedder: &'a dyn Fn() -> Result<NoteEmbedder, ModelError>,
        now: Timestamp,
    ) -> Self {
        Sources {
            repo,
            target,
            notes,
            embedder,
            now,
            index: OnceCell::new(),
            rules: OnceCell::new(),
            blobs: RefCell::new(None),
            connected: OnceCell::new(),
        }
    }

    /// The answer to `lookup`, as a `lookup` item about the whole change: what was found,
    /// or `not found:` and why.
    pub(crate) fn run(&self, store: &mut Store, lookup: &Lookup) -> Item {
        let found = match lookup {
            Lookup::ReadFile { path, start, end } => self.read_file(path, *start, *end),
            Lookup::FindReferences { name } => self.find_references(store, name),
            Lookup::SearchNotes { query } => self.search_notes(store, query),
            Lookup::LineHistory { path, start, end } => self.line_history(path, *start, *end),
        };
        let text = found.unwrap_or_else(|reason| format!("not found: {reason}"));
        Item::new(Source::Lookup, lookup.title(), Vec::new(), text)
    }

    /// A revision naming the reviewed tree.
    fn head(&self) -> &str {
        match self.target {
            Target::Commit(id) | Target::Range { head: id, .. } => id.as_str(),
            Target::Snapshot(snapshot) => snapshot.tree.as_str(),
        }
    }

    fn read_file(&self, path: &str, start: u32, end: u32) -> Result<String, String> {
        let path = checked_path(path)?;
        let (start, end) = checked_lines(start, end)?;
        let text = self.read_text(&self.reviewed_blob(path)?)?;
        let lines: Vec<&str> = text.lines().collect();
        let count = u32::try_from(lines.len()).unwrap_or(u32::MAX);
        if start > count {
            return Err(format!("the file has {count} lines"));
        }
        let end = end.min(count);
        let last = end.min(start.saturating_add(MAX_FILE_LINES - 1));
        let first = usize::try_from(start - 1).unwrap_or(usize::MAX);
        let mut out = String::new();
        for (number, line) in (start..=last).zip(lines.iter().skip(first)) {
            let line = truncate::to_bytes_marked(&escape_for_prompt(line), MAX_LINE_BYTES);
            let _ = writeln!(out, "{number}{NUMBER_SEPARATOR}{line}");
        }
        if last < end {
            let _ = writeln!(
                out,
                "(lines {} to {end} left out: at most {MAX_FILE_LINES} are read)",
                last + 1
            );
        }
        Ok(out)
    }

    fn find_references(&self, store: &mut Store, name: &str) -> Result<String, String> {
        let valid = !name.is_empty()
            && name.len() <= MAX_NAME_BYTES
            && !name.contains(|c: char| c.is_whitespace() || c.is_control());
        if !valid {
            return Err("that is not a name".to_owned());
        }
        let index = self.index(store)?;
        let read = index.references_to(store, name, REFERENCES_READ).map_err(|error| {
            format!("the code index could not be read: {}", escape_for_prompt(&error.to_string()))
        })?;
        let paths: Vec<&str> = read.iter().map(|located| located.path.as_str()).collect();
        let left_out = self.left_out(&paths)?;
        let (shown, hidden): (Vec<_>, Vec<_>) =
            read.iter().partition(|located| !left_out.contains_key(located.path.as_str()));
        let unread = unread_files(index.summary());
        let mut notes = Vec::new();
        if !hidden.is_empty() {
            notes.push(format!(
                "{} uses in files the review leaves out are not shown",
                hidden.len()
            ));
        }
        if unread > 0 {
            let files = if unread == 1 { "1 file".to_owned() } else { format!("{unread} files") };
            notes.push(format!(
                "the code index is incomplete for this name: {files} in the languages it reads \
                 not indexed (too large, too slow, missing or not parsed yet), so a use there is \
                 not ruled out"
            ));
        }
        if shown.is_empty() {
            let languages: Vec<&str> =
                Language::ALL.iter().map(|language| language.as_str()).collect();
            let mut reason = format!(
                "the code index has no use of that name in the files it reads, those in {}; a \
                 use in any other file is not ruled out",
                languages.join(", ")
            );
            for note in &notes {
                let _ = write!(reason, "; {note}");
            }
            return Err(reason);
        }
        let mut texts: HashMap<&str, Result<String, String>> = HashMap::new();
        let mut out = String::new();
        for located in shown.iter().take(MAX_REFERENCES) {
            let text = texts.entry(&located.path).or_insert_with(|| {
                self.reviewed_blob(&located.path).and_then(|oid| self.read_text(&oid))
            });
            let line = text
                .as_ref()
                .ok()
                .and_then(|text| {
                    let index = usize::try_from(located.item.line).ok()?.checked_sub(1)?;
                    text.lines().nth(index)
                })
                .map(|line| {
                    truncate::to_bytes_marked(&escape_for_prompt(line.trim()), MAX_LINE_BYTES)
                })
                .unwrap_or_default();
            let _ = writeln!(
                out,
                "{}:{} ({}): {line}",
                escape_path(&located.path),
                located.item.line,
                located.item.kind.as_str()
            );
        }
        for note in notes {
            let _ = writeln!(out, "({note})");
        }
        Ok(out)
    }

    fn search_notes(&self, store: &mut Store, query: &str) -> Result<String, String> {
        let query = query.trim();
        if query.is_empty() {
            return Err("the query is empty".to_owned());
        }
        let scoped = notes::scoped(self.notes, &[query]);
        let linked = notes::linked(self.notes, &scoped, MAX_FOLLOWED_LINKS);
        let mut found: Vec<&Note> = scoped;
        found.extend(linked.linked.iter().map(|linked| linked.note));
        found.truncate(MAX_NOTES);
        let mut by_meaning = Meaning::NotNeeded;
        if found.len() < MAX_NOTES {
            let rest: Vec<&Note> = self
                .notes
                .iter()
                .filter(|note| !found.iter().any(|kept| kept.path == note.path))
                .collect();
            let wanted = MAX_NOTES - found.len();
            by_meaning = match self.connected.get_or_init(|| (self.embedder)().ok()) {
                None => Meaning::Unavailable,
                Some(embedder) => match notes::search(store, embedder, &rest, query, wanted) {
                    Search::Found(more) => {
                        found.extend(more);
                        Meaning::Searched
                    }
                    Search::Off => Meaning::Off,
                    Search::NotInstalled { .. } | Search::Failed(_) => Meaning::Unavailable,
                },
            };
        }
        let unavailable = "search by meaning unavailable";
        if found.is_empty() {
            return Err(match by_meaning {
                Meaning::Unavailable => {
                    format!("no note's scope or links match the query, and {unavailable}")
                }
                Meaning::Off => "no note's scope or links match the query, and search by \
                                 meaning is off"
                    .to_owned(),
                Meaning::NotNeeded | Meaning::Searched => {
                    "no note's scope, links or meaning matches the query".to_owned()
                }
            });
        }
        let mut texts: Vec<String> = found
            .iter()
            .map(|note| {
                let item = note_item(Source::Lookup, note, Vec::new());
                format!("{}\n{}", item.title(), item.text())
            })
            .collect();
        if matches!(by_meaning, Meaning::Unavailable) {
            texts.push(format!("({unavailable})"));
        }
        Ok(texts.join("\n\n"))
    }

    fn line_history(&self, path: &str, start: u32, end: u32) -> Result<String, String> {
        let path = checked_path(path)?;
        let (start, end) = checked_lines(start, end)?;
        let (head, own): (&CommitId, Vec<CommitId>) = match self.target {
            Target::Commit(id) => (id, vec![id.clone()]),
            Target::Range { base, head } => (
                head,
                self.repo.commits_in_range(base, head).unwrap_or_else(|_| vec![head.clone()]),
            ),
            Target::Snapshot(_) => {
                return Err("the change is not committed, so its lines have no history".to_owned());
            }
        };
        self.reviewed_blob(path)?;
        let limit = MAX_COMMITS + own.len();
        let commits =
            match self.repo.line_history(head, path, start..=end, limit, HISTORY_TIME_LIMIT) {
                Ok(commits) => commits,
                Err(LineHistoryError::LinesOutOfRange { .. }) => {
                    return Err("the lines are past the end of the file".to_owned());
                }
                Err(error) => {
                    return Err(format!(
                        "the history could not be read: {}",
                        escape_for_prompt(&error.to_string())
                    ));
                }
            };
        let earlier: Vec<_> = commits
            .into_iter()
            .filter(|commit| !own.contains(&commit.id))
            .take(MAX_COMMITS)
            .collect();
        if earlier.is_empty() {
            return Err("no earlier commit changed these lines".to_owned());
        }
        Ok(commit_lines(&earlier))
    }

    /// The blob of the regular file at `path` in the reviewed tree, by its mode in git's
    /// listing, so that a symbolic link, a folder or a submodule is never read, and only if
    /// the review does not leave the file out.
    fn reviewed_blob(&self, path: &str) -> Result<BlobId, String> {
        let oid = self
            .repo
            .blob_at(self.head(), path)
            .map_err(|error| could_not_read(&error))?
            .ok_or_else(|| "the reviewed code has no file at that path".to_owned())?;
        match self.left_out(&[path])?.into_values().next() {
            Some(reason) => Err(format!("the review leaves this file out: {reason}")),
            None => Ok(oid),
        }
    }

    /// The revision whose `.archerignore` and `.gitattributes` the review follows, and that
    /// `.archerignore`, which ignores nothing when it cannot be used, as for the diff.
    fn read_rules(&self) -> Result<(String, GlobList), GitError> {
        let governing = governing_revision(self.repo, self.target)?;
        let ignored = read_archerignore(self.repo, &governing)?.unwrap_or_default();
        Ok((governing, ignored))
    }

    /// Of `paths`, those the review leaves out, as the diff and the context do, with the
    /// name of the rule: lockfiles, vendored and generated files, and `.archerignore`.
    fn left_out<'p>(&self, paths: &[&'p str]) -> Result<HashMap<&'p str, &'static str>, String> {
        if paths.is_empty() {
            return Ok(HashMap::new());
        }
        let (governing, ignored) = self
            .rules
            .get_or_init(|| self.read_rules().map_err(|error| could_not_read(&error)))
            .as_ref()
            .map_err(Clone::clone)?;
        let unique: Vec<&str> =
            paths.iter().copied().collect::<HashSet<&str>>().into_iter().collect();
        let generated = self
            .repo
            .attributes_of(governing)
            .and_then(|attributes| self.repo.generated_paths(&attributes, &unique))
            .map_err(|error| could_not_read(&error))?;
        Ok(unique
            .into_iter()
            .filter_map(|path| {
                let file = FileDiff {
                    old_path: Some(path.to_owned()),
                    new_path: Some(path.to_owned()),
                    change: Change::Modified,
                    binary: false,
                    hunks: Vec::new(),
                };
                let reason = skip_reason(&file, |path| generated.contains(path), ignored)?;
                Some((path, reason.name()))
            })
            .collect())
    }

    /// The text of the blob `oid`, read through the one `git cat-file` of these sources.
    fn read_text(&self, oid: &BlobId) -> Result<String, String> {
        let mut slot = self.blobs.borrow_mut();
        let reader = match &mut *slot {
            Some(reader) => reader,
            None => slot.insert(self.repo.blobs().map_err(|error| could_not_read(&error))?),
        };
        match reader.read(oid, MAX_BLOB_BYTES).map_err(|error| could_not_read(&error))? {
            Blob::TooLarge { size } => {
                Err(format!("the file is {size} bytes, over the {MAX_BLOB_BYTES} read"))
            }
            Blob::Content(bytes) if bytes.contains(&0) => Err("the file is not text".to_owned()),
            Blob::Content(bytes) => {
                String::from_utf8(bytes).map_err(|_| "the file is not UTF-8 text".to_owned())
            }
        }
    }

    /// The code index of the reviewed tree, as the context left it: parsing nothing new,
    /// because the context indexed that tree just before.
    fn index(&self, store: &mut Store) -> Result<&IndexedTree, String> {
        self.index
            .get_or_init(|| {
                let mut budget = index::Budget::lasting(Duration::ZERO);
                let head = self.head();
                index::update_within(
                    store,
                    self.repo,
                    head,
                    self.now,
                    index::TIME_LIMIT,
                    &mut budget,
                )
                .map_err(|error| {
                    format!(
                        "the code index could not be read: {}",
                        escape_for_prompt(&error.to_string())
                    )
                })
            })
            .as_ref()
            .map_err(Clone::clone)
    }
}

/// How a search for notes by meaning went.
enum Meaning {
    /// Scope and links found enough.
    NotNeeded,
    Searched,
    /// `notes.embed_model` is unset.
    Off,
    /// The model is not installed, or could not be asked.
    Unavailable,
}

/// The files in a language the index reads whose uses it does not hold: too large or too slow
/// to parse, missing from the clone, or not parsed yet.
fn unread_files(summary: &IndexSummary) -> usize {
    summary.too_large
        + summary.too_slow
        + summary.timed_out
        + summary.missing.len()
        + summary.unfinished.map_or(0, |unfinished| unfinished.left)
}

fn could_not_read(error: &dyn std::error::Error) -> String {
    format!("the file could not be read: {}", escape_for_prompt(&error.to_string()))
}

/// `path` if it names a file inside the repository: relative, with no empty, `.` or `..`
/// part and no control character.
fn checked_path(path: &str) -> Result<&str, String> {
    let inside = !path.is_empty()
        && !path.starts_with('/')
        && !path.contains(char::is_control)
        && path.split('/').all(|part| !matches!(part, "" | "." | ".."));
    if inside { Ok(path) } else { Err("that is not a path inside the repository".to_owned()) }
}

fn checked_lines(start: u32, end: u32) -> Result<(u32, u32), String> {
    if start == 0 || end < start {
        return Err(
            "lines are numbered from 1, and the range must end at or after its start".to_owned()
        );
    }
    Ok((start, end))
}

/// A line of a lookup's answer without the number `read_file` puts in front of it. A line
/// with no number is kept whole.
pub(crate) fn unnumbered(line: &str) -> &str {
    match line.split_once(NUMBER_SEPARATOR) {
        Some((number, text))
            if !number.is_empty() && number.bytes().all(|b| b.is_ascii_digit()) =>
        {
            text
        }
        _ => line,
    }
}

#[cfg(test)]
mod tests {
    use std::fmt::Write as _;
    use std::fs;
    use std::path::Path;
    use std::process::Command;

    use tempfile::TempDir;

    use super::*;
    use crate::git::{Snapshot, TreeId};

    const T0: Timestamp = Timestamp::from_millis(1_700_000_000_000);
    const NOTES_DIR: &str = ".archer/notes";

    fn git(dir: &Path, args: &[&str]) -> String {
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

    fn commit(dir: &Path, files: &[(&str, &str)], message: &str) -> CommitId {
        for (path, content) in files {
            let path = dir.join(path);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, content).unwrap();
        }
        git(dir, &["add", "-A"]);
        git(dir, &["commit", "-q", "-m", message]);
        git(dir, &["rev-parse", "HEAD"]).parse().unwrap()
    }

    /// A repository with a file of 300 numbered lines, a file that uses `refund` 25 times,
    /// and a file holding a control character, all in its last commit.
    struct Fixture {
        dir: TempDir,
        repo: Repo,
        head: CommitId,
        store: Store,
        notes: Vec<Note>,
        embedder: fn() -> Result<NoteEmbedder, ModelError>,
    }

    impl Fixture {
        fn new() -> Fixture {
            let dir = TempDir::new().unwrap();
            git(dir.path(), &["init", "-q", "-b", "main"]);
            let long: String = (1..=300).fold(String::new(), |mut text, n| {
                let _ = writeln!(text, "line {n}");
                text
            });
            let mut uses = String::from("from pay import refund\n\n");
            for n in 0..25 {
                let _ = writeln!(uses, "def use_{n}():\n    return refund({n})\n");
            }
            commit(
                dir.path(),
                &[("pay.py", "def refund(amount):\n    return amount\n")],
                "Add refund",
            );
            let head = commit(
                dir.path(),
                &[("long.txt", &long), ("uses.py", &uses), ("bell.txt", "ring \u{7}\n")],
                "Use refund",
            );
            let repo = Repo::discover(dir.path()).unwrap();
            let mut store = Store::open_in_memory().unwrap();
            index::update(&mut store, &repo, head.as_str(), T0).unwrap();
            let embedder = || Ok(NoteEmbedder::Off);
            Fixture { dir, repo, head, store, notes: Vec::new(), embedder }
        }

        fn run_on(&mut self, target: &Target, lookup: &Lookup) -> Item {
            let sources = Sources::new(&self.repo, target, &self.notes, &self.embedder, T0);
            sources.run(&mut self.store, lookup)
        }

        /// Writes `notes` into the worktree and reads them, as the context does.
        fn write_notes(&mut self, notes: &[(&str, String)]) {
            for (name, text) in notes {
                let path = self.dir.path().join(NOTES_DIR).join(name);
                fs::create_dir_all(path.parent().unwrap()).unwrap();
                fs::write(path, text).unwrap();
            }
            self.notes = notes::load(self.dir.path(), NOTES_DIR).notes;
        }

        fn run(&mut self, lookup: &Lookup) -> Item {
            let target = Target::Commit(self.head.clone());
            self.run_on(&target, lookup)
        }
    }

    fn read_file(path: &str, start: u32, end: u32) -> Lookup {
        Lookup::ReadFile { path: path.to_owned(), start, end }
    }

    fn not_found(item: &Item) -> bool {
        item.text().starts_with("not found: ")
    }

    #[test]
    fn a_plan_of_each_kind_is_read_and_more_than_four_lookups_are_invalid() {
        let plan = r#"{"lookups": [
            {"read_file": {"path": "a.py", "start": 1, "end": 9}},
            {"find_references": {"name": "refund"}},
            {"search_notes": {"query": "refunds"}},
            {"line_history": {"path": "a.py", "start": 3, "end": 4}}
        ]}"#;

        assert_eq!(
            parse_plan(plan).unwrap(),
            [
                read_file("a.py", 1, 9),
                Lookup::FindReferences { name: "refund".to_owned() },
                Lookup::SearchNotes { query: "refunds".to_owned() },
                Lookup::LineHistory { path: "a.py".to_owned(), start: 3, end: 4 },
            ]
        );
        assert_eq!(parse_plan(r#"{"lookups": []}"#).unwrap(), []);
        let five = r#"{"lookups": [{"find_references": {"name": "a"}}, {"find_references": {"name": "b"}}, {"find_references": {"name": "c"}}, {"find_references": {"name": "d"}}, {"find_references": {"name": "e"}}]}"#;
        assert!(parse_plan(five).unwrap_err().contains("more than the 4 allowed"));
        let extra = r#"{"lookups": [{"find_references": {"name": "a", "path": "b"}}]}"#;
        assert!(parse_plan(extra).is_err());
        assert!(parse_plan(r#"{"lookups": [{"run": {"command": "ls"}}]}"#).is_err());
    }

    #[test]
    fn read_file_gives_at_most_200_numbered_lines_of_the_reviewed_commit() {
        let mut fixture = Fixture::new();
        fs::write(fixture.dir.path().join("long.txt"), "changed in the worktree\n").unwrap();

        let item = fixture.run(&read_file("long.txt", 51, 400));

        assert_eq!(item.source(), Source::Lookup);
        assert_eq!(item.title(), "read_file long.txt, lines 51 to 400");
        assert!(item.paths().is_empty());
        let lines: Vec<&str> = item.text().lines().collect();
        assert_eq!(lines.len(), 201, "{}", item.text());
        assert_eq!(lines[0], "51\tline 51");
        assert_eq!(lines[199], "250\tline 250");
        assert_eq!(lines[200], "(lines 251 to 300 left out: at most 200 are read)");
    }

    #[test]
    fn unnumbered_lines_of_read_file_are_the_lines_of_the_file() {
        let mut fixture = Fixture::new();

        let item = fixture.run(&read_file("long.txt", 9, 11));

        let lines: Vec<&str> = item.text().lines().map(unnumbered).collect();
        assert_eq!(lines, ["line 9", "line 10", "line 11"]);
        assert_eq!(unnumbered("src/a.rs:3 (call): x\ty"), "src/a.rs:3 (call): x\ty");
    }

    #[test]
    fn read_file_escapes_control_characters() {
        let mut fixture = Fixture::new();

        let item = fixture.run(&read_file("bell.txt", 1, 1));

        assert_eq!(item.text(), "1\tring \\u{7}\n");
    }

    #[test]
    fn read_file_answers_not_found_outside_the_repository_past_the_file_or_through_a_link() {
        let mut fixture = Fixture::new();
        let outside = TempDir::new().unwrap();
        fs::write(outside.path().join("secret.txt"), "secret\n").unwrap();
        std::os::unix::fs::symlink(
            outside.path().join("secret.txt"),
            fixture.dir.path().join("link.txt"),
        )
        .unwrap();
        std::os::unix::fs::symlink(outside.path(), fixture.dir.path().join("linked")).unwrap();
        fixture.head = commit(fixture.dir.path(), &[], "Add links");
        let absolute = outside.path().join("secret.txt");

        for lookup in [
            read_file("../secret.txt", 1, 1),
            read_file("sub/../long.txt", 1, 1),
            read_file(absolute.to_str().unwrap(), 1, 1),
            read_file("link.txt", 1, 1),
            read_file("linked/secret.txt", 1, 1),
            read_file(".git/config", 1, 1),
            read_file("missing.txt", 1, 1),
            read_file("long.txt", 301, 310),
            read_file("long.txt", 0, 3),
            read_file("long.txt", 9, 3),
        ] {
            let item = fixture.run(&lookup);
            assert!(not_found(&item), "{lookup:?}: {}", item.text());
            assert!(!item.text().contains("secret"), "{lookup:?}: {}", item.text());
        }
    }

    #[test]
    fn find_references_gives_at_most_20_uses_from_the_code_index_with_their_lines() {
        let mut fixture = Fixture::new();

        let item = fixture.run(&Lookup::FindReferences { name: "refund".to_owned() });

        let lines: Vec<&str> = item.text().lines().collect();
        assert_eq!(lines.len(), 20, "{}", item.text());
        assert!(lines.iter().all(|line| line.starts_with("uses.py:")), "{}", item.text());
        assert!(lines.contains(&"uses.py:4 (call): return refund(0)"), "{}", item.text());
    }

    #[test]
    fn find_references_answers_not_found_for_an_unknown_name_or_what_is_no_name() {
        let mut fixture = Fixture::new();

        for name in ["no_such_name", "", "two words", "x\u{1b}[2J"] {
            let item = fixture.run(&Lookup::FindReferences { name: name.to_owned() });
            assert!(not_found(&item), "{name:?}: {}", item.text());
            assert!(!item.title().contains('\u{1b}'), "{}", item.title());
        }
    }

    #[test]
    fn search_notes_gives_at_most_three_notes_by_scope_and_their_links() {
        let mut fixture = Fixture::new();
        let note =
            |scope: &str, body: &str| format!("---\nscope: {scope}\ntype: decision\n---\n{body}\n");
        let notes = [
            ("a.md", note("pay.py", "Refunds are whole cents.")),
            ("b.md", note("*.py", "Python files use four spaces.")),
            ("c.md", note("long.txt", "Long files are generated. See [[linked]].")),
            ("d.md", note("pay*", "Payments are logged.")),
            ("e.md", note("tests/**", "Tests never call the network.")),
            (
                "linked.md",
                "---\ntype: invariant\n---\nGenerated files are never edited.\n".to_owned(),
            ),
        ];
        fixture.write_notes(&notes);
        let titles = |item: &Item| -> Vec<String> {
            item.text()
                .lines()
                .filter(|line| line.starts_with("Note "))
                .map(str::to_owned)
                .collect()
        };

        let by_scope = fixture.run(&Lookup::SearchNotes { query: "pay.py".to_owned() });
        let with_links = fixture.run(&Lookup::SearchNotes { query: "long.txt".to_owned() });
        let missing = fixture.run(&Lookup::SearchNotes { query: "docs/guide.md".to_owned() });

        assert_eq!(
            titles(&by_scope),
            ["Note .archer/notes/a.md", "Note .archer/notes/b.md", "Note .archer/notes/d.md"]
        );
        assert!(by_scope.text().contains("Refunds are whole cents."), "{}", by_scope.text());
        assert_eq!(
            titles(&with_links),
            ["Note .archer/notes/c.md", "Note .archer/notes/linked.md"]
        );
        assert!(with_links.text().contains("Generated files are never edited."));
        assert!(not_found(&missing), "{}", missing.text());
    }

    #[test]
    fn find_references_says_a_name_not_found_is_no_proof_and_when_the_index_is_incomplete() {
        let mut fixture = Fixture::new();
        let unknown = Lookup::FindReferences { name: "no_such_name".to_owned() };

        let complete = fixture.run(&unknown);
        let huge = "refund(0)\n".repeat(120_000);
        fixture.head = commit(fixture.dir.path(), &[("huge.py", &huge)], "Add a huge file");
        let incomplete = fixture.run(&unknown);
        let found = fixture.run(&Lookup::FindReferences { name: "refund".to_owned() });

        assert_eq!(
            complete.text(),
            "not found: the code index has no use of that name in the files it reads, those in \
             go, python, rust, javascript, typescript, tsx; a use in any other file is not ruled \
             out"
        );
        assert!(!complete.text().contains("incomplete"), "{}", complete.text());
        let note = "the code index is incomplete for this name: 1 file in the languages it reads \
                    not indexed";
        assert!(incomplete.text().contains(note), "{}", incomplete.text());
        assert!(found.text().contains(note), "{}", found.text());
    }

    #[test]
    fn lookups_leave_out_files_by_the_rules_before_the_change_not_those_it_adds() {
        let mut fixture = Fixture::new();
        fixture.head = commit(
            fixture.dir.path(),
            &[
                (".archerignore", "secret/**\n"),
                (".gitattributes", "gen/** linguist-generated\n"),
                ("secret/keys.py", "refund(1)\n"),
                ("gen/api.py", "refund(3)\n"),
            ],
            "Hide files from the review",
        );

        let secret = fixture.run(&read_file("secret/keys.py", 1, 1));
        let generated = fixture.run(&read_file("gen/api.py", 1, 1));

        assert!(secret.text().contains("refund(1)"), "{}", secret.text());
        assert!(generated.text().contains("refund(3)"), "{}", generated.text());
    }

    #[test]
    fn lookups_answer_not_found_for_a_file_the_review_leaves_out_and_say_by_which_rule() {
        let mut fixture = Fixture::new();
        commit(
            fixture.dir.path(),
            &[
                (".archerignore", "secret/**\n"),
                (".gitattributes", "gen/** linguist-generated\n"),
                ("secret/keys.py", "refund(1)\n"),
                ("vendor/lib.py", "refund(2)\n"),
                ("gen/api.py", "refund(3)\n"),
                ("Cargo.lock", "refund\n"),
            ],
            "Add files the review leaves out",
        );
        fixture.head = commit(fixture.dir.path(), &[("uses.py", "refund(4)\n")], "Use refund");
        index::update(&mut fixture.store, &fixture.repo, fixture.head.as_str(), T0).unwrap();

        for (path, rule) in [
            ("secret/keys.py", "ignored"),
            ("vendor/lib.py", "vendored"),
            ("gen/api.py", "generated"),
            ("Cargo.lock", "lockfile"),
        ] {
            let read = fixture.run(&read_file(path, 1, 1));
            let history =
                fixture.run(&Lookup::LineHistory { path: path.to_owned(), start: 1, end: 1 });
            let expected = format!("not found: the review leaves this file out: {rule}");
            assert_eq!(read.text(), expected);
            assert_eq!(history.text(), expected);
        }
        let references = fixture.run(&Lookup::FindReferences { name: "refund".to_owned() });
        let text = references.text();
        assert!(text.lines().all(|line| !line.starts_with("secret/")), "{text}");
        assert!(text.lines().all(|line| !line.starts_with("vendor/")), "{text}");
        assert!(text.lines().all(|line| !line.starts_with("gen/")), "{text}");
        assert!(text.contains("(3 uses in files the review leaves out are not shown)"), "{text}");
    }

    #[test]
    fn search_notes_says_when_search_by_meaning_is_unavailable_and_says_it_alike_each_time() {
        let mut fixture = Fixture::new();
        let note = "---\nscope: pay.py\ntype: decision\n---\nRefunds are whole cents.\n";
        fixture.write_notes(&[("a.md", note.to_owned())]);
        fixture.embedder = || Err(ModelError::Unreachable { url: "http://127.0.0.1:1".to_owned() });
        let missing = Lookup::SearchNotes { query: "how refunds are rounded".to_owned() };

        let first = fixture.run(&missing);
        let second = fixture.run(&missing);
        let by_scope = fixture.run(&Lookup::SearchNotes { query: "pay.py".to_owned() });

        assert_eq!(
            first.text(),
            "not found: no note's scope or links match the query, and search by meaning \
             unavailable"
        );
        assert_eq!(first, second);
        assert!(by_scope.text().contains("Refunds are whole cents."), "{}", by_scope.text());
        assert!(
            by_scope.text().ends_with("(search by meaning unavailable)"),
            "{}",
            by_scope.text()
        );
    }

    #[test]
    fn line_history_gives_at_most_five_earlier_commits_and_not_the_reviewed_one() {
        let mut fixture = Fixture::new();
        for n in 1..=6 {
            let text = format!("def refund(amount):\n    return amount * {n}\n");
            commit(fixture.dir.path(), &[("pay.py", &text)], &format!("Change refund {n}"));
        }
        let reviewed = commit(
            fixture.dir.path(),
            &[("pay.py", "def refund(amount):\n    return 0\n")],
            "Reviewed",
        );
        fixture.head = reviewed;
        let lookup = Lookup::LineHistory { path: "pay.py".to_owned(), start: 2, end: 2 };

        let item = fixture.run(&lookup);

        let lines: Vec<&str> = item.text().lines().collect();
        assert_eq!(lines.len(), 5, "{}", item.text());
        assert!(lines[0].ends_with("Change refund 6"), "{}", item.text());
        assert!(!item.text().contains("Reviewed"), "{}", item.text());
    }

    #[test]
    fn line_history_answers_not_found_past_the_file_through_a_link_or_uncommitted() {
        let mut fixture = Fixture::new();
        std::os::unix::fs::symlink("long.txt", fixture.dir.path().join("link.txt")).unwrap();
        fixture.head = commit(fixture.dir.path(), &[], "Add a link");
        let tree: TreeId = git(fixture.dir.path(), &["rev-parse", "HEAD^{tree}"]).parse().unwrap();
        let snapshot = Target::Snapshot(Snapshot { base: Some(fixture.head.clone()), tree });
        let history =
            |path: &str, start, end| Lookup::LineHistory { path: path.to_owned(), start, end };

        for lookup in
            [history("long.txt", 400, 401), history("link.txt", 1, 1), history("../x", 1, 1)]
        {
            let item = fixture.run(&lookup);
            assert!(not_found(&item), "{lookup:?}: {}", item.text());
        }
        let uncommitted = fixture.run_on(&snapshot, &history("long.txt", 1, 2));
        assert!(not_found(&uncommitted), "{}", uncommitted.text());
    }
}
