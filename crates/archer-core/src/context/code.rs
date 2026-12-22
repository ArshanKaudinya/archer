//! What the code index says about a change: the symbols it changes (`changed_symbols`), the
//! places that use them (`callers`), and the definitions of what its new lines use
//! (`definitions`). `docs/context.md` describes the three sources.
//!
//! Everything is read from the trees of the change, never from the worktree. Names,
//! signatures, paths and lines of code all come from the repository, so each is escaped as
//! it goes into an item.

pub(crate) mod enclosing;
mod items;
mod sites;
mod symbols;
mod uses;

use std::collections::{BTreeSet, HashMap, HashSet};
use std::fmt;
use std::ops::RangeInclusive;
use std::time::Duration;

use super::covering_tests;
use super::item::Source;
use super::test_paths::is_test_path;
use crate::diff::{FileDiff, LineKind, SkipReason, escape_for_prompt};
use crate::escape;
use crate::git::{GitError, Repo, WordMatches};
use crate::index::{
    self, Definition, DefinitionKind, IndexError, IndexedTree, Located, ReferenceKind,
};
use crate::store::Store;
use crate::time::Timestamp;

use enclosing::GuessedFunction;
use items::{
    Callers, ChangedLines, Defined, FileDefinitions, FileSymbols, FoundBy, FoundDefinition, Side,
    UsedName,
};
pub(crate) use items::{CodeItems, unnumbered};
use sites::{MAX_BYTES_READ, Site, SiteReader, SitesRead};
pub(crate) use symbols::{ChangedSymbol, SymbolChange};
use uses::{Meaning, Named};

/// Changed files looked at; the rest are reported as left out.
const MAX_FILES: usize = 50;
/// Changed symbols listed per file, each with its callers.
pub(super) const MAX_SYMBOLS_PER_FILE: usize = 20;
/// Uses of a name read per symbol, to rank. The index hands over calls first, then uses as
/// a type, so these are the best by kind; the ranking then puts those that surely
/// mean the symbol, files outside tests and near it first. A thousand rows take milliseconds and tens of kilobytes, and
/// leave room for a name's tests to outnumber its other uses many times over. `git grep`
/// keeps as many lines per name.
const CANDIDATE_POOL: usize = 1000;
/// A name defined in more places than this is too ambiguous for its definitions to help.
pub(super) const MAX_DEFINITIONS_PER_NAME: usize = 5;
/// Definitions shown per changed file.
pub(super) const MAX_DEFINITIONS_PER_FILE: usize = 10;
/// A definition of at most this many lines is shown whole, and a longer one by its signature.
const MAX_LINES_SHOWN_WHOLE: usize = 12;
/// Names whose definitions are looked up per changed file, besides those the change itself
/// defines, which most calls already show: enough to fill the definitions
/// even when many names are defined outside the repository or are too ambiguous.
pub(super) const MAX_NAMES_PER_FILE: usize = 30;
/// How long `git grep` may search for the callers the index does not know, those of every
/// name at once.
const GREP_TIME_LIMIT: Duration = Duration::from_secs(5);
const EVERY_LINE: std::ops::RangeInclusive<u32> = 1..=u32::MAX;

/// How long the slow steps of [`gather_within`] may take.
#[derive(Debug, Clone, Copy)]
pub(super) struct TimeLimits {
    /// Parsing and querying one file for the code index of the tree before the change.
    pub(super) index_file: Duration,
    /// `git grep`, for every name at once.
    pub(super) grep: Duration,
}

pub(super) const TIME_LIMITS: TimeLimits =
    TimeLimits { index_file: index::TIME_LIMIT, grep: GREP_TIME_LIMIT };

/// The change to read about.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Request<'a> {
    /// The repository.
    pub(crate) repo: &'a Repo,
    /// A revision naming the tree before the change, or `None` when the change starts from
    /// nothing, as a root commit does.
    pub(crate) base: Option<&'a str>,
    /// A revision naming the tree after the change.
    pub(crate) head: &'a str,
    /// The tree after the change, indexed, without the files in `excluded`.
    pub(crate) head_index: &'a IndexedTree,
    /// The files of the tree after the change that the review leaves out, and why.
    pub(crate) excluded: &'a HashMap<&'a str, SkipReason>,
    /// The change, as `Repo::diff` makes it: hunks that show whole functions.
    pub(crate) files: &'a [FileDiff],
    /// When the index is used, to record its use.
    pub(crate) now: Timestamp,
}

/// What the three sources give each call, and what could not be built.
#[derive(Debug)]
pub(crate) struct CodeContext {
    pub(crate) items: CodeItems,
    /// What was left out, in the order it was found.
    pub(crate) left_out: Vec<LeftOut>,
    names_outside_tests: HashMap<String, Vec<String>>,
    pub(crate) touched: Vec<TouchedSymbol>,
}

/// A symbol the change touches outside test code, in a file the index reads: one of the
/// first 20 of its file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct TouchedSymbol {
    /// The changed file that holds it.
    pub(crate) path: String,
    pub(crate) symbol: ChangedSymbol,
    /// The other changed files that use its name, among the uses the index hands over.
    pub(crate) used_in: BTreeSet<String>,
}

impl CodeContext {
    /// The names of the symbols the change adds, modifies or removes in the changed file at
    /// `path`, all of them but those in test code, in the order of the file; empty for a
    /// file the index does not read.
    #[must_use]
    pub(crate) fn names_outside_tests(&self, path: &str) -> &[String] {
        self.names_outside_tests.get(path).map_or(&[], Vec::as_slice)
    }
}

/// Something about the change that no item covers.
#[derive(Debug)]
pub(crate) enum LeftOut {
    /// Changed files past the first 50, about which nothing was built.
    Files {
        /// How many.
        count: usize,
    },
    /// The tree before the change could not be indexed, so changed symbols come from the
    /// new side alone.
    Base(IndexError),
    /// A changed file's version before the change was not indexed, too large or in another
    /// language, so its changed symbols come from the new side alone.
    OldSide {
        /// The changed file.
        path: String,
    },
    /// A changed file the index could not parse, too large or out of time, so its changed
    /// symbols, the definitions it uses and the tests that reference it are missing.
    NotParsed {
        /// The changed file.
        path: String,
    },
    /// Changed symbols of one file past its first 20; they and their callers are missing.
    Symbols {
        /// The changed file.
        path: String,
        /// How many symbols.
        count: usize,
    },
    /// Functions guessed changed in a file the index does not read, past the first 20;
    /// their callers are missing.
    Functions {
        /// The changed file.
        path: String,
        /// How many functions.
        count: usize,
    },
    /// Hunks of a file the index does not read, past its first 20,000 lines of hunks, in
    /// which changed functions were not looked for; their callers are missing.
    HunksNotRead {
        /// The changed file.
        path: String,
        /// How many hunks.
        hunks: usize,
    },
    /// Git or the index failed while building one source for one changed file.
    Failed {
        /// The changed file.
        path: String,
        /// What is missing for it.
        source: Source,
        /// What failed.
        error: CodeError,
    },
    /// Names the new lines of one file use whose definitions are not shown, past the
    /// names looked up or the definitions shown.
    Names {
        /// The changed file.
        path: String,
        /// How many names.
        count: usize,
    },
    /// Each name the new lines of one file use that the repository defines is defined in
    /// more than 5 places, so none has its definitions shown.
    Ambiguous {
        /// The changed file.
        path: String,
        /// How many names.
        count: usize,
    },
    /// `git grep` failed, so the callers only it finds are missing: those of functions in
    /// files the code index does not read, and uses of a name as a value.
    Grep(GitError),
    /// `git grep` ran out of time, so callers only it finds may be missing.
    GrepStopped,
    /// The files of the new tree could not be listed, so no call sites are shown, and
    /// definitions only by their signatures.
    Tree(GitError),
    /// A file holding call sites or definitions could not be read, so its code is not shown.
    Unreadable {
        /// The file.
        path: String,
        /// What failed.
        error: GitError,
    },
    /// Files past the bytes read for call sites and definitions in one review were not read,
    /// so their code is not shown.
    ReadLimit,
    /// A file of either tree whose content is not in this partial clone, so the index
    /// does not read it and no call site in it is shown.
    NotInClone {
        /// The file.
        path: String,
    },
}

impl LeftOut {
    /// The most important source it leaves something out of.
    #[must_use]
    pub(crate) fn source(&self) -> Source {
        match self {
            LeftOut::Files { .. }
            | LeftOut::Base(_)
            | LeftOut::OldSide { .. }
            | LeftOut::NotParsed { .. }
            | LeftOut::Symbols { .. }
            | LeftOut::NotInClone { .. } => Source::ChangedSymbols,
            LeftOut::Failed { source, .. } => *source,
            LeftOut::Names { .. } | LeftOut::Ambiguous { .. } => Source::Definitions,
            LeftOut::Functions { .. }
            | LeftOut::HunksNotRead { .. }
            | LeftOut::Grep(_)
            | LeftOut::GrepStopped
            | LeftOut::Tree(_)
            | LeftOut::Unreadable { .. }
            | LeftOut::ReadLimit => Source::Callers,
        }
    }

    fn is_read_limit(&self) -> bool {
        matches!(self, LeftOut::ReadLimit)
    }
}

impl fmt::Display for LeftOut {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let shown = |text: &str| escape::for_display(text).into_owned();
        match self {
            LeftOut::Files { count } => write!(
                f,
                "changed files past the first {MAX_FILES} have no symbols, callers or \
                 definitions: {count} of them"
            ),
            LeftOut::Base(error) => write!(
                f,
                "the tree before the change could not be indexed, so changed symbols are not \
                 told added from modified, and removed ones are missing: {}",
                shown(&error.to_string())
            ),
            LeftOut::OldSide { path } => write!(
                f,
                "{}: its version before the change was not indexed, so its changed symbols \
                 are not told added from modified, and removed ones are missing",
                shown(path)
            ),
            LeftOut::NotParsed { path } => write!(
                f,
                "{}: it was too large or too slow to parse, so its changed symbols, the \
                 definitions it uses and the tests that reference them are not shown",
                shown(path)
            ),
            LeftOut::Symbols { path, count } => write!(
                f,
                "{}: changed symbols past the first {MAX_SYMBOLS_PER_FILE} are not listed, \
                 nor are their callers: {count} of them",
                shown(path)
            ),
            LeftOut::Functions { path, count } => write!(
                f,
                "{}: functions the change seems to touch past the first \
                 {MAX_SYMBOLS_PER_FILE} have no callers: {count} of them",
                shown(path)
            ),
            LeftOut::HunksNotRead { path, hunks } => write!(
                f,
                "{}: changed functions were not looked for in hunks past its first {} lines, \
                 so they have no callers: {hunks} hunks",
                shown(path),
                enclosing::MAX_LINES_READ
            ),
            LeftOut::Failed { path, source, error } => write!(
                f,
                "{}: no {} items, because {}",
                shown(path),
                source_name(*source),
                shown(&error.to_string())
            ),
            LeftOut::Names { path, count } => write!(
                f,
                "{}: names its new lines use whose definitions are not shown, past the first \
                 {MAX_NAMES_PER_FILE} names or {MAX_DEFINITIONS_PER_FILE} definitions: {count} of them",
                shown(path)
            ),
            LeftOut::Ambiguous { path, count } => write!(
                f,
                "{}: no definitions are shown, because each name its new lines use that the \
                 repository defines is defined in more than {MAX_DEFINITIONS_PER_NAME} places: \
                 {count} of them",
                shown(path)
            ),
            LeftOut::Grep(error) => write!(
                f,
                "callers the code index does not know are missing, because {}",
                shown(&error.to_string())
            ),
            LeftOut::GrepStopped => write!(
                f,
                "git grep was stopped after {} s, so callers the code index does not know may be \
                 missing",
                GREP_TIME_LIMIT.as_secs()
            ),
            LeftOut::Tree(error) => write!(
                f,
                "no call sites are shown, and definitions only by their signatures, because the \
                 files of the tree after the change could not be listed: {}",
                shown(&error.to_string())
            ),
            LeftOut::Unreadable { path, error } => write!(
                f,
                "{}: its code is not shown, because it could not be read: {}",
                shown(path),
                shown(&error.to_string())
            ),
            LeftOut::ReadLimit => write!(
                f,
                "code in files read past the first {} MiB is not shown",
                MAX_BYTES_READ >> 20
            ),
            LeftOut::NotInClone { path } => write!(
                f,
                "{}: it is not in this partial clone, so its code is not read",
                shown(path)
            ),
        }
    }
}

fn source_name(source: Source) -> &'static str {
    match source {
        Source::ChangedSymbols => "changed symbols",
        Source::Callers => "callers",
        Source::Definitions => "definitions",
        _ => "context",
    }
}

/// Why the code sources could not be built at all.
#[derive(Debug, thiserror::Error)]
pub(crate) enum CodeError {
    /// The code index could not be updated or queried.
    #[error(transparent)]
    Index(#[from] IndexError),
    /// Git could not list the tree or read a file.
    #[error(transparent)]
    Git(#[from] GitError),
}

/// Finds what the `changed_symbols`, `callers` and `definitions` items of a change hold,
/// indexing the tree before it first. [`CodeItems::about`] makes them for each call, with
/// only what is about the call's piece of the diff. Only files with hunks count as changed,
/// and only the first 50.
///
/// - **Changed symbols:** one item per changed file with symbols, at most 20 each: the
///   definitions its added and removed lines belong to, each added, modified (with its new
///   signature, if that changed) or removed. A blank line belongs to no definition; lines
///   just above a definition, such as its doc comment, belong to it; any other line belongs
///   to the innermost definition around it.
/// - **Callers:** for each changed symbol not added, its uses in the new tree outside its
///   own definition and files the review leaves out, matched by name: those that name its
///   own type or module first, then code, non-test files, the definition's folder and calls,
///   then by path and line. Those that seem to mean another symbol, as `Limiter::new` does when
///   `Server::new` changed, are shown only when there is no better one. The first 3 sites go
///   in one item and the next 2 in an item the budget drops earlier. A site the call's diff
///   shows is left out, and the next one takes its place. A constant or function for which
///   the index finds nothing better than those is searched for with `git grep` too, since
///   the index knows only calls and types. In a file the index did not parse, whether for
///   its language or its size, the functions around the changed lines are guessed from the
///   hunks and found with `git grep`.
/// - **Definitions:** one item per changed file, with at most 10 definitions of names the
///   lines the call adds to it use, the closest first: in the same file, then the same
///   folder, then anywhere. One of at most 12 lines is shown whole, and any other by its
///   signature. Those the call's diff already shows, and names defined in more than 5
///   places, are left out.
///
/// Failures that leave out part of the context, such as one file that cannot be read, are
/// reported in [`CodeContext::left_out`].
///
/// The slow steps are limited to `limits`, and the tree before the change is indexed with
/// what is left of the review's `budget`.
pub(super) fn gather_within(
    store: &mut Store,
    request: &Request<'_>,
    limits: TimeLimits,
    budget: &mut index::Budget,
) -> CodeContext {
    let mut left_out = Vec::new();
    let mut changed: Vec<&FileDiff> =
        request.files.iter().filter(|file| !file.hunks.is_empty()).collect();
    let changed_paths: HashSet<&str> = changed.iter().map(|file| file.path()).collect();
    if changed.len() > MAX_FILES {
        left_out.push(LeftOut::Files { count: changed.len() - MAX_FILES });
        changed.truncate(MAX_FILES);
    }
    let base = Base::index(store, request, limits.index_file, budget, &mut left_out);
    let head = request.head_index;
    let store: &Store = store;

    let mut files = Vec::with_capacity(changed.len());
    for diff in changed {
        match ChangedFile::read(store, &base, head, diff, &mut left_out) {
            Ok(file) => files.push(file),
            Err(error) => left_out.push(LeftOut::Failed {
                path: diff.path().to_owned(),
                source: Source::ChangedSymbols,
                error: error.into(),
            }),
        }
    }

    let mut items = CodeItems {
        symbols: files.iter().filter_map(ChangedFile::symbols).collect(),
        ..CodeItems::default()
    };
    let mut trees = Trees {
        before: request.base.map(|base| SiteReader::new(request.repo, base)),
        after: SiteReader::new(request.repo, request.head),
    };
    let mut touched = Vec::new();
    let mut subjects: Vec<Subject<'_>> = Vec::new();
    for file in files.iter().filter(|file| !file.in_test_file) {
        let found = match &file.found {
            Found::Symbols(symbols) => {
                let outside_tests = symbols.iter().filter(|symbol| !file.is_test_code(symbol));
                outside_tests.into_iter().try_for_each(|symbol| {
                    let (changed, subject) =
                        search(store, head, file, symbol, &changed_paths, &mut trees)?;
                    touched.push(changed);
                    subjects.extend(subject);
                    Ok(())
                })
            }
            Found::Functions(functions) => {
                subjects.extend(functions.iter().map(|function| Subject::guessed(file, function)));
                Ok(())
            }
        };
        if let Err(error) = found {
            left_out.push(callers_failed(file.path(), error));
        }
    }
    let grepped = grep_names(request, &subjects, limits.grep, &mut left_out);
    for subject in &subjects {
        match subject.candidates(store, head, &mut trees.after, &grepped) {
            Ok(candidates) => {
                items.callers.push(subject.callers(&candidates, request.files, &mut trees.after));
            }
            Err(error) => left_out.push(callers_failed(subject.home, error)),
        }
    }

    let changed_names: HashSet<&str> = files
        .iter()
        .flat_map(|file| match &file.found {
            Found::Symbols(symbols) => symbols.iter().map(|symbol| symbol.name.as_str()).collect(),
            Found::Functions(_) => Vec::new(),
        })
        .collect();
    for file in &files {
        match definitions(store, head, file, &changed_names, &mut trees.after) {
            Ok(definitions) => items.definitions.extend(definitions),
            Err(error) => left_out.push(LeftOut::Failed {
                path: file.path().to_owned(),
                source: Source::Definitions,
                error: error.into(),
            }),
        }
    }
    left_out.append(&mut trees.after.left_out);
    let names_outside_tests =
        files.into_iter().map(|file| (file.path().to_owned(), file.names_outside_tests)).collect();
    CodeContext { items, left_out, names_outside_tests, touched }
}

/// Whether the file at `path` is in a programming language, judged by its extension.
pub(crate) fn is_program(path: &str) -> bool {
    enclosing::guessed_in(path)
}

/// The tree before the change, as far as it is known.
enum Base {
    /// The change starts from nothing.
    Empty,
    Indexed(Box<IndexedTree>),
    /// It could not be indexed.
    Unknown,
}

impl Base {
    /// Indexes the tree before the change with what is left of `budget`.
    fn index(
        store: &mut Store,
        request: &Request<'_>,
        time_limit: Duration,
        budget: &mut index::Budget,
        left_out: &mut Vec<LeftOut>,
    ) -> Base {
        let Some(base) = request.base else { return Base::Empty };
        match index::update_within(store, request.repo, base, request.now, time_limit, budget) {
            Ok(indexed) => {
                let missing = indexed.summary().missing.iter();
                left_out.extend(missing.map(|path| LeftOut::NotInClone { path: path.clone() }));
                Base::Indexed(Box::new(indexed))
            }
            Err(error) => {
                left_out.push(LeftOut::Base(error));
                Base::Unknown
            }
        }
    }
}

/// A changed file, and what changed in it.
struct ChangedFile<'a> {
    diff: &'a FileDiff,
    found: Found<'a>,
    /// Where the changed symbols past those in `found` are.
    symbols_not_listed: Vec<ChangedLines>,
    /// The names of every changed symbol outside test code, those past `found` included.
    names_outside_tests: Vec<String>,
    /// Whether its path says it holds tests, so that all of it is test code.
    in_test_file: bool,
    /// Its inline test modules, after the change and before it.
    test_modules: TestModules,
}

/// The lines of a file's inline test modules, on each side of the change.
#[derive(Default)]
struct TestModules {
    head: Vec<RangeInclusive<u32>>,
    base: Vec<RangeInclusive<u32>>,
}

enum Found<'a> {
    /// The index parsed the file, at most the first 20 of them.
    Symbols(Vec<ChangedSymbol>),
    /// The index did not parse the file: its language is not indexed, or it was too large
    /// or ran out of time. The changed functions are guessed, and `git grep`, which is fast
    /// on large files too, finds their callers.
    Functions(Vec<GuessedFunction<'a>>),
}

impl<'a> ChangedFile<'a> {
    fn read(
        store: &Store,
        base: &Base,
        head: &IndexedTree,
        diff: &'a FileDiff,
        left_out: &mut Vec<LeftOut>,
    ) -> Result<Self, IndexError> {
        let path = diff.path().to_owned();
        let read_from = match (&diff.new_path, base, &diff.old_path) {
            (Some(path), ..) => Some((head, path)),
            (None, Base::Indexed(base), Some(path)) => Some((base.as_ref(), path)),
            (None, ..) => None,
        };
        let indexed = match read_from {
            Some((tree, path)) => tree.indexes(store, path)?,
            None => false,
        };
        if !indexed {
            if let Some((tree, read)) = read_from
                && tree.gave_up_on(store, read)?
            {
                left_out.push(LeftOut::NotParsed { path: path.clone() });
            }
            let guessed = guessed_functions(diff);
            if guessed.hunks_not_read > 0 {
                let hunks = guessed.hunks_not_read;
                left_out.push(LeftOut::HunksNotRead { path: path.clone(), hunks });
            }
            let mut functions = guessed.functions;
            if functions.len() > MAX_SYMBOLS_PER_FILE {
                let count = functions.len() - MAX_SYMBOLS_PER_FILE;
                left_out.push(LeftOut::Functions { path, count });
                functions.truncate(MAX_SYMBOLS_PER_FILE);
            }
            return Ok(ChangedFile {
                diff,
                found: Found::Functions(functions),
                symbols_not_listed: Vec::new(),
                names_outside_tests: Vec::new(),
                in_test_file: is_test_path(diff.path()),
                test_modules: TestModules::default(),
            });
        }
        let head_definitions = match &diff.new_path {
            Some(path) => head.definitions_in(store, path, EVERY_LINE)?,
            None => Vec::new(),
        };
        let base_definitions = match (base, &diff.old_path) {
            (Base::Empty, _) | (_, None) => Some(Vec::new()),
            (Base::Unknown, Some(_)) => None,
            (Base::Indexed(base), Some(old_path)) => {
                if base.indexes(store, old_path)? {
                    Some(base.definitions_in(store, old_path, EVERY_LINE)?)
                } else {
                    left_out.push(LeftOut::OldSide { path: path.clone() });
                    None
                }
            }
        };
        let mut symbols =
            symbols::changed_symbols(base_definitions.as_deref(), &head_definitions, &diff.hunks);
        let test_modules = TestModules {
            head: test_modules(diff.new_path.as_deref(), &head_definitions),
            base: test_modules(
                diff.old_path.as_deref(),
                base_definitions.as_deref().unwrap_or(&[]),
            ),
        };
        let mut file = ChangedFile {
            diff,
            found: Found::Symbols(Vec::new()),
            symbols_not_listed: symbols
                .iter()
                .skip(MAX_SYMBOLS_PER_FILE)
                .map(changed_lines)
                .collect(),
            names_outside_tests: Vec::new(),
            in_test_file: is_test_path(&path),
            test_modules,
        };
        file.names_outside_tests = symbols
            .iter()
            .filter(|symbol| !file.is_test_code(symbol))
            .map(|symbol| symbol.name.clone())
            .collect();
        if !file.symbols_not_listed.is_empty() {
            left_out.push(LeftOut::Symbols { path, count: file.symbols_not_listed.len() });
            symbols.truncate(MAX_SYMBOLS_PER_FILE);
        }
        file.found = Found::Symbols(symbols);
        Ok(file)
    }

    /// Whether `symbol` is test code: in a test file, or in an inline test module on the
    /// side of the change it is on.
    fn is_test_code(&self, symbol: &ChangedSymbol) -> bool {
        let modules = match symbol.change {
            SymbolChange::Removed { .. } => &self.test_modules.base,
            _ => &self.test_modules.head,
        };
        self.in_test_file || modules.iter().any(|module| module.contains(symbol.lines.start()))
    }

    fn path(&self) -> &'a str {
        self.diff.path()
    }

    fn symbols(&self) -> Option<FileSymbols> {
        let Found::Symbols(symbols) = &self.found else { return None };
        let listed = symbols
            .iter()
            .map(|symbol| (changed_lines(symbol), describe_symbol(symbol).join("\n")))
            .collect();
        let unlisted = self.symbols_not_listed.clone();
        Some(FileSymbols { path: self.path().to_owned(), listed, unlisted })
    }
}

/// Where `symbol` is in its file.
fn changed_lines(symbol: &ChangedSymbol) -> ChangedLines {
    let side = match symbol.change {
        SymbolChange::Removed { .. } => Side::Old,
        _ => Side::New,
    };
    ChangedLines { side, lines: symbol.lines.clone() }
}

/// The lines of the inline test modules among `definitions` of the file at `path`.
fn test_modules(path: Option<&str>, definitions: &[Definition]) -> Vec<RangeInclusive<u32>> {
    let Some(path) = path else { return Vec::new() };
    definitions
        .iter()
        .filter(|definition| covering_tests::is_inline_test_module(path, definition))
        .map(|definition| definition.lines.clone())
        .collect()
}

/// The functions the hunks of a file in a programming language seem to change, each once.
fn guessed_functions(diff: &FileDiff) -> enclosing::Guessed<'_> {
    if !enclosing::guessed_in(diff.path()) {
        return enclosing::Guessed::default();
    }
    enclosing::changed_functions(&diff.hunks)
}

fn describe_symbol(symbol: &ChangedSymbol) -> Vec<String> {
    let kind = symbol.kind.as_str();
    let name = escape_for_prompt(&symbol.name);
    let (start, end) = (symbol.lines.start(), symbol.lines.end());
    let lines = if start == end { format!("line {start}") } else { format!("lines {start}-{end}") };
    let (what, signature) = match &symbol.change {
        SymbolChange::Added { signature } => ("added", signature),
        SymbolChange::Modified { signature } => ("modified", signature),
        SymbolChange::Changed { signature } => ("changed", signature),
        SymbolChange::Removed { signature } => {
            return vec![
                format!("{kind} {name}, {lines} before the change: removed"),
                format!("  {}", escape_for_prompt(signature)),
            ];
        }
        SymbolChange::SignatureChanged { old, new } => {
            return vec![
                format!("{kind} {name}, {lines}: signature changed"),
                format!("  was: {}", escape_for_prompt(old)),
                format!("  now: {}", escape_for_prompt(new)),
            ];
        }
    };
    vec![format!("{kind} {name}, {lines}: {what}"), format!("  {}", escape_for_prompt(signature))]
}

/// That the callers of what the changed file at `path` defines could not be found.
fn callers_failed(path: &str, error: IndexError) -> LeftOut {
    LeftOut::Failed { path: path.to_owned(), source: Source::Callers, error: error.into() }
}

/// A symbol whose callers are wanted.
struct Subject<'a> {
    name: &'a str,
    /// The changed file that defines it.
    home: &'a str,
    /// What tells its uses from those of another symbol, or `None` for one guessed.
    named: Option<Named<'a>>,
    /// Where it is there, or `None` when that is not known.
    defined_on: Option<ChangedLines>,
    search: CallerSearch,
}

/// How a symbol's callers are searched for.
enum CallerSearch {
    /// In the index, which found these.
    Index(Candidates),
    /// In the index, for a symbol the change removed, so the uses found are broken.
    IndexAfterRemoval(Candidates),
    /// With `git grep`, besides those the index found, which all seem to mean another symbol.
    /// Lines within `definitions`, those of the name in the new tree as far as they are
    /// known, are no uses of it.
    Grep { definitions: Vec<Located<RangeInclusive<u32>>>, indexed: Candidates },
}

/// Reads code from the trees of a change.
struct Trees<'r> {
    before: Option<SiteReader<'r>>,
    after: SiteReader<'r>,
}

/// `symbol` of `file`, with the other changed files that use its name, and how its callers are
/// searched for, or `None` for an added symbol, which has no callers yet.
fn search<'a>(
    store: &Store,
    head: &IndexedTree,
    file: &ChangedFile<'a>,
    symbol: &'a ChangedSymbol,
    changed_paths: &HashSet<&str>,
    trees: &mut Trees<'_>,
) -> Result<(TouchedSymbol, Option<Subject<'a>>), IndexError> {
    let candidates = indexed_candidates(store, head, file, symbol)?;
    let touched = TouchedSymbol {
        path: file.path().to_owned(),
        symbol: symbol.clone(),
        used_in: candidates
            .sites
            .iter()
            .map(|site| site.path.as_str())
            .filter(|path| *path != file.path() && changed_paths.contains(path))
            .map(str::to_owned)
            .collect(),
    };
    if matches!(symbol.change, SymbolChange::Added { .. }) {
        return Ok((touched, None));
    }
    let named = named(file, symbol, trees);
    let reader = &mut trees.after;
    let sites = uses::judged(store, head, reader, named.as_ref(), candidates.sites, false)?;
    let candidates = Candidates { sites, ..candidates };
    let subject = Subject::of_symbol(store, head, file, symbol, named, candidates)?;
    Ok((touched, Some(subject)))
}

/// `symbol` of `file` as the lines that hold its name are compared with it, read from the
/// tree that defines it.
fn named<'a>(
    file: &ChangedFile<'a>,
    symbol: &'a ChangedSymbol,
    trees: &mut Trees<'_>,
) -> Option<Named<'a>> {
    match symbol.change {
        SymbolChange::Removed { .. } => {
            Named::new(symbol, file.diff.old_path.as_deref()?, trees.before.as_mut()?)
        }
        _ => Named::new(symbol, file.path(), &mut trees.after),
    }
}

impl<'a> Subject<'a> {
    /// `symbol` of `file`, for which the index found `candidates`. `git grep` searches too for
    /// a constant or function when none of them may mean it, since the index knows only calls
    /// and types, unless its name is defined in too many places for a word to tell.
    fn of_symbol(
        store: &Store,
        head: &IndexedTree,
        file: &ChangedFile<'a>,
        symbol: &'a ChangedSymbol,
        named: Option<Named<'a>>,
        candidates: Candidates,
    ) -> Result<Self, IndexError> {
        let used_as_a_value = matches!(
            symbol.kind,
            DefinitionKind::Constant | DefinitionKind::Function | DefinitionKind::Method
        );
        let may_be_used = candidates.sites.iter().any(|site| site.meaning != Meaning::SeemsAnother);
        let definitions = if used_as_a_value && !may_be_used {
            let found =
                head.definitions_named(store, &symbol.name, MAX_DEFINITIONS_PER_NAME + 1)?;
            (found.len() <= MAX_DEFINITIONS_PER_NAME).then_some(found)
        } else {
            None
        };
        let search = match (definitions, &symbol.change) {
            (Some(found), _) => CallerSearch::Grep {
                definitions: found
                    .into_iter()
                    .map(|Located { path, item }| Located { path, item: item.lines })
                    .collect(),
                indexed: candidates,
            },
            (None, SymbolChange::Removed { .. }) => CallerSearch::IndexAfterRemoval(candidates),
            (None, _) => CallerSearch::Index(candidates),
        };
        Ok(Subject {
            name: &symbol.name,
            home: file.path(),
            named,
            defined_on: Some(changed_lines(symbol)),
            search,
        })
    }

    /// `function`, guessed in `file`.
    fn guessed(file: &ChangedFile<'a>, function: &GuessedFunction<'a>) -> Self {
        let own = file.diff.new_path.as_ref().zip(function.own_lines.as_ref());
        let definitions =
            own.map(|(path, lines)| Located { path: path.clone(), item: lines.clone() });
        Subject {
            name: function.name,
            home: file.path(),
            named: None,
            defined_on: function
                .own_lines
                .clone()
                .map(|lines| ChangedLines { side: Side::New, lines }),
            search: CallerSearch::Grep {
                definitions: definitions.into_iter().collect(),
                indexed: Candidates { sites: Vec::new(), cut: false },
            },
        }
    }

    /// The sites that may use it, best first.
    fn candidates(
        &self,
        store: &Store,
        head: &IndexedTree,
        reader: &mut SiteReader<'_>,
        grepped: &HashMap<&str, WordMatches<'_>>,
    ) -> Result<Candidates, IndexError> {
        let mut candidates = match &self.search {
            CallerSearch::Index(found) | CallerSearch::IndexAfterRemoval(found) => found.clone(),
            CallerSearch::Grep { definitions, indexed } => {
                let Candidates { mut sites, cut } = grepped_candidates(grepped, self, definitions);
                let known: HashSet<(&str, u32)> =
                    indexed.sites.iter().map(|site| (site.path.as_str(), site.line)).collect();
                sites.retain(|site| !known.contains(&(site.path.as_str(), site.line)));
                let mut sites =
                    uses::judged(store, head, reader, self.named.as_ref(), sites, true)?;
                sites.extend(indexed.sites.iter().cloned());
                Candidates { sites, cut: cut || indexed.cut }
            }
        };
        let folder = folder_of(self.home);
        candidates.sites.sort_by(|a, b| site_rank(a, folder).cmp(&site_rank(b, folder)));
        Ok(candidates)
    }

    /// Its callers among `candidates`, read from the new tree. `diff` is the whole change.
    fn callers(
        &self,
        candidates: &Candidates,
        diff: &[FileDiff],
        reader: &mut SiteReader<'_>,
    ) -> Callers {
        let SitesRead { sites, others } = reader.call_sites(&candidates.sites, diff);
        Callers {
            name: self.name.to_owned(),
            home: self.home.to_owned(),
            defined_on: self.defined_on.clone(),
            found: match self.search {
                CallerSearch::Index(_) => FoundBy::Index,
                CallerSearch::IndexAfterRemoval(_) => FoundBy::IndexAfterRemoval,
                CallerSearch::Grep { .. } => FoundBy::Grep,
            },
            sites,
            others,
            cut: candidates.cut,
        }
    }
}

/// The sites that may use a symbol, each once, and whether the search stopped short of
/// all of them.
#[derive(Clone)]
struct Candidates {
    sites: Vec<Site>,
    cut: bool,
}

fn indexed_candidates(
    store: &Store,
    head: &IndexedTree,
    file: &ChangedFile<'_>,
    symbol: &ChangedSymbol,
) -> Result<Candidates, IndexError> {
    let found = head.references_to(store, &symbol.name, CANDIDATE_POOL + 1)?;
    let cut = found.len() > CANDIDATE_POOL;
    let own_path = match symbol.change {
        SymbolChange::Removed { .. } => None,
        _ => file.diff.new_path.as_deref(),
    };
    let sites = found
        .into_iter()
        .filter(|found| {
            own_path != Some(found.path.as_str()) || !symbol.lines.contains(&found.item.line)
        })
        .map(|Located { path, item }| Site {
            path,
            line: item.line,
            call: item.kind == ReferenceKind::Call,
            meaning: Meaning::Unknown,
        })
        .collect();
    Ok(Candidates { sites, cut })
}

/// Searches the new tree once for the name of every one of `subjects` that `git grep` is to
/// find. Empty when there are none, or when git failed, which is added to `left_out`.
fn grep_names<'s>(
    request: &Request<'_>,
    subjects: &[Subject<'s>],
    time_limit: Duration,
    left_out: &mut Vec<LeftOut>,
) -> HashMap<&'s str, WordMatches<'s>> {
    let mut names: Vec<&'s str> = subjects
        .iter()
        .filter(|subject| matches!(subject.search, CallerSearch::Grep { .. }))
        .map(|subject| subject.name)
        .collect();
    names.sort_unstable();
    names.dedup();
    if names.is_empty() {
        return HashMap::new();
    }
    match request.repo.grep_words(request.head, &names, CANDIDATE_POOL, time_limit) {
        Ok(mut search) => {
            if search.stopped {
                left_out.push(LeftOut::GrepStopped);
            }
            for found in &mut search.words {
                found.lines.retain(|line| !request.excluded.contains_key(line.path.as_str()));
            }
            search.words.into_iter().map(|found| (found.word, found)).collect()
        }
        Err(error) => {
            left_out.push(LeftOut::Grep(error));
            HashMap::new()
        }
    }
}

/// The lines that hold the name of `subject`, outside `definitions`.
fn grepped_candidates(
    grepped: &HashMap<&str, WordMatches<'_>>,
    subject: &Subject<'_>,
    definitions: &[Located<RangeInclusive<u32>>],
) -> Candidates {
    let Some(found) = grepped.get(subject.name) else {
        return Candidates { sites: Vec::new(), cut: false };
    };
    let defines = |path: &str, line: u32| {
        definitions.iter().any(|found| found.path == path && found.item.contains(&line))
    };
    let sites = found
        .lines
        .iter()
        .filter(|found| !defines(&found.path, found.line))
        .map(|found| Site {
            path: found.path.clone(),
            line: found.line,
            call: false,
            meaning: Meaning::Unknown,
        })
        .collect();
    Candidates { sites, cut: found.cut }
}

fn site_rank<'s>(site: &'s Site, folder: &str) -> impl Ord + use<'s> {
    (
        site.meaning,
        !is_program(&site.path),
        is_test_path(&site.path),
        folder_of(&site.path) != folder,
        !site.call,
        &site.path,
        site.line,
    )
}

fn folder_of(path: &str) -> &str {
    path.rsplit_once('/').map_or("", |(folder, _)| folder)
}

/// Where a definition is, from the changed file's point of view; nearer is better.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Nearness {
    SameFile,
    SameFolder,
    Elsewhere,
}

impl Nearness {
    fn of(definition: &str, changed: &str) -> Nearness {
        if definition == changed {
            Nearness::SameFile
        } else if folder_of(definition) == folder_of(changed) {
            Nearness::SameFolder
        } else {
            Nearness::Elsewhere
        }
    }
}

/// The definitions of what the lines `file` adds use, or `None` when it adds none or its
/// new side is not indexed.
fn definitions(
    store: &Store,
    head: &IndexedTree,
    file: &ChangedFile<'_>,
    changed_names: &HashSet<&str>,
    reader: &mut SiteReader<'_>,
) -> Result<Option<FileDefinitions>, IndexError> {
    let (Some(path), Found::Symbols(_)) = (file.diff.new_path.as_deref(), &file.found) else {
        return Ok(None);
    };
    let added: BTreeSet<u32> = file
        .diff
        .hunks
        .iter()
        .flat_map(|hunk| &hunk.lines)
        .filter(|line| line.kind == LineKind::Added)
        .filter_map(|line| line.new_no)
        .collect();
    let (Some(&first), Some(&last)) = (added.first(), added.last()) else { return Ok(None) };
    let mut used: Vec<(String, Vec<u32>)> = Vec::new();
    let mut at_name: HashMap<String, usize> = HashMap::new();
    for reference in head.references_in(store, path, first..=last)? {
        if !added.contains(&reference.line) {
            continue;
        }
        let at = *at_name.entry(reference.name.clone()).or_insert(used.len());
        if at == used.len() {
            used.push((reference.name, Vec::new()));
        }
        used[at].1.push(reference.line);
    }
    let (mut unchanged, mut not_looked_up) = (0, 0);
    used.retain(|(name, _)| {
        if changed_names.contains(name.as_str()) {
            return true;
        }
        unchanged += 1;
        not_looked_up += usize::from(unchanged > MAX_NAMES_PER_FILE);
        unchanged <= MAX_NAMES_PER_FILE
    });
    if not_looked_up > 0 {
        reader.left_out.push(LeftOut::Names { path: path.to_owned(), count: not_looked_up });
    }

    let mut names = Vec::new();
    for (name, used_on) in used {
        let found = head.definitions_named(store, &name, MAX_DEFINITIONS_PER_NAME + 1)?;
        let defined = if found.len() > MAX_DEFINITIONS_PER_NAME {
            Defined::InTooManyPlaces
        } else {
            let nearest = found.iter().map(|found| Nearness::of(&found.path, path)).min();
            let Some(nearest) = nearest else { continue };
            Defined::At(
                found
                    .into_iter()
                    .filter(|found| Nearness::of(&found.path, path) == nearest)
                    .map(|Located { path, item: Definition { lines, signature, .. } }| {
                        let short = lines.clone().count() <= MAX_LINES_SHOWN_WHOLE;
                        let whole = short.then(|| reader.lines(&path, &lines)).flatten();
                        FoundDefinition { nearness: nearest, path, lines, signature, whole }
                    })
                    .collect(),
            )
        };
        names.push(UsedName { name, used_on, defined });
    }
    let all_ambiguous = names.iter().all(|used| matches!(used.defined, Defined::InTooManyPlaces));
    if all_ambiguous && !names.is_empty() {
        reader.left_out.push(LeftOut::Ambiguous { path: path.to_owned(), count: names.len() });
    }
    Ok(Some(FileDefinitions { path: path.to_owned(), names }))
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::Path;
    use std::process::Command;

    use tempfile::TempDir;

    use super::*;
    use crate::context::item::{Item, Tier};
    use crate::git::CommitId;

    const T0: Timestamp = Timestamp::from_millis(1_700_000_000_000);
    /// Longer than any test needs, so a loaded machine cannot leave a file out of the index
    /// or stop `git grep`.
    const LONG_ENOUGH: TimeLimits =
        TimeLimits { index_file: Duration::from_secs(600), grep: Duration::from_secs(600) };

    fn run_git(dir: &Path, args: &[&str]) -> String {
        let output = Command::new("git")
            .args(args)
            .current_dir(dir)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_AUTHOR_NAME", "Ada Author")
            .env("GIT_AUTHOR_EMAIL", "ada@example.com")
            .env("GIT_COMMITTER_NAME", "Cy Committer")
            .env("GIT_COMMITTER_EMAIL", "cy@example.com")
            .output()
            .expect("git runs");
        assert!(output.status.success(), "git failed: {}", String::from_utf8_lossy(&output.stderr));
        String::from_utf8(output.stdout).expect("utf-8 output").trim_end().to_owned()
    }

    fn commit(dir: &Path, files: &[(&str, Option<&str>)]) -> String {
        for (path, contents) in files {
            let path = dir.join(path);
            match contents {
                Some(contents) => {
                    fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
                    fs::write(path, contents).expect("write file");
                }
                None => fs::remove_file(path).expect("remove file"),
            }
        }
        run_git(dir, &["add", "-A"]);
        run_git(dir, &["commit", "-q", "--allow-empty", "-m", "Commit"]);
        run_git(dir, &["rev-parse", "HEAD"])
    }

    /// Commits `before`, then commits `after` on top, where `None` deletes a file, and
    /// gathers the code context of the second commit, reviewed in one call.
    fn gathered(before: &[(&str, &str)], after: &[(&str, Option<&str>)]) -> Reviewed {
        let dir = TempDir::new().expect("temp dir");
        run_git(dir.path(), &["init", "-q", "-b", "main"]);
        let before: Vec<_> =
            before.iter().map(|(path, contents)| (*path, Some(*contents))).collect();
        let base = commit(dir.path(), &before);
        let head = commit(dir.path(), after);
        let repo = Repo::discover(dir.path()).expect("discover");
        let head_id: CommitId = head.parse().expect("commit id");
        let changed = crate::context::changed_files(&repo, &crate::queue::Target::Commit(head_id))
            .expect("changed files");
        let files = changed.reviewed;
        let tree = repo.files(&head).expect("files");
        let paths = tree.files.iter().map(|file| file.path.as_str());
        let excluded = changed.exclusions.excluded(&repo, paths).expect("excluded files");
        let mut store = Store::open_in_memory().expect("store");
        let mut head_index = index::update_within(
            &mut store,
            &repo,
            &head,
            T0,
            LONG_ENOUGH.index_file,
            &mut index::Budget::for_review(),
        )
        .expect("index");
        head_index.retain_paths(|path| !excluded.contains_key(path));
        let request = Request {
            repo: &repo,
            base: Some(&base),
            head: &head,
            head_index: &head_index,
            excluded: &excluded,
            files: &files,
            now: T0,
        };
        let code =
            gather_within(&mut store, &request, LONG_ENOUGH, &mut index::Budget::for_review());
        Reviewed::in_one_call(code, files)
    }

    /// The code context of a change, and the items a review of it in one call reads.
    struct Reviewed {
        files: Vec<FileDiff>,
        items: Vec<Item>,
        code: CodeContext,
    }

    impl Reviewed {
        fn in_one_call(mut code: CodeContext, files: Vec<FileDiff>) -> Reviewed {
            code.left_out.extend(code.items.definitions_past_cap(&[&files]));
            Reviewed { items: code.items.about(&files, &files), files, code }
        }
    }

    /// A function using more names than the index keeps for one file, so that a file holding
    /// it is too large to index while its diff, under 1 MiB, is still shown as text.
    fn too_many_uses() -> String {
        let calls = (0..25_001).map(|n| format!("u{n}(); ")).collect::<Vec<_>>().concat();
        format!("fn padding() {{ {calls}}}\n")
    }

    fn shown(context: &Reviewed, source: Source) -> Vec<(&str, &str)> {
        of_source(&context.items, source)
    }

    fn of_source(items: &[Item], source: Source) -> Vec<(&str, &str)> {
        items
            .iter()
            .filter(|item| item.source() == source)
            .map(|item| (item.title(), item.text()))
            .collect()
    }

    fn left_out(context: &Reviewed) -> Vec<String> {
        context.code.left_out.iter().map(ToString::to_string).collect()
    }

    const TILL_BEFORE: &str = "\
pub struct Till {
    total: u32,
}

impl Till {
    pub fn add(&mut self, amount: u32) {
        self.total += amount;
    }
}

pub fn refund(amount: u32) -> u32 {
    amount
}

mod inner {
    pub fn helper() -> u32 {
        1
    }
}

fn unused() {}
";

    const TILL_AFTER: &str = "\
pub struct Till {
    total: u32,
}

impl Till {
    pub fn add(&mut self, amount: u32) {
        self.total += amount * 2;
    }
}

pub fn refund(amount: u32, fee: u32) -> u32 {
    amount - fee
}

mod inner {
    pub fn helper() -> u32 {
        2
    }
}

pub fn fresh() {}
";

    const PAY_WITH_TESTS: &str = "\
pub fn pay(amount: u32) -> u32 {
    amount
}

#[cfg(test)]
mod tests {
    fn sample() -> u32 {
        1
    }

    #[test]
    fn pays() {
        assert_eq!(super::pay(sample()), 1);
    }
}
";

    const HELPERS: &str = "pub fn fixture() -> u32 {\n    1\n}\n";

    #[test]
    fn test_code_is_listed_as_changed_but_has_no_callers() {
        let context = gathered(
            &[
                ("src/pay.rs", PAY_WITH_TESTS),
                ("tests/helpers.rs", HELPERS),
                ("tests/other.rs", "fn uses() -> u32 {\n    helpers::fixture()\n}\n"),
            ],
            &[
                ("src/pay.rs", Some(&PAY_WITH_TESTS.replace("        1\n", "        2\n"))),
                ("tests/helpers.rs", Some(&HELPERS.replace("    1", "    2"))),
            ],
        );

        let changed: Vec<&str> =
            shown(&context, Source::ChangedSymbols).into_iter().map(|(title, _)| title).collect();
        assert_eq!(
            changed,
            ["Symbols changed in src/pay.rs", "Symbols changed in tests/helpers.rs"]
        );
        assert!(shown(&context, Source::ChangedSymbols)[0].1.contains("function sample"));
        assert_eq!(shown(&context, Source::Callers), []);
        assert_eq!(context.code.names_outside_tests("src/pay.rs"), [] as [String; 0]);
        assert_eq!(context.code.names_outside_tests("tests/helpers.rs"), [] as [String; 0]);
    }

    #[test]
    fn changed_symbols_are_the_innermost_definitions_added_modified_or_removed() {
        let context =
            gathered(&[("src/till.rs", TILL_BEFORE)], &[("src/till.rs", Some(TILL_AFTER))]);

        assert_eq!(
            shown(&context, Source::ChangedSymbols),
            [(
                "Symbols changed in src/till.rs",
                "\
method add, lines 6-8: modified
  pub fn add(&mut self, amount: u32)
function refund, lines 11-13: signature changed
  was: pub fn refund(amount: u32) -> u32
  now: pub fn refund(amount: u32, fee: u32) -> u32
function helper, lines 16-18: modified
  pub fn helper() -> u32
function fresh, line 21: added
  pub fn fresh()
function unused, line 21 before the change: removed
  fn unused()"
            )]
        );
        assert!(context.code.left_out.is_empty(), "{:?}", left_out(&context));
    }

    const TWO_NEWS_BEFORE: &str = "\
impl Cash {
    pub fn new() -> Self {
        Cash
    }
}

impl Card {
    pub fn new(number: u64) -> Self {
        Card { number }
    }
}
";

    const TWO_NEWS_AFTER: &str = "\
impl Cash {
    pub fn new() -> Self {
        Cash::default()
    }
}
";

    #[test]
    fn definitions_sharing_a_name_are_told_apart_by_where_they_are() {
        let context =
            gathered(&[("src/pay.rs", TWO_NEWS_BEFORE)], &[("src/pay.rs", Some(TWO_NEWS_AFTER))]);

        assert_eq!(
            shown(&context, Source::ChangedSymbols),
            [(
                "Symbols changed in src/pay.rs",
                "\
method new, lines 2-4: modified
  pub fn new() -> Self
method new, lines 8-10 before the change: removed
  pub fn new(number: u64) -> Self"
            )]
        );
    }

    const REFUND_BEFORE: &str = "\
pub fn refund(amount: u32) -> u32 {
    if amount > 100 {
        return refund(100);
    }
    amount
}
";

    const REFUND_AFTER: &str = "\
pub fn refund(amount: u32) -> u32 {
    if amount > 100 {
        return refund(100);
    }
    amount + 1
}
";

    const TILL: &str = "\
use super::refund::refund;

pub fn close() -> u32 {
    refund(2)
}
";

    #[test]
    fn callers_rank_non_tests_then_the_same_folder_and_the_extras_go_in_a_second_item() {
        let context = gathered(
            &[
                ("src/pay/refund.rs", REFUND_BEFORE),
                ("src/pay/till.rs", TILL),
                ("src/pay/tests/refund.rs", "fn checks() { refund(0); }\n"),
                ("src/api.rs", "fn api() { refund(3); }\n"),
                ("src/report.rs", "fn report() { refund(4); }\n"),
                ("src/web.rs", "fn web() { refund(5); }\n"),
                ("src/zoo.rs", "fn zoo() { refund(6); }\n"),
            ],
            &[("src/pay/refund.rs", Some(REFUND_AFTER))],
        );

        assert_eq!(
            shown(&context, Source::Callers),
            [
                (
                    "Callers of refund (src/pay/refund.rs)",
                    "\
Places that use the name refund, matched by name only, so some may mean another refund (1 more by name not shown):
src/pay/till.rs:4
1  \tuse super::refund::refund;
2  \t
3  \tpub fn close() -> u32 {
4  \t    refund(2)
5  \t}
src/api.rs:1
1  \tfn api() { refund(3); }
src/report.rs:1
1  \tfn report() { refund(4); }"
                ),
                (
                    "More callers of refund (src/pay/refund.rs)",
                    "\
More places that use the name refund:
src/web.rs:1
1  \tfn web() { refund(5); }
src/zoo.rs:1
1  \tfn zoo() { refund(6); }"
                ),
            ]
        );
        let tiers: Vec<_> = context
            .items
            .iter()
            .filter(|item| item.source() == Source::Callers)
            .map(Item::tier)
            .collect();
        assert_eq!(tiers, [Some(Tier::FirstCallers), Some(Tier::CallersBeyondFirst)]);
    }

    #[test]
    fn calls_rank_before_other_uses_and_a_removed_symbol_s_callers_are_still_found() {
        let context = gathered(
            &[
                ("src/money/fee.rs", "pub struct Fee(pub u32);\n\npub fn waive() {}\n"),
                ("src/a.rs", "pub fn charge(fee: Fee) {}\n"),
                ("src/b.rs", "pub fn make() { let _ = Fee(1); }\n"),
                ("src/c.rs", "pub fn forgive() { waive(); }\n"),
            ],
            &[("src/money/fee.rs", Some("pub struct Fee(pub u64);\n"))],
        );

        assert_eq!(
            shown(&context, Source::Callers),
            [
                (
                    "Callers of Fee (src/money/fee.rs)",
                    "\
Places that use the name Fee, matched by name only, so some may mean another Fee:
src/b.rs:1
1  \tpub fn make() { let _ = Fee(1); }
src/a.rs:1
1  \tpub fn charge(fee: Fee) {}"
                ),
                (
                    "Callers of waive (src/money/fee.rs)",
                    "\
Places that still use the name waive, which this change removes, matched by name only:
src/c.rs:1
1  \tpub fn forgive() { waive(); }"
                ),
            ]
        );
    }

    #[test]
    fn the_best_callers_are_kept_however_many_tests_use_the_name() {
        let test_uses = (0..201)
            .map(|n| format!("fn u{n}() {{ refund({n}); }}\n"))
            .collect::<Vec<_>>()
            .concat();
        let context = gathered(
            &[
                ("src/pay/refund.rs", REFUND_BEFORE),
                ("src/aaa/tests/uses.rs", test_uses.as_str()),
                ("src/pay/till.rs", TILL),
            ],
            &[("src/pay/refund.rs", Some(REFUND_AFTER))],
        );

        let callers = shown(&context, Source::Callers);
        let first_lines: Vec<_> = callers[0].1.lines().take(2).collect();
        assert_eq!(
            first_lines,
            [
                "Places that use the name refund, matched by name only, so some may mean another \
                 refund (197 more by name not shown):",
                "src/pay/till.rs:4",
            ]
        );
    }

    const LONE_REFUND_BEFORE: &str = "pub fn refund(amount: u32) -> u32 {\n    amount\n}\n";
    const LONE_REFUND_AFTER: &str = "pub fn refund(amount: u32) -> u32 {\n    amount + 1\n}\n";

    #[test]
    fn a_name_used_more_than_the_candidates_read_says_there_are_more() {
        let uses = (0..1005)
            .map(|n| format!("fn u{n}() {{ refund({n}); }}\n"))
            .collect::<Vec<_>>()
            .concat();
        let context = gathered(
            &[("src/pay/refund.rs", LONE_REFUND_BEFORE), ("src/uses.rs", uses.as_str())],
            &[("src/pay/refund.rs", Some(LONE_REFUND_AFTER))],
        );

        let callers = shown(&context, Source::Callers);
        assert_eq!(callers.len(), 1);
        assert_eq!(
            callers[0].1.lines().take(2).collect::<Vec<_>>(),
            [
                "Places that use the name refund, matched by name only, so some may mean another \
                 refund (996 or more by name not shown):",
                "src/uses.rs:1, 2, 3, 4, 5",
            ]
        );
    }

    #[test]
    fn call_sites_close_together_share_one_excerpt_and_count_once() {
        let uses =
            "fn a() {\n    refund(1);\n    refund(2);\n}\n\n\n\n\n\n\n\nfn b() { refund(3); }\n";
        let context = gathered(
            &[("src/pay/refund.rs", LONE_REFUND_BEFORE), ("src/uses.rs", uses)],
            &[("src/pay/refund.rs", Some(LONE_REFUND_AFTER))],
        );

        assert_eq!(
            shown(&context, Source::Callers),
            [(
                "Callers of refund (src/pay/refund.rs)",
                "\
Places that use the name refund, matched by name only, so some may mean another refund:
src/uses.rs:2, 3
1  \tfn a() {
2  \t    refund(1);
3  \t    refund(2);
4  \t}
5  \t
6  \t
src/uses.rs:12
 9  \t
10  \t
11  \t
12  \tfn b() { refund(3); }"
            )]
        );
    }

    #[test]
    fn a_changed_constant_and_a_function_passed_as_a_value_are_found_with_git_grep() {
        let context = gathered(
            &[
                ("limits.py", "PAGE_SIZE = 50\n"),
                (
                    "worker.py",
                    "from limits import (\n    PAGE_SIZE,\n)\n\n\n\n\ndef pages(rows):\n    return rows / PAGE_SIZE\n",
                ),
                ("handlers.py", "def handler(job):\n    return job.run()\n"),
                ("pool.py", "from handlers import handler\n\n\n\n\nPOOL.submit(handler, job)\n"),
            ],
            &[
                ("limits.py", Some("PAGE_SIZE = 500\n")),
                ("handlers.py", Some("def handler(job):\n    return job.start()\n")),
            ],
        );

        assert_eq!(
            shown(&context, Source::Callers),
            [
                (
                    "Callers of handler (handlers.py)",
                    "\
Lines that hold the word handler, found with git grep, so some may mean another handler:
pool.py:6
3  \t
4  \t
5  \t
6  \tPOOL.submit(handler, job)"
                ),
                (
                    "Callers of PAGE_SIZE (limits.py)",
                    "\
Lines that hold the word PAGE_SIZE, found with git grep, so some may mean another PAGE_SIZE:
worker.py:9
6  \t
7  \t
8  \tdef pages(rows):
9  \t    return rows / PAGE_SIZE"
                ),
            ]
        );
    }

    #[test]
    fn a_name_a_javascript_import_lists_on_its_own_line_is_no_use_of_it() {
        let context = gathered(
            &[
                ("src/invoice.js", "export function getInvoice(req) {\n  return 1;\n}\n"),
                (
                    "src/routes.js",
                    "import {\n  getInvoice,\n} from './invoice';\n\n\n\n\nrouter.get('/', getInvoice);\n",
                ),
            ],
            &[("src/invoice.js", Some("export function getInvoice(req) {\n  return 2;\n}\n"))],
        );

        assert_eq!(
            shown(&context, Source::Callers),
            [(
                "Callers of getInvoice (src/invoice.js)",
                "\
Lines that hold the word getInvoice, found with git grep, so some may mean another getInvoice:
src/routes.js:8
5  \t
6  \t
7  \t
8  \trouter.get('/', getInvoice);"
            )]
        );
    }

    #[test]
    fn a_function_without_calls_whose_name_is_defined_in_many_places_is_not_searched_for() {
        let paths: Vec<String> = (0..6).map(|n| format!("src/part{n}.rs")).collect();
        let mut before: Vec<(&str, &str)> =
            paths.iter().map(|path| (path.as_str(), "fn setup() -> u32 { 1 }\n")).collect();
        before.push(("src/words.rs", "const HELP: &str = \"setup\";\n"));

        let context = gathered(&before, &[("src/part0.rs", Some("fn setup() -> u32 { 2 }\n"))]);

        assert_eq!(shown(&context, Source::Callers), []);
    }

    /// Two functions far enough apart to change in a hunk each.
    fn two_functions(first: &str, second: &str) -> String {
        let between = "fn between() {}\n".repeat(20);
        format!("fn first() {{\n    {first}\n}}\n{between}fn second() {{\n    {second}\n}}\n")
    }

    #[test]
    fn a_call_reads_the_symbols_callers_and_definitions_of_its_own_piece_only() {
        let context = gathered(
            &[
                ("src/two.rs", &two_functions("", "")),
                ("src/uses.rs", "fn a() { first(); }\n\n\n\n\n\n\n\nfn b() { second(); }\n"),
                ("src/steps.rs", "pub fn walk() {}\n\npub fn run() {}\n"),
            ],
            &[("src/two.rs", Some(&two_functions("walk();", "run();")))],
        );
        let [file] = &context.files[..] else { panic!("one file") };
        assert_eq!(file.hunks.len(), 2);
        let read_with = |hunk: usize| {
            let piece = [FileDiff { hunks: vec![file.hunks[hunk].clone()], ..file.clone() }];
            context.code.items.about(&piece, &piece)
        };

        for (hunk, own, other, used, unused) in
            [(0, "first", "second", "walk", "run"), (1, "second", "first", "run", "walk")]
        {
            let items = read_with(hunk);

            let symbols = of_source(&items, Source::ChangedSymbols);
            assert!(symbols[0].1.contains(own) && !symbols[0].1.contains(other), "{symbols:?}");
            let callers = of_source(&items, Source::Callers);
            assert_eq!(callers.len(), 1, "{callers:?}");
            assert_eq!(callers[0].0, format!("Callers of {own} (src/two.rs)"));
            let definitions = of_source(&items, Source::Definitions);
            assert!(
                definitions[0].1.contains(used) && !definitions[0].1.contains(unused),
                "{definitions:?}"
            );
        }
    }

    #[test]
    fn a_definition_the_change_makes_is_left_out_only_of_the_call_whose_diff_shows_it() {
        let context = gathered(
            &[("src/two.rs", &two_functions("", ""))],
            &[("src/two.rs", Some(&two_functions("step();", "first();")))],
        );
        let [file] = &context.files[..] else { panic!("one file") };
        let second = [FileDiff { hunks: vec![file.hunks[1].clone()], ..file.clone() }];

        assert_eq!(shown(&context, Source::Definitions), []);
        assert_eq!(
            of_source(&context.code.items.about(&second, &second), Source::Definitions),
            [(
                "Definitions used in src/two.rs",
                "src/two.rs:1\n1  \tfn first() {\n2  \t    step();\n3  \t}"
            )]
        );
    }

    #[test]
    fn a_caller_is_left_out_only_of_the_call_whose_diff_shows_it() {
        let uses: Vec<String> = (0..6).map(|n| format!("src/use{n}.rs")).collect();
        let mut before =
            vec![("src/pay.rs", LONE_REFUND_BEFORE), ("src/a.rs", "fn a() { refund(1); }\n")];
        before.extend(uses.iter().map(|path| (path.as_str(), "fn u() { refund(2); }\n")));

        let context = gathered(
            &before,
            &[
                ("src/pay.rs", Some(LONE_REFUND_AFTER)),
                ("src/a.rs", Some("fn a() { refund(3); }\n")),
            ],
        );

        let paths = |items: &[Item]| {
            let callers = of_source(items, Source::Callers);
            let texts: Vec<&str> = callers.iter().flat_map(|(_, text)| text.lines()).collect();
            let first = texts[0].to_owned();
            let shown: Vec<String> = texts
                .into_iter()
                .filter(|line| line.starts_with("src/"))
                .map(str::to_owned)
                .collect();
            (first, shown)
        };
        let (first_line, sites) = paths(&context.items);
        assert!(first_line.contains("(1 more by name not shown)"), "{first_line}");
        assert_eq!(
            sites,
            ["src/use0.rs:1", "src/use1.rs:1", "src/use2.rs:1", "src/use3.rs:1", "src/use4.rs:1"]
        );
        let pay: Vec<FileDiff> =
            context.files.iter().filter(|file| file.path() == "src/pay.rs").cloned().collect();
        let (first_line, sites) = paths(&context.code.items.about(&pay, &pay));
        assert!(first_line.contains("(2 more by name not shown)"), "{first_line}");
        assert_eq!(
            sites,
            ["src/a.rs:1", "src/use0.rs:1", "src/use1.rs:1", "src/use2.rs:1", "src/use3.rs:1"]
        );
    }

    /// The places shown as callers of what a change to `home`, whose old and new contents are
    /// given, changes, when the repository also holds `others`.
    fn sites_used_in(home: &str, contents: [&str; 2], others: &[(&str, &str)]) -> Vec<String> {
        let mut before = vec![(home, contents[0])];
        before.extend(others);
        let context = gathered(&before, &[(home, Some(contents[1]))]);
        shown(&context, Source::Callers)
            .iter()
            .flat_map(|(_, text)| text.lines().skip(1))
            .filter(|line| !line.contains('\t'))
            .map(str::to_owned)
            .collect()
    }

    const SERVERS: [&str; 2] = [
        "impl Server {\n    pub fn new() -> Server {\n        Server(1)\n    }\n}\n",
        "impl Server {\n    pub fn new() -> Server {\n        Server(2)\n    }\n}\n",
    ];
    /// Uses of `new` that seem to mean another one than `Server::new`.
    const OTHER_NEWS: [(&str, &str); 5] = [
        ("src/b.rs", "fn b() { Limiter::new(); }\n"),
        ("src/d.rs", "use std::process::Command;\nfn d() { Command::new(); }\n"),
        ("src/i.rs", "fn i() { std::sync::Mutex::new(1); }\n"),
        ("src/j.rs", "impl Limiter {\n    fn twice() { Self::new(); }\n}\n"),
        ("src/k.rs", "use crate::server::Server as Http;\nfn k() { Http::new(); }\n"),
    ];

    #[test]
    fn a_rust_path_through_the_symbols_type_comes_first_and_one_through_another_is_counted() {
        let mut others = OTHER_NEWS.to_vec();
        others.extend([
            ("src/a.rs", "fn a() { <Server>::new(); }\n"),
            ("src/z.rs", "fn z() { Server::new(); }\n"),
        ]);
        let mut before = vec![("src/server.rs", SERVERS[0])];
        before.extend(&others);
        let context = gathered(&before, &[("src/server.rs", Some(SERVERS[1]))]);
        let callers = shown(&context, Source::Callers);

        assert_eq!(sites_used_in("src/server.rs", SERVERS, &others), ["src/z.rs:1", "src/a.rs:1"]);
        assert!(callers[0].1.contains("(5 more by name not shown)"), "{}", callers[0].1);
    }

    #[test]
    fn places_that_seem_to_mean_another_symbol_are_shown_when_there_is_no_better_one() {
        assert_eq!(
            sites_used_in("src/server.rs", SERVERS, &OTHER_NEWS),
            ["src/b.rs:1", "src/d.rs:2", "src/i.rs:1", "src/j.rs:2", "src/k.rs:2"]
        );
    }

    #[test]
    fn places_that_are_only_counted_are_reported_when_the_diff_shows_the_only_better_one() {
        let caller = "fn a(count: u32) {\n    Server::new();\n}\n";
        let changed = caller.replace("u32", "u64");
        let context = gathered(
            &[("src/server.rs", SERVERS[0]), ("src/a.rs", caller), OTHER_NEWS[0]],
            &[("src/server.rs", Some(SERVERS[1])), ("src/a.rs", Some(&changed))],
        );

        assert_eq!(
            shown(&context, Source::Callers),
            [(
                "Callers of new (src/server.rs)",
                "The name new is also found in 1 other place, not shown, which may mean another new."
            )]
        );
    }

    #[test]
    fn a_use_past_hundreds_of_another_symbols_is_still_found() {
        let calls = "fn b() { Limiter::new(); }\n".repeat(300);
        let sites = sites_used_in(
            "src/server.rs",
            SERVERS,
            &[("src/b.rs", &calls), ("src/z.rs", "fn z() { Server::new(); }\n")],
        );

        assert_eq!(sites, ["src/z.rs:1"]);
    }

    #[test]
    fn a_function_passed_as_a_value_is_found_when_the_index_knows_only_anothers_calls() {
        let sites = sites_used_in(
            "src/server.rs",
            SERVERS,
            &[
                ("src/b.rs", "fn b() { Limiter::new(); }\n"),
                ("src/c.rs", "fn c(v: Vec<u8>) { v.iter().map(Server::new); }\n"),
            ],
        );

        assert_eq!(sites, ["src/c.rs:1"]);
    }

    #[test]
    fn a_path_through_the_implemented_trait_may_mean_the_symbol() {
        let sites = sites_used_in(
            "src/server.rs",
            [
                "impl Default for Server {\n    fn default() -> Server {\n        Server(1)\n    }\n}\n",
                "impl Default for Server {\n    fn default() -> Server {\n        Server(2)\n    }\n}\n",
            ],
            &[
                ("src/a.rs", "fn a() -> Server { Default::default() }\n"),
                ("src/b.rs", "fn b() { String::default(); }\n"),
            ],
        );

        assert_eq!(sites, ["src/a.rs:1"]);
    }

    #[test]
    fn a_removed_method_is_told_from_another_types_by_the_block_it_was_in() {
        let sites = sites_used_in(
            "src/server.rs",
            [SERVERS[0], "impl Server {\n}\n"],
            &[
                ("src/a.rs", "fn a() { Server::new(); }\n"),
                ("src/b.rs", "fn b() { Limiter::new(); }\n"),
            ],
        );

        assert_eq!(sites, ["src/a.rs:1"]);
    }

    #[test]
    fn a_go_package_other_than_the_functions_own_comes_last() {
        let go = |import: &str, call: &str| {
            format!("package main\n\nimport {import}\n\nvar a = {call}\n")
        };
        let own = go("\"acme.dev/shop/limiter\"", "limiter.New()");
        let aliased = go("errs \"acme.dev/shop/limiter\"", "errs.New()");
        let errors = go("\"errors\"", "errors.New(\"b\")");
        let contents = [
            "package limiter\n\nfunc New() int {\n\treturn 1\n}\n",
            "package limiter\n\nfunc New() int {\n\treturn 2\n}\n",
        ];

        let sites = sites_used_in(
            "limiter/limiter.go",
            contents,
            &[("a.go", &aliased), ("b.go", &errors), ("c.go", &own)],
        );
        let only_errors = sites_used_in("limiter/limiter.go", contents, &[("b.go", &errors)]);

        assert_eq!(sites, ["c.go:5", "a.go:5"]);
        assert_eq!(only_errors, ["b.go:5"]);
    }

    #[test]
    fn a_module_of_another_package_and_a_javascript_global_come_last() {
        let codec = ["def loads(text):\n    return 1\n", "def loads(text):\n    return 2\n"];
        let python = sites_used_in(
            "shop/codec.py",
            codec,
            &[
                ("a.py", "import shop\n\nshop.loads(1)\n"),
                ("b.py", "import json\n\njson.loads(1)\n"),
                ("c.py", "from shop import codec\n\ncodec.loads(1)\n"),
            ],
        );
        let under_an_alias = sites_used_in(
            "shop/codec.py",
            codec,
            &[
                ("b.py", "codec.loads(1)\n"),
                (
                    "a.py",
                    "try:\n    import shop.codec as json\nexcept ImportError:\n    import json\n\n\
                 json.loads(1)\n",
                ),
            ],
        );
        let javascript = sites_used_in(
            "src/codec.js",
            [
                "export function parse(text) {\n  return 1;\n}\n",
                "export function parse(text) {\n  return 2;\n}\n",
            ],
            &[("a.js", "parse(1);\n"), ("b.ts", "JSON.parse(1);\n"), ("c.js", "codec.parse(1);\n")],
        );

        assert_eq!(python, ["c.py:3", "a.py:3"]);
        assert_eq!(under_an_alias, ["b.py:1", "a.py:6"]);
        assert_eq!(javascript, ["c.js:1", "a.js:1"]);
    }

    #[test]
    fn a_line_that_requires_or_renames_a_value_is_a_use() {
        let sites = sites_used_in(
            "auth.js",
            [
                "export function verify(req) {\n  return 1;\n}\n",
                "export function verify(req) {\n  return 2;\n}\n",
            ],
            &[
                ("a.js", "module.exports.handler = require('./auth').verify;\n"),
                ("b.js", "import { verify as check } from './auth';\ncheck(1);\n"),
                ("c.js", "const { verify } = require('./auth');\n"),
            ],
        );

        assert_eq!(sites, ["a.js:1", "b.js:1"]);
    }

    #[test]
    fn code_comes_before_text_and_vendored_files_are_left_out() {
        let sites = sites_used_in(
            "src/cfg.rs",
            ["pub const MAX_CONN: u32 = 5;\n", "pub const MAX_CONN: u32 = 6;\n"],
            &[
                ("A.md", "MAX_CONN\n"),
                ("vendor/x/use.rs", "fn f() { g(MAX_CONN) }\n"),
                ("zed/use.rs", "fn f() { g(MAX_CONN) }\n"),
            ],
        );

        assert_eq!(sites, ["zed/use.rs:1", "A.md:1"]);
    }

    const SHOP_BEFORE: &str = "\
class Shop
  def pay(amount)
    amount + 1
  end

  def refund(amount)
    amount - 1
  end
end
";

    const SHOP_AFTER: &str = "\
class Shop
  def pay(amount)
    amount + 1
  end

  def refund(amount)
    amount - 2
  end
end
";

    #[test]
    fn functions_in_files_the_index_does_not_read_are_found_with_git_grep() {
        let context = gathered(
            &[
                ("lib/shop.rb", SHOP_BEFORE),
                ("lib/order.rb", "Shop.new.refund(1)\n"),
                ("app/use.rb", "refund(2)\nrefund_all\n"),
                ("spec/shop_spec.rb", "it { refund(3) }\n"),
            ],
            &[("lib/shop.rb", Some(SHOP_AFTER))],
        );

        assert_eq!(shown(&context, Source::ChangedSymbols), []);
        assert_eq!(
            shown(&context, Source::Callers),
            [(
                "Callers of refund (lib/shop.rb)",
                "\
Lines that hold the word refund, found with git grep, so some may mean another refund:
lib/order.rb:1
1  \tShop.new.refund(1)
app/use.rb:1
1  \trefund(2)
2  \trefund_all
spec/shop_spec.rb:1
1  \tit { refund(3) }"
            )]
        );
        assert_eq!(shown(&context, Source::Definitions), []);
    }

    const CHECKOUT_BEFORE: &str = "\
fn helper(x: u32) -> u32 {
    x
}

pub fn checkout(total: u32) -> u32 {
    total
}
";

    const CHECKOUT_AFTER: &str = "\
fn helper(x: u32) -> u32 {
    x
}

pub fn checkout(total: u32) -> u32 {
    let fee = helper(total) + tax(total) + far(total) + discount(total);
    total + fee + new()
}
";

    #[test]
    fn definitions_of_what_new_lines_use_prefer_the_same_file_then_the_same_folder() {
        let mut before = vec![
            ("src/shop/checkout.rs", CHECKOUT_BEFORE),
            ("src/shop/tax.rs", "pub fn tax(x: u32) -> u32 { x }\n"),
            ("src/other/tax.rs", "pub fn tax(x: u32, rate: u32) -> u32 { x * rate }\n"),
            ("src/far/far.rs", "pub fn far(x: u32) -> u32 { x }\n"),
            ("src/shop/discount.rs", "pub fn discount(x: u32) -> u32 { x }\n"),
        ];
        let news: Vec<String> = (1..=6).map(|n| format!("src/new{n}.rs")).collect();
        before.extend(news.iter().map(|path| (path.as_str(), "pub fn new() -> u32 { 0 }\n")));

        let context = gathered(
            &before,
            &[
                ("src/shop/checkout.rs", Some(CHECKOUT_AFTER)),
                ("src/shop/discount.rs", Some("pub fn discount(x: u32) -> u32 { x / 2 }\n")),
            ],
        );

        assert_eq!(
            shown(&context, Source::Definitions),
            [(
                "Definitions used in src/shop/checkout.rs",
                "\
src/shop/checkout.rs:1
1  \tfn helper(x: u32) -> u32 {
2  \t    x
3  \t}
src/shop/tax.rs:1
1  \tpub fn tax(x: u32) -> u32 { x }
src/far/far.rs:1
1  \tpub fn far(x: u32) -> u32 { x }
Not shown, each defined in more than 5 places: new"
            )]
        );
        assert!(context.code.left_out.is_empty(), "{:?}", left_out(&context));
    }

    #[test]
    fn a_short_definition_is_shown_whole_and_a_long_one_by_its_signature_unless_the_diff_has_it() {
        let long = format!("pub fn audit() {{\n{}}}\n", "    step();\n".repeat(11));
        let context = gathered(
            &[
                ("src/log.rs", "pub fn error(fields: &Fields) {\n    print(fields.all());\n}\n"),
                ("src/fields.rs", "pub struct Fields {\n    pub card: String,\n}\n"),
                ("src/audit.rs", long.as_str()),
                ("src/pay.rs", "fn cap() -> u32 {\n    1\n}\npub fn pay() {}\n"),
            ],
            &[(
                "src/pay.rs",
                Some(
                    "fn cap() -> u32 {\n    1\n}\npub fn pay(fields: Fields) {\n    \
                     error(&fields);\n    audit();\n    cap();\n}\n",
                ),
            )],
        );

        assert_eq!(
            shown(&context, Source::Definitions),
            [(
                "Definitions used in src/pay.rs",
                "\
src/fields.rs:1
1  \tpub struct Fields {
2  \t    pub card: String,
3  \t}
src/log.rs:1
1  \tpub fn error(fields: &Fields) {
2  \t    print(fields.all());
3  \t}
src/audit.rs:1  pub fn audit()"
            )]
        );
    }

    #[test]
    fn definitions_past_the_first_ten_are_left_out_and_said_so() {
        let helpers =
            (0..12).map(|n| format!("fn h{n:02}() -> u32 {{ 0 }}\n")).collect::<Vec<_>>().concat();
        let calls: String = (0..12).map(|n| format!("h{n:02}()")).collect::<Vec<_>>().join(" + ");
        let before = format!("{helpers}\n\n\nfn total() -> u32 {{\n    0\n}}\n");
        let after = format!("{helpers}\n\n\nfn total() -> u32 {{\n    {calls}\n}}\n");

        let context =
            gathered(&[("src/sum.rs", before.as_str())], &[("src/sum.rs", Some(after.as_str()))]);

        let definitions = shown(&context, Source::Definitions);
        let lines: Vec<&str> = definitions[0].1.lines().collect();
        assert_eq!(lines.len(), 20);
        assert_eq!(lines[..2], ["src/sum.rs:1", "1  \tfn h00() -> u32 { 0 }"]);
        assert_eq!(lines[18..], ["src/sum.rs:10", "10  \tfn h09() -> u32 { 0 }"]);
        assert_eq!(
            left_out(&context),
            ["src/sum.rs: names its new lines use whose definitions are not shown, past the \
                 first 30 names or 10 definitions: 2 of them"]
        );
    }

    #[test]
    fn an_indexed_file_with_no_symbols_is_not_guessed_at() {
        let context = gathered(
            &[
                ("src/notes.rs", "/*\nprocess(order)\n    step one\n*/\n"),
                ("src/use.rs", "fn run() { process(1); }\n"),
            ],
            &[("src/notes.rs", Some("/*\nprocess(order)\n    step two\n*/\n"))],
        );

        assert!(context.items.is_empty(), "{:?}", context.items);
        assert!(context.code.left_out.is_empty(), "{:?}", left_out(&context));
    }

    #[test]
    fn a_file_too_large_to_index_falls_back_to_git_grep() {
        let padding = too_many_uses();
        let before = format!("{padding}fn refund(amount: u32) -> u32 {{\n    amount\n}}\n");
        let after = format!("{padding}fn refund(amount: u32) -> u32 {{\n    amount + 1\n}}\n");

        let context = gathered(
            &[("src/huge.rs", before.as_str()), ("src/use.rs", "fn run() { refund(1); }\n")],
            &[("src/huge.rs", Some(after.as_str()))],
        );

        assert_eq!(shown(&context, Source::ChangedSymbols), []);
        assert_eq!(
            shown(&context, Source::Callers),
            [(
                "Callers of refund (src/huge.rs)",
                "\
Lines that hold the word refund, found with git grep, so some may mean another refund:
src/use.rs:1
1  \tfn run() { refund(1); }"
            )]
        );
        assert_eq!(
            left_out(&context),
            ["src/huge.rs: it was too large or too slow to parse, so its changed symbols, the \
              definitions it uses and the tests that reference them are not shown"]
        );
    }

    #[test]
    fn files_and_symbols_past_their_caps_are_left_out_and_said_so() {
        let many_before =
            (0..21).map(|n| format!("fn f{n:02}() -> u32 {{ 1 }}\n")).collect::<Vec<_>>().concat();
        let many_after =
            (0..21).map(|n| format!("fn f{n:02}() -> u32 {{ 2 }}\n")).collect::<Vec<_>>().concat();
        let paths: Vec<String> = (0..50).map(|n| format!("src/g{n:02}.rs")).collect();
        let mut before = vec![("src/a_many.rs", many_before.as_str())];
        before.extend(paths.iter().map(|path| (path.as_str(), "fn g() -> u32 { 1 }\n")));
        let mut after = vec![("src/a_many.rs", Some(many_after.as_str()))];
        after.extend(paths.iter().map(|path| (path.as_str(), Some("fn g() -> u32 { 2 }\n"))));

        let context = gathered(&before, &after);

        let symbols = shown(&context, Source::ChangedSymbols);
        assert_eq!(symbols.len(), 50);
        assert_eq!(symbols[49].0, "Symbols changed in src/g48.rs");
        let many = symbols[0].1.lines().collect::<Vec<_>>();
        assert_eq!(
            many[36..],
            [
                "function f18, line 19: modified",
                "  fn f18() -> u32",
                "function f19, line 20: modified",
                "  fn f19() -> u32",
                "(1 more not shown)",
            ]
        );
        assert_eq!(
            left_out(&context),
            [
                "changed files past the first 50 have no symbols, callers or definitions: 1 of them",
                "src/a_many.rs: changed symbols past the first 20 are not listed, nor are their \
                 callers: 1 of them",
            ]
        );
    }

    #[test]
    fn names_signatures_paths_and_lines_from_the_repository_are_escaped() {
        let caller = "src/e\u{1b}[31m.rs";
        let context = gathered(
            &[
                ("src/banner.rs", "pub const BANNER: &str = \"hi\";\n\npub fn greet() {}\n"),
                (caller, "fn main() {\n    greet();\n    // \u{1b}]0;owned\u{7}\n}\n"),
            ],
            &[(
                "src/banner.rs",
                Some(
                    "pub const BANNER: &str = \"\u{1b}[2Jhi\";\n\npub fn greet() { let _ = 1; }\n",
                ),
            )],
        );

        assert_eq!(
            shown(&context, Source::ChangedSymbols),
            [(
                "Symbols changed in src/banner.rs",
                "\
constant BANNER, line 1: signature changed
  was: pub const BANNER: &str = \"hi\";
  now: pub const BANNER: &str = \"\\u{1b}[2Jhi\";
function greet, line 3: modified
  pub fn greet()"
            )]
        );
        assert_eq!(
            shown(&context, Source::Callers),
            [(
                "Callers of greet (src/banner.rs)",
                "\
Places that use the name greet, matched by name only, so some may mean another greet:
src/e\\u{1b}[31m.rs:2
1  \tfn main() {
2  \t    greet();
3  \t    // \\u{1b}]0;owned\\u{7}
4  \t}"
            )]
        );
    }

    const PAY_ONE: &str = "pub trait Pay {\n    fn pay(&self) -> u32;\n}\n";

    const PAY_TWO: &str = "\
pub trait Pay {
    fn pay(&self) -> u32;

    /// Gives it back.
    fn refund(&self) -> u32;
}
";

    #[test]
    fn a_method_added_to_a_trait_with_its_blank_line_and_doc_is_the_only_symbol() {
        let context = gathered(&[("src/pay.rs", PAY_ONE)], &[("src/pay.rs", Some(PAY_TWO))]);

        assert_eq!(
            shown(&context, Source::ChangedSymbols),
            [(
                "Symbols changed in src/pay.rs",
                "method refund, line 5: added\n  fn refund(&self) -> u32;"
            )]
        );
        assert_eq!(shown(&context, Source::Callers), []);
    }

    #[test]
    fn a_method_removed_from_a_trait_with_its_blank_line_and_doc_is_the_only_symbol() {
        let context = gathered(&[("src/pay.rs", PAY_TWO)], &[("src/pay.rs", Some(PAY_ONE))]);

        assert_eq!(
            shown(&context, Source::ChangedSymbols),
            [(
                "Symbols changed in src/pay.rs",
                "method refund, line 5 before the change: removed\n  fn refund(&self) -> u32;"
            )]
        );
        assert_eq!(shown(&context, Source::Callers), []);
    }

    #[test]
    fn a_changed_field_belongs_to_its_struct() {
        let context = gathered(
            &[("src/till.rs", "pub struct Till {\n    total: u32,\n}\n")],
            &[("src/till.rs", Some("pub struct Till {\n    total: u64,\n}\n"))],
        );

        assert_eq!(
            shown(&context, Source::ChangedSymbols),
            [(
                "Symbols changed in src/till.rs",
                "class Till, lines 1-3: modified\n  pub struct Till"
            )]
        );
    }

    #[test]
    fn a_changed_doc_comment_belongs_to_the_function_below_it() {
        let context = gathered(
            &[("src/pay.rs", "/// Pays.\npub fn pay() -> u32 {\n    1\n}\n")],
            &[("src/pay.rs", Some("/// Pays the till.\npub fn pay() -> u32 {\n    1\n}\n"))],
        );

        assert_eq!(
            shown(&context, Source::ChangedSymbols),
            [(
                "Symbols changed in src/pay.rs",
                "function pay, lines 2-4: modified\n  pub fn pay() -> u32"
            )]
        );
    }

    #[test]
    fn methods_of_the_same_name_pair_by_the_block_they_sit_in() {
        let context = gathered(
            &[(
                "src/pay.rs",
                "\
impl Cash {
    pub fn new() -> Self { Cash }
}

impl Card {
    pub fn new(number: u64) -> Self { Card { number } }
}
",
            )],
            &[(
                "src/pay.rs",
                Some(
                    "impl Card {\n    pub fn new(number: u64) -> Self { Card { number: number + 1 } }\n}\n",
                ),
            )],
        );

        assert_eq!(
            shown(&context, Source::ChangedSymbols),
            [(
                "Symbols changed in src/pay.rs",
                "\
method new, line 2: modified
  pub fn new(number: u64) -> Self
method new, line 2 before the change: removed
  pub fn new() -> Self"
            )]
        );
    }

    const SHOP_CALLING_BEFORE: &str = "\
def close(amount)
  refund(amount)
end

class Shop
  def refund(amount)
    amount - 1
  end
end
";

    const SHOP_CALLING_AFTER: &str = "\
def close(amount)
  refund(amount)
end

class Shop
  def refund(amount)
    amount - 2
  end
end
";

    #[test]
    fn a_caller_in_the_same_file_outside_the_diff_is_found_with_git_grep() {
        let context = gathered(
            &[("lib/shop.rb", SHOP_CALLING_BEFORE)],
            &[("lib/shop.rb", Some(SHOP_CALLING_AFTER))],
        );

        assert_eq!(
            shown(&context, Source::Callers),
            [(
                "Callers of refund (lib/shop.rb)",
                "\
Lines that hold the word refund, found with git grep, so some may mean another refund:
lib/shop.rb:2
1  \tdef close(amount)
2  \t  refund(amount)
3  \tend
4  \t
5  \tclass Shop"
            )]
        );
    }

    #[test]
    fn only_a_name_with_more_lines_than_its_share_says_there_are_more() {
        let many_pays = "pay(1)\n".repeat(1001);
        let context = gathered(
            &[
                ("lib/shop.rb", SHOP_BEFORE),
                ("lib/pays.rb", many_pays.as_str()),
                ("app/use.rb", "refund(2)\n\n\n\n\n\n\n\nrefund(3)\n"),
            ],
            &[("lib/shop.rb", Some(SHOP_BOTH_CHANGED))],
        );

        let first_lines: Vec<_> = shown(&context, Source::Callers)
            .iter()
            .map(|(title, text)| (*title, text.lines().next().unwrap_or_default()))
            .collect();
        assert_eq!(
            first_lines,
            [
                (
                    "Callers of pay (lib/shop.rb)",
                    "Lines that hold the word pay, found with git grep, so some may mean another \
                     pay (995 or more by name not shown):"
                ),
                (
                    "Callers of refund (lib/shop.rb)",
                    "Lines that hold the word refund, found with git grep, so some may mean \
                     another refund:"
                ),
            ]
        );
    }

    const SHOP_BOTH_CHANGED: &str = "\
class Shop
  def pay(amount)
    amount + 2
  end

  def refund(amount)
    amount - 2
  end
end
";

    #[test]
    fn functions_guessed_past_the_cap_are_left_out_without_naming_symbols() {
        let many = |result: &str| {
            (0..21)
                .map(|n| format!("def f{n:02}(x)\n  {result}\nend\n\n"))
                .collect::<Vec<_>>()
                .concat()
        };
        let before = many("x + 1");
        let after = many("x + 2");

        let context =
            gathered(&[("lib/many.rb", before.as_str())], &[("lib/many.rb", Some(&after))]);

        assert_eq!(
            left_out(&context),
            ["lib/many.rb: functions the change seems to touch past the first 20 have no \
              callers: 1 of them"]
        );
    }

    #[test]
    fn a_file_whose_names_are_all_ambiguous_says_why_it_has_no_definitions() {
        let mut before = vec![("src/pay.rs", "pub fn pay() -> u32 {\n    1\n}\n")];
        let fees: Vec<String> = (0..6).map(|n| format!("src/fee{n}.rs")).collect();
        before.extend(fees.iter().map(|path| (path.as_str(), "pub fn fee() -> u32 { 1 }\n")));

        let context =
            gathered(&before, &[("src/pay.rs", Some("pub fn pay() -> u32 {\n    fee()\n}\n"))]);

        assert_eq!(shown(&context, Source::Definitions), []);
        assert_eq!(
            left_out(&context),
            ["src/pay.rs: no definitions are shown, because each name its new lines use that the \
              repository defines is defined in more than 5 places: 1 of them"]
        );
    }

    #[test]
    fn a_definition_in_the_same_file_beats_one_in_the_same_folder() {
        let context = gathered(
            &[
                (
                    "src/pay/till.rs",
                    "fn fee() -> u32 {\n    1\n}\n\npub fn close() -> u32 {\n    0\n}\n",
                ),
                ("src/pay/fee.rs", "pub fn fee() -> u32 { 2 }\n"),
            ],
            &[(
                "src/pay/till.rs",
                Some("fn fee() -> u32 {\n    1\n}\n\npub fn close() -> u32 {\n    fee()\n}\n"),
            )],
        );

        assert_eq!(
            shown(&context, Source::Definitions),
            [(
                "Definitions used in src/pay/till.rs",
                "src/pay/till.rs:1\n1  \tfn fee() -> u32 {\n2  \t    1\n3  \t}"
            )]
        );
    }

    #[test]
    fn an_old_version_too_large_to_index_leaves_symbols_changed_not_added() {
        let before =
            format!("{}fn refund(amount: u32) -> u32 {{\n    amount\n}}\n", too_many_uses());

        let context = gathered(
            &[("src/huge.rs", before.as_str())],
            &[("src/huge.rs", Some("fn refund(amount: u32) -> u32 {\n    amount + 1\n}\n"))],
        );

        assert_eq!(
            shown(&context, Source::ChangedSymbols),
            [(
                "Symbols changed in src/huge.rs",
                "function refund, lines 1-3: changed\n  fn refund(amount: u32) -> u32"
            )]
        );
        assert_eq!(
            left_out(&context),
            ["src/huge.rs: its version before the change was not indexed, so its changed symbols \
              are not told added from modified, and removed ones are missing"]
        );
    }

    #[test]
    fn a_base_that_cannot_be_indexed_leaves_the_new_side_and_says_so() {
        let dir = TempDir::new().expect("temp dir");
        run_git(dir.path(), &["init", "-q", "-b", "main"]);
        commit(dir.path(), &[("src/pay.rs", Some(LONE_REFUND_BEFORE))]);
        let head = commit(dir.path(), &[("src/pay.rs", Some(LONE_REFUND_AFTER))]);
        let repo = Repo::discover(dir.path()).expect("discover");
        let head_id: CommitId = head.parse().expect("commit id");
        let changed = crate::context::changed_files(&repo, &crate::queue::Target::Commit(head_id))
            .expect("changed files");
        let files = changed.reviewed;
        let tree = repo.files(&head).expect("files");
        let paths = tree.files.iter().map(|file| file.path.as_str());
        let excluded = changed.exclusions.excluded(&repo, paths).expect("excluded files");
        let mut store = Store::open_in_memory().expect("store");
        let mut head_index = index::update_within(
            &mut store,
            &repo,
            &head,
            T0,
            LONG_ENOUGH.index_file,
            &mut index::Budget::for_review(),
        )
        .expect("index");
        head_index.retain_paths(|path| !excluded.contains_key(path));
        let missing = "0123456789012345678901234567890123456789";
        let request = Request {
            repo: &repo,
            base: Some(missing),
            head: &head,
            head_index: &head_index,
            excluded: &excluded,
            files: &files,
            now: T0,
        };

        let code =
            gather_within(&mut store, &request, LONG_ENOUGH, &mut index::Budget::for_review());
        let context = Reviewed::in_one_call(code, files.clone());

        assert_eq!(
            shown(&context, Source::ChangedSymbols),
            [(
                "Symbols changed in src/pay.rs",
                "function refund, lines 1-3: changed\n  pub fn refund(amount: u32) -> u32"
            )]
        );
        let left_out = left_out(&context);
        assert_eq!(left_out.len(), 1);
        assert!(
            left_out[0].starts_with(
                "the tree before the change could not be indexed, so changed symbols are not told \
                 added from modified, and removed ones are missing: "
            ),
            "{left_out:?}"
        );
    }

    #[test]
    fn paths_and_lines_found_with_git_grep_are_escaped() {
        let home = "lib/\u{1b}[2Jshop.rb";
        let context = gathered(
            &[(home, SHOP_BEFORE), ("app/\u{7}use.rb", "refund(\"\u{1b}[31m\")\n")],
            &[(home, Some(SHOP_AFTER))],
        );

        assert_eq!(
            shown(&context, Source::Callers),
            [(
                "Callers of refund (lib/\\u{1b}[2Jshop.rb)",
                "\
Lines that hold the word refund, found with git grep, so some may mean another refund:
app/\\u{7}use.rb:1
1  \trefund(\"\\u{1b}[31m\")"
            )]
        );
    }
}
