//! The code index: what each file defines, which names it uses and what it imports, parsed
//! with tree-sitter and stored per git blob, so equal content is parsed once whatever commit,
//! branch or repository it appears in. `docs/context.md` describes it and
//! `docs/data-model.md` its tables.

mod extract;
mod go;
mod javascript;
mod language;
mod python;
mod query;
mod rust;

use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};
use std::fmt;
use std::num::NonZero;
use std::ops::RangeInclusive;
use std::rc::Rc;
use std::sync::mpsc::{self, Receiver, SyncSender};
use std::sync::{Arc, Mutex};
use std::thread::{self, ScopedJoinHandle};
use std::time::{Duration, Instant};

use rusqlite::types::Value;
use rusqlite::vtab::array::Array;
use rusqlite::{OptionalExtension, Transaction, params};

use crate::git::{Blob, BlobError, BlobId, BlobReader, GitError, Repo, TreeFiles};
use crate::store::{Store, StoreError};
use crate::time::Timestamp;
use crate::{escape, number};

pub(crate) use extract::TIME_LIMIT;
use extract::{Deadline, Extraction, Extractor, MAX_FILE_BYTES};
pub(crate) use language::Language;

const MAX_THREADS: usize = 8;

/// One review parses for at most this long, over every tree it indexes, and the next goes on
/// from there, so a tree of many slow files holds up each review by this much at most.
pub(crate) const REVIEW_TIME: Duration = Duration::from_secs(30);

/// A file with more definitions, references and imports than this is recorded as too
/// large. Of 25,839 files measured in Go's own source, Python's standard library, 93 crates
/// and 10 npm packages, the most had 20,192, in generated Windows bindings; hand-written
/// files reached about 12,500.
const MAX_ROWS_PER_FILE: usize = 25_000;

/// One review stores at most this many rows, over every tree it indexes, and the next goes
/// on from there, so a tree of many dense files cannot fill the disk in one review. Go's own
/// source, 7,702 files, has 1.4 million.
const MAX_ROWS_PER_REVIEW: usize = 2_000_000;

/// Once the whole index holds this many rows, an update stores nothing new until pruning
/// frees some, so reviews of many repositories cannot fill the disk. A row takes about 61
/// bytes on disk, indexes included, in Go's source, Python's standard library and npm
/// packages, and 90 in 93 crates, so this is about 470 to 690 MiB: room for about five
/// trees the size of Go's, with 30 days of their changes.
const MAX_ROWS_IN_INDEX: usize = 8_000_000;

/// A write transaction ends after this many blobs or rows, whichever comes first, so
/// another process waiting for the database is kept well under a second, and well under its
/// five-second busy timeout. See `ROWS_PER_TRANSACTION` for the measurement. A single blob
/// is never split, so one file of many rows can make one transaction longer.
const BLOBS_PER_TRANSACTION: usize = 256;
const ROWS_PER_TRANSACTION: usize = 20_000;

const DAY_MS: i64 = 24 * 60 * 60 * 1000;

/// `used_at` is refreshed at most once a day, so indexing an unchanged tree writes nothing.
/// The call cache refreshes its rows on the same schedule.
pub(crate) const USE_RECORDED_EVERY_MS: i64 = DAY_MS;

/// How long a blob may go unused before [`prune`] deletes its index. The call cache keeps
/// its rows as long, and is pruned with the index.
pub(crate) const PRUNED_AFTER_UNUSED_MS: i64 = 30 * DAY_MS;

/// What a definition is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) enum DefinitionKind {
    /// A free function.
    Function,
    /// A function that belongs to a type or trait.
    Method,
    /// A class, or a type with fields or variants such as a struct, enum or union.
    Class,
    /// An interface or trait.
    Interface,
    /// A type alias.
    Type,
    /// A module.
    Module,
    /// A constant or static.
    Constant,
    /// A macro.
    Macro,
}

impl DefinitionKind {
    /// As stored in the database.
    #[must_use]
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            DefinitionKind::Function => "function",
            DefinitionKind::Method => "method",
            DefinitionKind::Class => "class",
            DefinitionKind::Interface => "interface",
            DefinitionKind::Type => "type",
            DefinitionKind::Module => "module",
            DefinitionKind::Constant => "constant",
            DefinitionKind::Macro => "macro",
        }
    }

    fn parse(text: &str) -> Option<DefinitionKind> {
        Some(match text {
            "function" => DefinitionKind::Function,
            "method" => DefinitionKind::Method,
            "class" => DefinitionKind::Class,
            "interface" => DefinitionKind::Interface,
            "type" => DefinitionKind::Type,
            "module" => DefinitionKind::Module,
            "constant" => DefinitionKind::Constant,
            "macro" => DefinitionKind::Macro,
            _ => return None,
        })
    }
}

/// How a name is used. Ordered by preference, when one line uses a name in several ways.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) enum ReferenceKind {
    /// Called, as a function, method or macro.
    Call,
    /// Used as a type.
    Type,
    /// Used some other way.
    Other,
}

impl ReferenceKind {
    /// As stored in the database.
    #[must_use]
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            ReferenceKind::Call => "call",
            ReferenceKind::Type => "type",
            ReferenceKind::Other => "other",
        }
    }

    fn parse(text: &str) -> Option<ReferenceKind> {
        Some(match text {
            "call" => ReferenceKind::Call,
            "type" => ReferenceKind::Type,
            "other" => ReferenceKind::Other,
            _ => return None,
        })
    }
}

/// A symbol a file defines. The name and signature come from the repository: escape them
/// before printing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Definition {
    /// At most 256 bytes.
    pub(crate) name: String,
    /// What it is.
    pub(crate) kind: DefinitionKind,
    /// The whole definition, 1-based and inclusive.
    pub(crate) lines: RangeInclusive<u32>,
    /// The declaration up to its body, with whitespace collapsed, at most 512 bytes.
    pub(crate) signature: String,
}

impl Definition {
    /// By first line, then outer definitions before those nested in them.
    fn reading_order(a: &Definition, b: &Definition) -> Ordering {
        a.lines
            .start()
            .cmp(b.lines.start())
            .then(b.lines.end().cmp(a.lines.end()))
            .then_with(|| a.name.cmp(&b.name))
            .then(a.kind.cmp(&b.kind))
    }
}

/// A use of a name. The name comes from the repository: escape it before printing.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct Reference {
    /// 1-based.
    pub(crate) line: u32,
    /// At most 256 bytes.
    pub(crate) name: String,
    /// How it is used.
    pub(crate) kind: ReferenceKind,
}

/// A module a file imports, as written. It comes from the repository: escape it before
/// printing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Import {
    /// As written, such as `crate::store::Store`; at most 256 bytes.
    pub(crate) module: String,
    /// 1-based.
    pub(crate) line: u32,
}

/// Something found in the file at `path`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Located<T> {
    /// Relative to the root of the tree.
    pub(crate) path: String,
    /// What was found there.
    pub(crate) item: T,
}

/// What [`update_within`] found and did. Counts other than `files` and `supported` are of distinct
/// blobs, because files with equal content share one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct IndexSummary {
    /// Regular files in the tree whose path is valid UTF-8.
    files: usize,
    /// Of those, the files in a language the index parses.
    supported: usize,
    /// Blobs indexed by this call.
    parsed: usize,
    /// Blobs already indexed by an earlier call or another process.
    reused: usize,
    /// Blobs recorded as too large to parse, over 1 MiB or with too many symbols.
    pub(crate) too_large: usize,
    /// Blobs recorded as too slow to parse: each passed the time limit in two updates.
    pub(crate) too_slow: usize,
    /// Blobs whose parsing passed the time limit in this update, about a second each. One
    /// that had not passed it before is tried again by the next update; one that had is
    /// recorded as too slow.
    pub(crate) timed_out: usize,
    /// The supported files whose blob the repository does not have, as in a partial clone,
    /// by path, in the order of the tree. They are left out.
    pub(crate) missing: Vec<String>,
    /// Whether the update stopped at a limit before parsing every blob it needed to.
    pub(crate) unfinished: Option<Unfinished>,
    /// How long the update took.
    elapsed: Duration,
}

/// An update that stopped before parsing every blob it needed to. The next update goes on
/// from there, because it reuses the blobs this one indexed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Unfinished {
    /// The limit it stopped at.
    limit: UpdateLimit,
    /// The blobs it left unparsed.
    pub(crate) left: usize,
}

/// A limit [`update_within`] stopped at.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum UpdateLimit {
    /// The time one review may parse for.
    Time,
    /// The rows one review may store.
    Rows,
    /// The rows the whole index may hold.
    IndexFull,
}

impl fmt::Display for Unfinished {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.left == 1 {
            write!(f, "1 file was not parsed, because ")?;
        } else {
            write!(f, "{} files were not parsed, because ", self.left)?;
        }
        match self.limit {
            UpdateLimit::Time => write!(
                f,
                "a review indexes for at most {} seconds; the next review goes on with them",
                REVIEW_TIME.as_secs()
            ),
            UpdateLimit::Rows => write!(
                f,
                "a review stores at most {} rows; the next review goes on with them",
                number::grouped(MAX_ROWS_PER_REVIEW as u64)
            ),
            UpdateLimit::IndexFull => write!(
                f,
                "the code index is full, at {} rows; the engine prunes files no review has read \
                 for 30 days when it starts and once a day, and \"What it costs\" in \
                 docs/context.md says how to clear the index",
                number::grouped(MAX_ROWS_IN_INDEX as u64)
            ),
        }
    }
}

/// How much one file may take, and how many rows the whole index may hold.
#[derive(Debug, Clone, Copy)]
struct Limits {
    file_time: Duration,
    file_rows: usize,
    index_rows: usize,
}

/// What the updates of one review may still spend: the time they may parse for and the rows
/// they may store. Each update spends from it, so a later update of the review gets what
/// the earlier ones left, and the first limit they stop at is kept to be reported once.
#[derive(Debug)]
pub(crate) struct Budget {
    time: Duration,
    rows: usize,
    unfinished: Option<Unfinished>,
}

impl Budget {
    /// What one review may spend: 30 seconds and 2 million rows.
    #[cfg(test)]
    pub(crate) fn for_review() -> Budget {
        Budget::lasting(REVIEW_TIME)
    }

    /// What one review may spend, parsing for at most `time`.
    pub(crate) fn lasting(time: Duration) -> Budget {
        Budget { time, rows: MAX_ROWS_PER_REVIEW, unfinished: None }
    }

    /// The first update of the review that stopped at a limit, and where.
    pub(crate) fn unfinished(&self) -> Option<Unfinished> {
        self.unfinished
    }

    fn spend(&mut self, time: Duration, rows: usize, unfinished: Option<Unfinished>) {
        self.time = self.time.saturating_sub(time);
        self.rows = self.rows.saturating_sub(rows);
        self.unfinished = self.unfinished.or(unfinished);
    }
}

/// One tree, indexed: answers questions about the code in it.
#[derive(Debug)]
pub(crate) struct IndexedTree {
    summary: IndexSummary,
    blob_of_path: HashMap<String, i64>,
    paths_of_blob: HashMap<i64, Vec<String>>,
    /// The keys of `paths_of_blob`, as one query parameter.
    blob_ids: Array,
    /// The files that ran out of time for the first time, which `blob_of_path` lacks.
    out_of_time: HashSet<String>,
}

/// Why the code index could not be updated or queried.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub(crate) enum IndexError {
    /// Git failed to list the tree or read a file.
    #[error(transparent)]
    Git(#[from] GitError),

    /// The database failed.
    #[error(transparent)]
    Store(#[from] StoreError),

    /// A language's built-in parser or queries could not be loaded.
    #[error(
        "Archer's rules for parsing {language} could not be loaded ({detail}); this is a bug \
         in Archer, please report it"
    )]
    Grammar {
        /// The language.
        language: &'static str,
        /// What tree-sitter reported.
        detail: String,
    },

    /// A row of the index holds a value this version of Archer cannot read.
    #[error(
        "the code index holds {detail}; it was written by a newer version of Archer or edited \
         by hand, so upgrade Archer"
    )]
    InvalidRow {
        /// What was wrong, with any text from the row escaped.
        detail: String,
    },

    /// A thread that reads or parses files stopped unexpectedly.
    #[error(
        "a thread indexing code stopped unexpectedly; this is a bug in Archer, please report it"
    )]
    ThreadPanicked,
}

/// `indexed_blobs.outcome`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Outcome {
    Indexed,
    TooLarge,
    /// Out of time once: the next update tries again.
    TimedOut,
    /// Out of time twice: not tried again.
    TooSlow,
}

impl Outcome {
    fn as_str(self) -> &'static str {
        match self {
            Outcome::Indexed => "indexed",
            Outcome::TooLarge => "too_large",
            Outcome::TimedOut => "timed_out",
            Outcome::TooSlow => "too_slow",
        }
    }

    fn parse(text: &str) -> Result<Outcome, IndexError> {
        match text {
            "indexed" => Ok(Outcome::Indexed),
            "too_large" => Ok(Outcome::TooLarge),
            "timed_out" => Ok(Outcome::TimedOut),
            "too_slow" => Ok(Outcome::TooSlow),
            other => Err(IndexError::InvalidRow {
                detail: format!("an unknown outcome `{}`", escape::for_display(other)),
            }),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct BlobKey {
    oid: BlobId,
    language: Language,
}

/// A row of `indexed_blobs`.
struct Stored {
    id: i64,
    outcome: Outcome,
}

/// [`update_within`] with the time and rows of one review.
#[cfg(test)]
pub(crate) fn update(
    store: &mut Store,
    repo: &Repo,
    tree: &str,
    now: Timestamp,
) -> Result<IndexedTree, IndexError> {
    update_within(store, repo, tree, now, TIME_LIMIT, &mut Budget::for_review())
}

/// Makes sure every supported file in `tree` is indexed, and returns the tree's index.
/// `tree` is any revision that names a tree, such as a commit id or a tree id.
///
/// Only blobs not indexed yet, or indexed by older rules, are read and parsed, giving up on a
/// file once parsing and querying it has taken `time_limit`, spending from `budget`, and only
/// while the whole index has room. Another process
/// may index the same tree at the same time; both succeed and each blob is stored once.
///
/// # Errors
///
/// [`IndexError::Git`] when the tree cannot be listed or its files read,
/// [`IndexError::Store`] when the database fails, or another [`IndexError`] on a bug.
pub(crate) fn update_within(
    store: &mut Store,
    repo: &Repo,
    tree: &str,
    now: Timestamp,
    time_limit: Duration,
    budget: &mut Budget,
) -> Result<IndexedTree, IndexError> {
    update_listed(store, repo, &repo.files(tree)?, now, time_limit, budget)
}

/// [`update_within`], for a tree already listed.
pub(crate) fn update_listed(
    store: &mut Store,
    repo: &Repo,
    listing: &TreeFiles,
    now: Timestamp,
    time_limit: Duration,
    budget: &mut Budget,
) -> Result<IndexedTree, IndexError> {
    let limits = Limits {
        file_time: time_limit,
        file_rows: MAX_ROWS_PER_FILE,
        index_rows: MAX_ROWS_IN_INDEX,
    };
    update_limited(store, repo, listing, now, limits, budget)
}

/// [`update_listed`], within `limits`.
fn update_limited(
    store: &mut Store,
    repo: &Repo,
    listing: &TreeFiles,
    now: Timestamp,
    limits: Limits,
    budget: &mut Budget,
) -> Result<IndexedTree, IndexError> {
    let started = Instant::now();
    let files_in_tree = listing.files.len();
    let files: Vec<(String, BlobKey)> = listing
        .files
        .iter()
        .filter_map(|file| {
            let language = Language::of_path(&file.path)?;
            Some((file.path.clone(), BlobKey { oid: file.oid.clone(), language }))
        })
        .collect();
    let mut seen = HashSet::new();
    let keys: Vec<&BlobKey> =
        files.iter().map(|(_, key)| key).filter(|k| seen.insert(*k)).collect();

    let mut stored = HashMap::new();
    let mut needed = Vec::new();
    let mut unused_lately = Vec::new();
    let recorded_since =
        Timestamp::from_millis(now.as_millis().saturating_sub(USE_RECORDED_EVERY_MS));
    for (key, found) in keys.iter().zip(look_up(store, &keys)?) {
        match found {
            Some(row)
                if row.indexer_version >= i64::from(key.language.grammar().indexer_version)
                    && row.stored.outcome != Outcome::TimedOut =>
            {
                if row.used_at < recorded_since {
                    unused_lately.push(((*key).clone(), row.stored));
                } else {
                    stored.insert((*key).clone(), row.stored);
                }
            }
            _ => needed.push((*key).clone()),
        }
    }
    let refreshed = record_use(store, unused_lately, now)?;
    stored.extend(refreshed.still_indexed);
    needed.extend(refreshed.vanished);
    let reused = stored.len();
    let parsed = parse_and_store(store, repo, &needed, now, limits, budget)?;
    stored.extend(parsed.stored);

    let recorded = |outcome| stored.values().filter(|row| row.outcome == outcome).count();
    let summary = IndexSummary {
        files: files_in_tree,
        supported: files.len(),
        parsed: parsed.parsed,
        reused,
        too_large: recorded(Outcome::TooLarge),
        too_slow: recorded(Outcome::TooSlow),
        timed_out: parsed.timed_out.len(),
        missing: files
            .iter()
            .filter(|(_, key)| parsed.missing.contains(key))
            .map(|(path, _)| path.clone())
            .collect(),
        unfinished: parsed.unfinished,
        elapsed: started.elapsed(),
    };
    let mut blob_of_path = HashMap::new();
    let mut paths_of_blob: HashMap<i64, Vec<String>> = HashMap::new();
    let mut out_of_time = HashSet::new();
    for (path, key) in files {
        if let Some(row) = stored.get(&key) {
            blob_of_path.insert(path.clone(), row.id);
            paths_of_blob.entry(row.id).or_default().push(path);
        } else if parsed.timed_out.contains(&key) {
            out_of_time.insert(path);
        }
    }
    let blob_ids = Rc::new(paths_of_blob.keys().copied().map(Value::from).collect());
    Ok(IndexedTree { summary, blob_of_path, paths_of_blob, blob_ids, out_of_time })
}

/// Deletes the index of every blob no tree has used for 30 days, and returns how many
/// blobs it deleted.
///
/// The window is fixed, and much longer than the day between refreshes of `used_at`, so a
/// blob that an [`IndexedTree`] in use points to is never deleted under it.
///
/// # Errors
///
/// [`IndexError::Store`] when the database fails.
pub(crate) fn prune(store: &mut Store, now: Timestamp) -> Result<usize, IndexError> {
    let unused_since = now.as_millis().saturating_sub(PRUNED_AFTER_UNUSED_MS);
    Ok(store.write(|tx| {
        Ok(tx.execute("DELETE FROM indexed_blobs WHERE used_at < ?1", [unused_since])?)
    })?)
}

struct Found {
    stored: Stored,
    indexer_version: i64,
    used_at: Timestamp,
}

fn look_up(store: &Store, keys: &[&BlobKey]) -> Result<Vec<Option<Found>>, IndexError> {
    let rows = store.read(|conn| {
        let mut statement = conn.prepare_cached(
            "SELECT id, outcome, indexer_version, used_at FROM indexed_blobs
             WHERE oid = ?1 AND language = ?2",
        )?;
        let mut rows = Vec::with_capacity(keys.len());
        for key in keys {
            let row = statement
                .query_row(params![key.oid.as_str(), key.language.as_str()], |row| {
                    Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?, row.get(2)?, row.get(3)?))
                })
                .optional()?;
            rows.push(row);
        }
        Ok(rows)
    })?;
    rows.into_iter()
        .map(|row| {
            row.map(|(id, outcome, indexer_version, used_at)| {
                Ok(Found {
                    stored: Stored { id, outcome: Outcome::parse(&outcome)? },
                    indexer_version,
                    used_at: Timestamp::from_millis(used_at),
                })
            })
            .transpose()
        })
        .collect()
}

/// What [`record_use`] found.
#[derive(Default)]
struct Refreshed {
    still_indexed: Vec<(BlobKey, Stored)>,
    /// Pruned since they were looked up.
    vanished: Vec<BlobKey>,
}

/// Sets `used_at` on blobs last used more than a day ago. A blob that was pruned since it
/// was looked up, even if its id now names another blob, comes back as vanished.
fn record_use(
    store: &mut Store,
    blobs: Vec<(BlobKey, Stored)>,
    now: Timestamp,
) -> Result<Refreshed, IndexError> {
    if blobs.is_empty() {
        return Ok(Refreshed::default());
    }
    let refreshed = store.write(|tx| {
        let mut statement = tx.prepare_cached(
            "UPDATE indexed_blobs SET used_at = ?1 WHERE id = ?2 AND oid = ?3 AND language = ?4",
        )?;
        let mut refreshed = Vec::with_capacity(blobs.len());
        for (key, row) in &blobs {
            let changed = statement.execute(params![
                now.as_millis(),
                row.id,
                key.oid.as_str(),
                key.language.as_str()
            ])?;
            refreshed.push(changed == 1);
        }
        Ok(refreshed)
    })?;
    let (kept, vanished): (Vec<_>, Vec<_>) =
        blobs.into_iter().zip(refreshed).partition(|(_, refreshed)| *refreshed);
    Ok(Refreshed {
        still_indexed: kept.into_iter().map(|(blob, _)| blob).collect(),
        vanished: vanished.into_iter().map(|((key, _), _)| key).collect(),
    })
}

/// How far [`parse_and_store`] got.
#[derive(Default)]
struct Progress {
    /// Every blob recorded, except those that ran out of time for the first time.
    stored: HashMap<BlobKey, Stored>,
    parsed: usize,
    timed_out: HashSet<BlobKey>,
    /// Read and found missing from the repository.
    missing: HashSet<BlobKey>,
    unfinished: Option<Unfinished>,
}

/// Reads `needed` on one thread, parses on a few, and writes from this one, until the time
/// in `budget` passes, or its rows or the room left in the index are stored, and spends
/// what it used from `budget`.
fn parse_and_store(
    store: &mut Store,
    repo: &Repo,
    needed: &[BlobKey],
    now: Timestamp,
    limits: Limits,
    budget: &mut Budget,
) -> Result<Progress, IndexError> {
    if needed.is_empty() {
        return Ok(Progress::default());
    }
    let started = Instant::now();
    let room = limits.index_rows.saturating_sub(rows_in_index(store)?);
    let (max_rows, out_of_rows) = if room <= budget.rows {
        (room, UpdateLimit::IndexFull)
    } else {
        (budget.rows, UpdateLimit::Rows)
    };
    let nothing_left = if max_rows == 0 {
        Some(out_of_rows)
    } else {
        budget.time.is_zero().then_some(UpdateLimit::Time)
    };
    if let Some(limit) = nothing_left {
        let unfinished = Some(Unfinished { limit, left: needed.len() });
        budget.spend(started.elapsed(), 0, unfinished);
        return Ok(Progress { unfinished, ..Progress::default() });
    }
    let deadline = Deadline::after(budget.time);
    let reader = repo.blobs()?;
    let threads =
        thread::available_parallelism().map_or(1, NonZero::get).min(MAX_THREADS).min(needed.len());
    let (written, missing) = thread::scope(|scope| {
        let (blobs_tx, blobs_rx) = mpsc::sync_channel(threads * 2);
        let (results_tx, results_rx) = mpsc::sync_channel(threads * 2);
        // Shared so that it closes, and stops the reader, when the last parser stops.
        let blobs_rx = Arc::new(Mutex::new(blobs_rx));
        let reading = scope.spawn(move || read_blobs(reader, needed, &blobs_tx, deadline));
        let parsing: Vec<_> = (0..threads)
            .map(|_| {
                let blobs = Arc::clone(&blobs_rx);
                let results = results_tx.clone();
                scope.spawn(move || parse_blobs(&blobs, &results, limits, deadline))
            })
            .collect();
        drop((blobs_rx, results_tx));

        let written = store_results(store, &results_rx, now, max_rows);
        drop(results_rx);
        let missing = joined(reading);
        let parsed: Result<Vec<()>, _> = parsing.into_iter().map(joined).collect();
        let written = written?;
        parsed?;
        Ok::<_, IndexError>((written, missing?))
    })?;
    let left =
        needed.len().saturating_sub(missing.len() + written.parsed + written.timed_out.len());
    let limit = if written.out_of_rows { out_of_rows } else { UpdateLimit::Time };
    let unfinished = (left > 0).then_some(Unfinished { limit, left });
    budget.spend(started.elapsed(), written.symbol_rows, unfinished);
    Ok(Progress {
        stored: written.stored,
        parsed: written.parsed,
        timed_out: written.timed_out,
        missing,
        unfinished,
    })
}

/// The definitions, references and imports the whole index holds, summed over its blobs
/// through `indexed_blobs_by_row_count` instead of counted.
fn rows_in_index(store: &Store) -> Result<usize, IndexError> {
    let rows: i64 = store.read(|conn| {
        Ok(conn.query_row("SELECT coalesce(sum(row_count), 0) FROM indexed_blobs", [], |row| {
            row.get(0)
        })?)
    })?;
    Ok(usize::try_from(rows).unwrap_or(usize::MAX))
}

fn joined<T>(handle: ScopedJoinHandle<'_, Result<T, IndexError>>) -> Result<T, IndexError> {
    handle.join().map_err(|_| IndexError::ThreadPanicked)?
}

/// Reads the blobs of `needed` in turn until `deadline` passes, and returns those the
/// repository does not have.
fn read_blobs(
    mut reader: BlobReader,
    needed: &[BlobKey],
    blobs: &SyncSender<(BlobKey, Blob)>,
    deadline: Deadline,
) -> Result<HashSet<BlobKey>, IndexError> {
    let mut missing = HashSet::new();
    for key in needed {
        if deadline.passed() {
            break;
        }
        let blob = match reader.read(&key.oid, MAX_FILE_BYTES) {
            Ok(blob) => blob,
            Err(BlobError::NotFound { .. }) => {
                missing.insert(key.clone());
                continue;
            }
            Err(BlobError::Git(error)) => return Err(error.into()),
        };
        if blobs.send((key.clone(), blob)).is_err() {
            break;
        }
    }
    Ok(missing)
}

/// Parses blobs as they come, and passes on what each holds. Once `deadline` has passed, the
/// blobs still coming are left for the next update.
fn parse_blobs(
    blobs: &Mutex<Receiver<(BlobKey, Blob)>>,
    results: &SyncSender<(BlobKey, Extraction)>,
    limits: Limits,
    deadline: Deadline,
) -> Result<(), IndexError> {
    let mut extractor = Extractor::new();
    loop {
        // A poisoned lock means another parser panicked; joining it reports that.
        let Ok(next) = blobs.lock().map(|blobs| blobs.recv()) else { return Ok(()) };
        let Ok((key, blob)) = next else { return Ok(()) };
        if deadline.passed() {
            continue;
        }
        let extraction = match blob {
            Blob::TooLarge { .. } => Extraction::TooLarge,
            Blob::Content(source) => {
                match extractor.extract(key.language, &source, limits.file_time)? {
                    Extraction::Indexed(symbols) if symbols.rows() > limits.file_rows => {
                        Extraction::TooLarge
                    }
                    extraction => extraction,
                }
            }
        };
        if results.send((key, extraction)).is_err() {
            return Ok(());
        }
    }
}

/// What [`store_results`] did.
#[derive(Default)]
struct Written {
    stored: HashMap<BlobKey, Stored>,
    /// Results recorded that did not run out of time.
    parsed: usize,
    /// Results recorded that ran out of time.
    timed_out: HashSet<BlobKey>,
    /// Definitions, references and imports of the blobs recorded.
    symbol_rows: usize,
    /// Whether it stopped before storing a blob whose rows would pass the most it may store.
    out_of_rows: bool,
}

/// Writes results as they come, in transactions cut by blobs and by rows, until a blob's
/// rows would take the update past `max_rows`.
fn store_results(
    store: &mut Store,
    results: &Receiver<(BlobKey, Extraction)>,
    now: Timestamp,
    max_rows: usize,
) -> Result<Written, IndexError> {
    let mut written = Written::default();
    let mut batch = Vec::with_capacity(BLOBS_PER_TRANSACTION);
    let mut batch_rows = 0;
    loop {
        let mut next = results.recv().ok();
        if let Some((_, Extraction::Indexed(symbols))) = &next
            && written.symbol_rows + symbols.rows() > max_rows
        {
            written.out_of_rows = true;
            next = None;
        }
        let done = next.is_none();
        if let Some((key, extraction)) = next {
            match &extraction {
                Extraction::Indexed(symbols) => {
                    written.symbol_rows += symbols.rows();
                    batch_rows += symbols.rows() + 1;
                    written.parsed += 1;
                }
                Extraction::TooLarge => {
                    batch_rows += 1;
                    written.parsed += 1;
                }
                Extraction::TimedOut => {
                    batch_rows += 1;
                    written.timed_out.insert(key.clone());
                }
            }
            batch.push((key, extraction));
        }
        if batch.len() >= BLOBS_PER_TRANSACTION
            || batch_rows >= ROWS_PER_TRANSACTION
            || (done && !batch.is_empty())
        {
            let rows = store.write(|tx| {
                batch
                    .iter()
                    .map(|(key, extraction)| Ok(store_blob(tx, key, extraction, now)?))
                    .collect::<Result<Vec<_>, StoreError>>()
            })?;
            for ((key, _), (id, outcome)) in batch.drain(..).zip(rows) {
                let outcome = Outcome::parse(&outcome)?;
                if outcome != Outcome::TimedOut {
                    written.stored.insert(key, Stored { id, outcome });
                }
            }
            batch_rows = 0;
        }
        if done {
            return Ok(written);
        }
    }
}

/// Records what parsing one blob found, and returns the id and outcome of its row. A row
/// from older rules is replaced, and its old rows go with it, and so is a row of a blob that
/// ran out of time once, unless it runs out of time again, which makes it too slow. Any
/// other row another process wrote meanwhile is kept as it is.
fn store_blob(
    tx: &Transaction<'_>,
    key: &BlobKey,
    extraction: &Extraction,
    now: Timestamp,
) -> rusqlite::Result<(i64, String)> {
    let (oid, language) = (key.oid.as_str(), key.language.as_str());
    let indexer_version = key.language.grammar().indexer_version;
    tx.prepare_cached(
        "DELETE FROM indexed_blobs WHERE oid = ?1 AND language = ?2 AND indexer_version < ?3",
    )?
    .execute(params![oid, language, indexer_version])?;
    let (outcome, symbols) = match extraction {
        Extraction::Indexed(symbols) => (Outcome::Indexed, Some(symbols)),
        Extraction::TooLarge => (Outcome::TooLarge, None),
        Extraction::TimedOut => {
            let recorded = tx
                .prepare_cached(
                    "INSERT INTO indexed_blobs (oid, language, indexer_version, outcome, used_at)
                     VALUES (?1, ?2, ?3, ?4, ?5)
                     ON CONFLICT (oid, language) DO UPDATE
                         SET outcome = ?6, used_at = excluded.used_at
                         WHERE outcome = ?4 AND indexer_version = excluded.indexer_version
                     RETURNING id, outcome",
                )?
                .query_row(
                    params![
                        oid,
                        language,
                        indexer_version,
                        Outcome::TimedOut.as_str(),
                        now.as_millis(),
                        Outcome::TooSlow.as_str(),
                    ],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )
                .optional()?;
            return recorded.map_or_else(|| recorded_row(tx, oid, language), Ok);
        }
    };
    tx.prepare_cached(
        "DELETE FROM indexed_blobs
         WHERE oid = ?1 AND language = ?2 AND indexer_version = ?3 AND outcome = ?4",
    )?
    .execute(params![oid, language, indexer_version, Outcome::TimedOut.as_str()])?;
    let row_count = symbols.map_or(0, |symbols| i64::try_from(symbols.rows()).unwrap_or(i64::MAX));
    let inserted = tx
        .prepare_cached(
            "INSERT INTO indexed_blobs (oid, language, indexer_version, outcome, used_at, row_count)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)
             ON CONFLICT (oid, language) DO NOTHING
             RETURNING id",
        )?
        .query_row(
            params![oid, language, indexer_version, outcome.as_str(), now.as_millis(), row_count],
            |row| row.get(0),
        )
        .optional()?;
    let Some(id) = inserted else { return recorded_row(tx, oid, language) };
    if let Some(symbols) = symbols {
        let mut statement = tx.prepare_cached(
            "INSERT INTO definitions (blob_id, name, kind, line_start, line_end, signature)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        )?;
        for definition in &symbols.definitions {
            statement.execute(params![
                id,
                definition.name,
                definition.kind.as_str(),
                definition.lines.start(),
                definition.lines.end(),
                definition.signature,
            ])?;
        }
        let mut statement = tx.prepare_cached(
            "INSERT INTO symbol_references (name, blob_id, line, kind) VALUES (?1, ?2, ?3, ?4)",
        )?;
        for reference in &symbols.references {
            statement.execute(params![
                reference.name,
                id,
                reference.line,
                reference.kind.as_str()
            ])?;
        }
        let mut statement =
            tx.prepare_cached("INSERT INTO imports (blob_id, module, line) VALUES (?1, ?2, ?3)")?;
        for import in &symbols.imports {
            statement.execute(params![id, import.module, import.line])?;
        }
    }
    Ok((id, outcome.as_str().to_owned()))
}

/// The id and outcome of the row another process wrote for a blob.
fn recorded_row(
    tx: &Transaction<'_>,
    oid: &str,
    language: &str,
) -> rusqlite::Result<(i64, String)> {
    tx.prepare_cached("SELECT id, outcome FROM indexed_blobs WHERE oid = ?1 AND language = ?2")?
        .query_row(params![oid, language], |row| Ok((row.get(0)?, row.get(1)?)))
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::Path;
    use std::process::Command;

    use tempfile::TempDir;

    use super::*;

    const T0: Timestamp = Timestamp::from_millis(1_700_000_000_000);
    const HOUR_MS: i64 = 60 * 60 * 1000;
    const LIMIT: usize = 100;
    /// Longer than any file here needs, so a loaded machine cannot time a file out.
    const LONG_ENOUGH: Duration = Duration::from_secs(600);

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

    fn new_repo() -> (TempDir, Repo) {
        let dir = TempDir::new().expect("temp dir");
        run_git(dir.path(), &["init", "-q", "-b", "main"]);
        let repo = Repo::discover(dir.path()).expect("discover");
        (dir, repo)
    }

    fn write(dir: &Path, path: &str, contents: impl AsRef<[u8]>) {
        let path = dir.join(path);
        fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
        fs::write(path, contents).expect("write file");
    }

    fn commit_all(dir: &Path) -> String {
        run_git(dir, &["add", "-A"]);
        run_git(dir, &["commit", "-q", "-m", "Commit"]);
        run_git(dir, &["rev-parse", "HEAD"])
    }

    fn count(store: &Store, table: &str) -> i64 {
        store
            .read(|conn| {
                Ok(conn.query_row(&format!("SELECT count(*) FROM {table}"), [], |row| row.get(0))?)
            })
            .expect("count")
    }

    fn used_at(store: &Store) -> Vec<i64> {
        store
            .read(|conn| {
                let mut statement =
                    conn.prepare("SELECT used_at FROM indexed_blobs ORDER BY id")?;
                Ok(statement.query_map([], |row| row.get(0))?.collect::<rusqlite::Result<_>>()?)
            })
            .expect("used_at")
    }

    fn located<T>(path: &str, item: T) -> Located<T> {
        Located { path: path.to_owned(), item }
    }

    fn function(name: &str, lines: RangeInclusive<u32>, signature: &str) -> Definition {
        Definition {
            name: name.to_owned(),
            kind: DefinitionKind::Function,
            lines,
            signature: signature.to_owned(),
        }
    }

    fn call(line: u32, name: &str) -> Reference {
        Reference { line, name: name.to_owned(), kind: ReferenceKind::Call }
    }

    const LIB: &str = "\
mod refund;
use crate::refund::refund;

pub fn pay(amount: u32) -> u32 {
    refund(amount)
}
";

    const REFUND: &str = "\
pub fn refund(amount: u32) -> u32 {
    amount
}
";

    const MAIN: &str = "\
fn main() {
    shop::pay(1);
    shop::refund(2);
}
";

    /// `src/lib.rs`, `src/refund.rs`, `src/main.rs`, a copy of `src/refund.rs` and a README.
    fn shop() -> (TempDir, Repo, String) {
        let (dir, repo) = new_repo();
        write(dir.path(), "src/lib.rs", LIB);
        write(dir.path(), "src/refund.rs", REFUND);
        write(dir.path(), "src/main.rs", MAIN);
        write(dir.path(), "vendor/refund.rs", REFUND);
        write(dir.path(), "README.md", "# Shop\n");
        let commit = commit_all(dir.path());
        (dir, repo, commit)
    }

    #[test]
    fn the_first_update_parses_every_supported_blob_once() {
        let (_dir, repo, commit) = shop();
        let mut store = Store::open_in_memory().expect("store");

        let indexed =
            update_within(&mut store, &repo, &commit, T0, LONG_ENOUGH, &mut Budget::for_review())
                .expect("update");

        let summary = indexed.summary();
        assert_eq!(
            *summary,
            IndexSummary {
                files: 5,
                supported: 4,
                parsed: 3,
                reused: 0,
                too_large: 0,
                too_slow: 0,
                timed_out: 0,
                missing: Vec::new(),
                unfinished: None,
                elapsed: summary.elapsed,
            }
        );
        assert_eq!(count(&store, "indexed_blobs"), 3);
    }

    #[test]
    fn an_unchanged_tree_parses_nothing_the_second_time() {
        let (_dir, repo, commit) = shop();
        let mut store = Store::open_in_memory().expect("store");
        update_within(&mut store, &repo, &commit, T0, LONG_ENOUGH, &mut Budget::for_review())
            .expect("first update");
        let definitions = count(&store, "definitions");

        let indexed =
            update_within(&mut store, &repo, &commit, T0, LONG_ENOUGH, &mut Budget::for_review())
                .expect("second update");

        assert_eq!((indexed.summary().parsed, indexed.summary().reused), (0, 3));
        assert_eq!(count(&store, "definitions"), definitions);
    }

    #[test]
    fn a_commit_changing_one_file_parses_only_that_file() {
        let (dir, repo, first) = shop();
        let mut store = Store::open_in_memory().expect("store");
        update_within(&mut store, &repo, &first, T0, LONG_ENOUGH, &mut Budget::for_review())
            .expect("first update");
        write(dir.path(), "src/main.rs", "fn main() {}\n");
        let second = commit_all(dir.path());

        let indexed =
            update_within(&mut store, &repo, &second, T0, LONG_ENOUGH, &mut Budget::for_review())
                .expect("second update");

        assert_eq!((indexed.summary().parsed, indexed.summary().reused), (1, 2));
        assert_eq!(indexed.references_to(&store, "pay", LIMIT).expect("query"), []);
    }

    #[test]
    fn a_renamed_but_unchanged_file_parses_nothing() {
        let (dir, repo, first) = shop();
        let mut store = Store::open_in_memory().expect("store");
        update_within(&mut store, &repo, &first, T0, LONG_ENOUGH, &mut Budget::for_review())
            .expect("first update");
        run_git(dir.path(), &["mv", "src/main.rs", "src/bin.rs"]);
        let second = commit_all(dir.path());

        let indexed =
            update_within(&mut store, &repo, &second, T0, LONG_ENOUGH, &mut Budget::for_review())
                .expect("second update");

        assert_eq!((indexed.summary().parsed, indexed.summary().reused), (0, 3));
        assert_eq!(
            indexed.definitions_named(&store, "main", LIMIT).expect("query"),
            [located("src/bin.rs", function("main", 1..=4, "fn main()"))]
        );
    }

    #[test]
    fn blobs_indexed_by_older_rules_are_replaced_with_new_rows_and_then_reused() {
        let (_dir, repo, commit) = shop();
        let mut store = Store::open_in_memory().expect("store");
        update_within(&mut store, &repo, &commit, T0, LONG_ENOUGH, &mut Budget::for_review())
            .expect("first update");
        let (definitions, references, imports) = (
            count(&store, "definitions"),
            count(&store, "symbol_references"),
            count(&store, "imports"),
        );
        store
            .write(|tx| Ok(tx.execute_batch("UPDATE indexed_blobs SET indexer_version = 0;")?))
            .expect("age the rows");

        let upgraded =
            update_within(&mut store, &repo, &commit, T0, LONG_ENOUGH, &mut Budget::for_review())
                .expect("update after the upgrade");
        let after =
            update_within(&mut store, &repo, &commit, T0, LONG_ENOUGH, &mut Budget::for_review())
                .expect("update after that");

        assert_eq!((upgraded.summary().parsed, upgraded.summary().reused), (3, 0));
        assert_eq!((after.summary().parsed, after.summary().reused), (0, 3));
        let current = Language::Rust.grammar().indexer_version;
        assert_eq!(count(&store, &format!("indexed_blobs WHERE indexer_version = {current}")), 3);
        assert_eq!(count(&store, "indexed_blobs"), 3);
        for rows in ["definitions", "symbol_references", "imports"] {
            let orphans = format!("{rows} WHERE blob_id NOT IN (SELECT id FROM indexed_blobs)");
            assert_eq!(count(&store, &orphans), 0, "{rows} of replaced blobs remain");
        }
        assert_eq!(count(&store, "definitions"), definitions);
        assert_eq!(count(&store, "symbol_references"), references);
        assert_eq!(count(&store, "imports"), imports);
    }

    #[test]
    fn blobs_indexed_by_newer_rules_are_kept() {
        let (_dir, repo, commit) = shop();
        let mut store = Store::open_in_memory().expect("store");
        update_within(&mut store, &repo, &commit, T0, LONG_ENOUGH, &mut Budget::for_review())
            .expect("first update");
        store
            .write(|tx| Ok(tx.execute("UPDATE indexed_blobs SET indexer_version = 1000", [])?))
            .expect("raise the rows");

        let indexed =
            update_within(&mut store, &repo, &commit, T0, LONG_ENOUGH, &mut Budget::for_review())
                .expect("second update");

        assert_eq!((indexed.summary().parsed, indexed.summary().reused), (0, 3));
    }

    #[test]
    fn use_is_recorded_at_most_once_a_day() {
        let (_dir, repo, commit) = shop();
        let mut store = Store::open_in_memory().expect("store");
        let an_hour_later = Timestamp::from_millis(T0.as_millis() + HOUR_MS);
        let a_day_later = Timestamp::from_millis(T0.as_millis() + 25 * HOUR_MS);

        update_within(&mut store, &repo, &commit, T0, LONG_ENOUGH, &mut Budget::for_review())
            .expect("first update");
        update_within(
            &mut store,
            &repo,
            &commit,
            an_hour_later,
            LONG_ENOUGH,
            &mut Budget::for_review(),
        )
        .expect("update an hour later");
        let after_an_hour = used_at(&store);
        update_within(
            &mut store,
            &repo,
            &commit,
            a_day_later,
            LONG_ENOUGH,
            &mut Budget::for_review(),
        )
        .expect("update a day later");
        let after_a_day = used_at(&store);

        assert_eq!(after_an_hour, [T0.as_millis(); 3]);
        assert_eq!(after_a_day, [a_day_later.as_millis(); 3]);
    }

    #[test]
    fn prune_deletes_blobs_unused_for_30_days_with_their_rows() {
        let (dir, repo, first) = shop();
        let mut store = Store::open_in_memory().expect("store");
        update_within(&mut store, &repo, &first, T0, LONG_ENOUGH, &mut Budget::for_review())
            .expect("first update");
        write(dir.path(), "src/main.rs", "fn main() { other(); }\n");
        let second = commit_all(dir.path());
        let day_29 = Timestamp::from_millis(T0.as_millis() + 29 * DAY_MS);
        let day_31 = Timestamp::from_millis(T0.as_millis() + 31 * DAY_MS);
        let indexed = update_within(
            &mut store,
            &repo,
            &second,
            day_29,
            LONG_ENOUGH,
            &mut Budget::for_review(),
        )
        .expect("second update");

        let on_day_29 = prune(&mut store, day_29).expect("prune");
        let on_day_31 = prune(&mut store, day_31).expect("prune");

        assert_eq!((on_day_29, on_day_31), (0, 1));
        assert_eq!(count(&store, "indexed_blobs"), 3);
        assert_eq!(count(&store, "symbol_references WHERE name = 'pay'"), 0);
        assert_eq!(
            indexed.references_to(&store, "other", LIMIT).expect("query"),
            [located("src/main.rs", call(1, "other"))]
        );
    }

    #[test]
    fn a_blob_pruned_after_it_was_looked_up_is_indexed_again_even_if_its_id_was_reused() {
        let (_dir, repo, commit) = shop();
        let mut store = Store::open_in_memory().expect("store");
        update_within(&mut store, &repo, &commit, T0, LONG_ENOUGH, &mut Budget::for_review())
            .expect("first update");
        let newest: String = store
            .read(|conn| {
                let query = "SELECT oid FROM indexed_blobs ORDER BY id DESC LIMIT 1";
                Ok(conn.query_row(query, [], |row| row.get(0))?)
            })
            .expect("newest blob");
        let key = BlobKey { oid: newest.parse().expect("blob id"), language: Language::Rust };
        let looked_up = look_up(&store, &[&key]).expect("look up");
        let Some(Some(found)) = looked_up.into_iter().next() else { panic!("not indexed") };
        store
            .write(|tx| {
                tx.execute("DELETE FROM indexed_blobs WHERE id = ?1", [found.stored.id])?;
                Ok(tx.execute(
                    "INSERT INTO indexed_blobs (oid, language, indexer_version, outcome, used_at)
                     VALUES (?1, 'rust', 1, 'indexed', 0)",
                    ["2".repeat(40)],
                )?)
            })
            .expect("prune, and reuse the id");

        let refreshed =
            record_use(&mut store, vec![(key.clone(), found.stored)], T0).expect("record use");

        assert!(refreshed.still_indexed.is_empty());
        assert_eq!(refreshed.vanished, [key]);
        assert_eq!(count(&store, "indexed_blobs WHERE used_at = 0"), 1);
    }

    #[test]
    fn a_tree_last_used_long_ago_is_indexed_again_when_its_blobs_were_pruned() {
        let (_dir, repo, commit) = shop();
        let mut store = Store::open_in_memory().expect("store");
        update_within(&mut store, &repo, &commit, T0, LONG_ENOUGH, &mut Budget::for_review())
            .expect("first update");
        let day_31 = Timestamp::from_millis(T0.as_millis() + 31 * DAY_MS);
        prune(&mut store, day_31).expect("prune");

        let indexed = update_within(
            &mut store,
            &repo,
            &commit,
            day_31,
            LONG_ENOUGH,
            &mut Budget::for_review(),
        )
        .expect("second update");

        assert_eq!((indexed.summary().parsed, indexed.summary().reused), (3, 0));
        assert_eq!(
            indexed.references_to(&store, "pay", LIMIT).expect("query"),
            [located("src/main.rs", call(2, "pay"))]
        );
    }

    #[test]
    fn a_blob_that_runs_out_of_time_once_is_tried_again() {
        let (_dir, repo, commit) = shop();
        let mut store = Store::open_in_memory().expect("store");

        let rushed = update_within(
            &mut store,
            &repo,
            &commit,
            T0,
            Duration::ZERO,
            &mut Budget::for_review(),
        )
        .expect("first update");
        let recorded = count(&store, "indexed_blobs WHERE outcome = 'timed_out'");
        let unhurried =
            update_within(&mut store, &repo, &commit, T0, LONG_ENOUGH, &mut Budget::for_review())
                .expect("second update");

        assert_eq!((rushed.summary().parsed, rushed.summary().timed_out), (0, 3));
        assert_eq!(recorded, 3);
        assert_eq!(rushed.definitions_named(&store, "pay", LIMIT).expect("query"), []);
        assert_eq!((unhurried.summary().parsed, unhurried.summary().timed_out), (3, 0));
        assert_eq!(count(&store, "indexed_blobs WHERE outcome = 'indexed'"), 3);
        assert_eq!(
            unhurried.definitions_named(&store, "pay", LIMIT).expect("query"),
            [located("src/lib.rs", function("pay", 4..=6, "pub fn pay(amount: u32) -> u32"))]
        );
    }

    /// No limit any test here reaches unless it sets it.
    const ROOMY: Limits =
        Limits { file_time: LONG_ENOUGH, file_rows: usize::MAX, index_rows: usize::MAX };

    fn roomy_budget() -> Budget {
        Budget { time: LONG_ENOUGH, rows: usize::MAX, unfinished: None }
    }

    fn update_limited_to(
        store: &mut Store,
        repo: &Repo,
        tree: &str,
        limits: Limits,
        budget: &mut Budget,
    ) -> IndexedTree {
        let listing = repo.files(tree).expect("list the tree");
        update_limited(store, repo, &listing, T0, limits, budget).expect("update")
    }

    /// `a.rs`, `b.rs` and `c.rs`, each defining one function, and nothing else.
    fn three_functions() -> (TempDir, Repo, String) {
        let (dir, repo) = new_repo();
        for name in ["a", "b", "c"] {
            write(dir.path(), &format!("{name}.rs"), format!("fn {name}() {{}}\n"));
        }
        let commit = commit_all(dir.path());
        (dir, repo, commit)
    }

    /// A commit of `a.rs` and `b.rs`, then one that adds `c.rs` and `d.rs`; each file
    /// defines one function, so stores one row.
    fn two_trees() -> (TempDir, Repo, String, String) {
        let (dir, repo) = new_repo();
        for name in ["a", "b"] {
            write(dir.path(), &format!("{name}.rs"), format!("fn {name}() {{}}\n"));
        }
        let first = commit_all(dir.path());
        for name in ["c", "d"] {
            write(dir.path(), &format!("{name}.rs"), format!("fn {name}() {{}}\n"));
        }
        let second = commit_all(dir.path());
        (dir, repo, first, second)
    }

    #[test]
    fn a_blob_that_runs_out_of_time_twice_is_too_slow_and_not_parsed_again() {
        let (_dir, repo, commit) = shop();
        let mut store = Store::open_in_memory().expect("store");
        let rushed = Limits { file_time: Duration::ZERO, ..ROOMY };

        let first = update_limited_to(&mut store, &repo, &commit, rushed, &mut roomy_budget());
        let second = update_limited_to(&mut store, &repo, &commit, rushed, &mut roomy_budget());
        let third = update_limited_to(&mut store, &repo, &commit, ROOMY, &mut roomy_budget());

        let counts = |indexed: &IndexedTree| {
            let summary = indexed.summary();
            (summary.parsed, summary.reused, summary.timed_out, summary.too_slow)
        };
        assert_eq!(counts(&first), (0, 0, 3, 0));
        assert_eq!(counts(&second), (0, 0, 3, 3));
        assert_eq!(counts(&third), (0, 3, 0, 3));
        assert_eq!(count(&store, "indexed_blobs WHERE outcome = 'too_slow'"), 3);
        assert!(!third.indexes(&store, "src/lib.rs").expect("query"));
    }

    #[test]
    fn a_blob_with_more_rows_than_a_file_may_store_is_too_large_and_not_parsed_again() {
        let (dir, repo) = new_repo();
        write(dir.path(), "one.rs", "fn one() {}\n");
        write(dir.path(), "three.rs", "fn three() { a(); b(); }\n");
        let commit = commit_all(dir.path());
        let mut store = Store::open_in_memory().expect("store");
        let limits = Limits { file_rows: 2, ..ROOMY };

        let first = update_limited_to(&mut store, &repo, &commit, limits, &mut roomy_budget());
        let second = update_limited_to(&mut store, &repo, &commit, limits, &mut roomy_budget());

        assert_eq!((first.summary().parsed, first.summary().too_large), (2, 1));
        assert_eq!((second.summary().parsed, second.summary().too_large), (0, 1));
        assert!(first.indexes(&store, "one.rs").expect("query"));
        assert!(!first.indexes(&store, "three.rs").expect("query"));
        assert_eq!(count(&store, "symbol_references"), 0);
    }

    #[test]
    fn a_review_stops_before_passing_the_rows_it_may_store_and_the_next_goes_on() {
        let (_dir, repo, commit) = three_functions();
        let mut store = Store::open_in_memory().expect("store");
        let two_rows = || Budget { rows: 2, ..roomy_budget() };

        let first = update_limited_to(&mut store, &repo, &commit, ROOMY, &mut two_rows());
        let rows_after_first = count(&store, "definitions");
        let second = update_limited_to(&mut store, &repo, &commit, ROOMY, &mut two_rows());

        assert_eq!(first.summary().parsed, 2);
        assert_eq!(
            first.summary().unfinished,
            Some(Unfinished { limit: UpdateLimit::Rows, left: 1 })
        );
        assert_eq!(rows_after_first, 2);
        assert_eq!((second.summary().parsed, second.summary().reused), (1, 2));
        assert_eq!(second.summary().unfinished, None);
    }

    #[test]
    fn two_updates_sharing_a_budget_store_at_most_its_rows_between_them() {
        let (_dir, repo, first, second) = two_trees();
        let mut store = Store::open_in_memory().expect("store");
        let mut budget = Budget { rows: 3, ..roomy_budget() };

        let before = update_limited_to(&mut store, &repo, &first, ROOMY, &mut budget);
        let after = update_limited_to(&mut store, &repo, &second, ROOMY, &mut budget);

        assert_eq!(count(&store, "definitions"), 3);
        assert_eq!((before.summary().parsed, before.summary().unfinished), (2, None));
        assert_eq!((after.summary().parsed, after.summary().reused), (1, 2));
        assert_eq!(
            after.summary().unfinished,
            Some(Unfinished { limit: UpdateLimit::Rows, left: 1 })
        );
        assert_eq!(budget.unfinished(), after.summary().unfinished);
    }

    #[test]
    fn an_update_after_the_budget_is_spent_stores_nothing_but_uses_what_is_indexed() {
        let (_dir, repo, first, second) = two_trees();
        let mut store = Store::open_in_memory().expect("store");
        let mut budget = Budget { rows: 2, ..roomy_budget() };

        let before = update_limited_to(&mut store, &repo, &first, ROOMY, &mut budget);
        let after = update_limited_to(&mut store, &repo, &second, ROOMY, &mut budget);

        assert_eq!((before.summary().parsed, before.summary().unfinished), (2, None));
        assert_eq!(count(&store, "definitions"), 2);
        assert_eq!((after.summary().parsed, after.summary().reused), (0, 2));
        assert_eq!(
            after.summary().unfinished,
            Some(Unfinished { limit: UpdateLimit::Rows, left: 2 })
        );
        assert!(after.indexes(&store, "a.rs").expect("query"));
        assert!(!after.indexes(&store, "c.rs").expect("query"));
        assert_eq!(budget.unfinished(), after.summary().unfinished);
    }

    #[test]
    fn two_updates_sharing_a_budget_parse_for_at_most_its_time_between_them() {
        let (_dir, repo, first, second) = two_trees();
        let mut store = Store::open_in_memory().expect("store");
        let mut budget = Budget { time: Duration::from_nanos(1), ..roomy_budget() };

        let before = update_limited_to(&mut store, &repo, &first, ROOMY, &mut budget);
        let after = update_limited_to(&mut store, &repo, &second, ROOMY, &mut budget);

        assert_eq!(budget.time, Duration::ZERO);
        assert_eq!(count(&store, "indexed_blobs"), 0);
        assert_eq!(
            before.summary().unfinished,
            Some(Unfinished { limit: UpdateLimit::Time, left: 2 })
        );
        assert_eq!(
            after.summary().unfinished,
            Some(Unfinished { limit: UpdateLimit::Time, left: 4 })
        );
        assert_eq!(budget.unfinished(), before.summary().unfinished);
    }

    #[test]
    fn an_update_spends_the_time_it_parsed_for_and_leaves_the_rest_to_the_next() {
        let (_dir, repo, first, second) = two_trees();
        let mut store = Store::open_in_memory().expect("store");
        let mut budget = roomy_budget();

        let before = update_limited_to(&mut store, &repo, &first, ROOMY, &mut budget);
        let left_after_before = budget.time;
        let after = update_limited_to(&mut store, &repo, &second, ROOMY, &mut budget);

        assert!(left_after_before < LONG_ENOUGH);
        assert!(budget.time < left_after_before);
        assert_eq!((before.summary().parsed, after.summary().parsed), (2, 2));
        assert_eq!(budget.unfinished(), None);
    }

    #[test]
    fn an_update_out_of_time_leaves_the_rest_unrecorded_for_the_next() {
        let (_dir, repo, commit) = three_functions();
        let mut store = Store::open_in_memory().expect("store");
        let mut no_time = Budget { time: Duration::ZERO, ..roomy_budget() };

        let rushed = update_limited_to(&mut store, &repo, &commit, ROOMY, &mut no_time);
        let recorded = count(&store, "indexed_blobs");
        let unhurried = update_limited_to(&mut store, &repo, &commit, ROOMY, &mut roomy_budget());

        assert_eq!(rushed.summary().parsed, 0);
        assert_eq!(
            rushed.summary().unfinished,
            Some(Unfinished { limit: UpdateLimit::Time, left: 3 })
        );
        assert_eq!(recorded, 0);
        assert_eq!((unhurried.summary().parsed, unhurried.summary().unfinished), (3, None));
    }

    #[test]
    fn a_full_index_stores_nothing_new_until_pruning_frees_rows() {
        let (dir, repo) = new_repo();
        write(dir.path(), "a.rs", "fn a() {}\n");
        write(dir.path(), "b.rs", "fn b() {}\n");
        let first = commit_all(dir.path());
        run_git(dir.path(), &["rm", "-q", "a.rs", "b.rs"]);
        write(dir.path(), "c.rs", "fn c() {}\n");
        let second = commit_all(dir.path());
        let mut store = Store::open_in_memory().expect("store");
        let two_rows = Limits { index_rows: 2, ..ROOMY };
        let day_31 = Timestamp::from_millis(T0.as_millis() + 31 * DAY_MS);

        update_limited_to(&mut store, &repo, &first, two_rows, &mut roomy_budget());
        let full = update_limited_to(&mut store, &repo, &second, two_rows, &mut roomy_budget());
        let rows_when_full = count(&store, "definitions");
        prune(&mut store, day_31).expect("prune");
        let listing = repo.files(&second).expect("list the tree");
        let pruned =
            update_limited(&mut store, &repo, &listing, day_31, two_rows, &mut roomy_budget())
                .expect("update");

        assert_eq!(rows_when_full, 2);
        assert_eq!(full.summary().parsed, 0);
        assert_eq!(
            full.summary().unfinished,
            Some(Unfinished { limit: UpdateLimit::IndexFull, left: 1 })
        );
        assert_eq!((pruned.summary().parsed, pruned.summary().unfinished), (1, None));
        assert!(pruned.indexes(&store, "c.rs").expect("query"));
    }

    #[test]
    fn an_update_stops_where_the_index_fills_up() {
        let (_dir, repo, commit) = three_functions();
        let mut store = Store::open_in_memory().expect("store");

        let indexed = update_limited_to(
            &mut store,
            &repo,
            &commit,
            Limits { index_rows: 2, ..ROOMY },
            &mut roomy_budget(),
        );

        assert_eq!(count(&store, "definitions"), 2);
        assert_eq!(
            indexed.summary().unfinished,
            Some(Unfinished { limit: UpdateLimit::IndexFull, left: 1 })
        );
    }

    #[test]
    fn queries_answer_for_the_tree_they_were_built_for() {
        let (dir, repo, first) = shop();
        let mut store = Store::open_in_memory().expect("store");
        let old =
            update_within(&mut store, &repo, &first, T0, LONG_ENOUGH, &mut Budget::for_review())
                .expect("first update");
        write(dir.path(), "src/refund.rs", "pub fn refund_all() {}\n");
        let second = commit_all(dir.path());
        let new =
            update_within(&mut store, &repo, &second, T0, LONG_ENOUGH, &mut Budget::for_review())
                .expect("second update");

        let in_old = old.definitions_named(&store, "refund", LIMIT).expect("query");
        let in_new = new.definitions_named(&store, "refund", LIMIT).expect("query");

        let module = Definition {
            name: "refund".to_owned(),
            kind: DefinitionKind::Module,
            lines: 1..=1,
            signature: "mod refund;".to_owned(),
        };
        let refund = function("refund", 1..=3, "pub fn refund(amount: u32) -> u32");
        assert_eq!(
            in_old,
            [
                located("src/lib.rs", module.clone()),
                located("src/refund.rs", refund.clone()),
                located("vendor/refund.rs", refund.clone()),
            ]
        );
        assert_eq!(in_new, [located("src/lib.rs", module), located("vendor/refund.rs", refund)]);
    }

    #[test]
    fn definitions_in_a_line_range_are_those_that_overlap_it() {
        let (_dir, repo, commit) = shop();
        let mut store = Store::open_in_memory().expect("store");
        let indexed =
            update_within(&mut store, &repo, &commit, T0, LONG_ENOUGH, &mut Budget::for_review())
                .expect("update");

        let overlapping = indexed.definitions_in(&store, "src/lib.rs", 5..=9).expect("query");
        let none = indexed.definitions_in(&store, "src/lib.rs", 2..=3).expect("query");
        let unknown = indexed.definitions_in(&store, "src/nowhere.rs", 1..=9).expect("query");
        let unsupported = indexed.definitions_in(&store, "README.md", 1..=9).expect("query");

        assert_eq!(overlapping, [function("pay", 4..=6, "pub fn pay(amount: u32) -> u32")]);
        assert_eq!(none, []);
        assert_eq!(unknown, []);
        assert_eq!(unsupported, []);
    }

    #[test]
    fn references_to_a_name_are_listed_by_path_then_line() {
        let (_dir, repo, commit) = shop();
        let mut store = Store::open_in_memory().expect("store");
        let indexed =
            update_within(&mut store, &repo, &commit, T0, LONG_ENOUGH, &mut Budget::for_review())
                .expect("update");

        let found = indexed.references_to(&store, "refund", LIMIT).expect("query");

        assert_eq!(
            found,
            [located("src/lib.rs", call(5, "refund")), located("src/main.rs", call(3, "refund"))]
        );
    }

    #[test]
    fn a_limit_keeps_calls_before_other_uses_and_returns_rows_by_path() {
        let (dir, repo) = new_repo();
        write(dir.path(), "a.rs", "fn a(fee: Fee) {}\n");
        write(dir.path(), "b.rs", "fn b() { Fee(1); }\n");
        write(dir.path(), "c.rs", "fn c(fee: Fee) {}\n");
        let commit = commit_all(dir.path());
        let mut store = Store::open_in_memory().expect("store");
        let indexed =
            update_within(&mut store, &repo, &commit, T0, LONG_ENOUGH, &mut Budget::for_review())
                .expect("update");

        let first = indexed.references_to(&store, "Fee", 1).expect("query");
        let all = indexed.references_to(&store, "Fee", 9).expect("query");

        assert_eq!(first, [located("b.rs", call(1, "Fee"))]);
        let paths: Vec<_> = all.iter().map(|found| found.path.as_str()).collect();
        assert_eq!(paths, ["a.rs", "b.rs", "c.rs"]);
    }

    #[test]
    fn a_limit_on_definitions_keeps_that_many_sorted_by_path() {
        let (_dir, repo, commit) = shop();
        let mut store = Store::open_in_memory().expect("store");
        let indexed =
            update_within(&mut store, &repo, &commit, T0, LONG_ENOUGH, &mut Budget::for_review())
                .expect("update");

        let definitions = indexed.definitions_named(&store, "refund", 2).expect("query");

        let paths: Vec<_> = definitions.iter().map(|found| found.path.as_str()).collect();
        assert_eq!(paths.len(), 2);
        assert!(paths.is_sorted(), "{paths:?}");
    }

    #[test]
    fn imports_of_a_file_are_listed_by_line() {
        let (_dir, repo, commit) = shop();
        let mut store = Store::open_in_memory().expect("store");
        let indexed =
            update_within(&mut store, &repo, &commit, T0, LONG_ENOUGH, &mut Budget::for_review())
                .expect("update");

        let found = indexed.imports_of(&store, "src/lib.rs").expect("query");

        assert_eq!(
            found,
            [
                Import { module: "refund".to_owned(), line: 1 },
                Import { module: "crate::refund::refund".to_owned(), line: 2 },
            ]
        );
    }

    #[test]
    fn a_file_over_1_mib_is_recorded_as_too_large_and_not_read_again() {
        let (dir, repo) = new_repo();
        write(dir.path(), "big.rs", format!("//{}", "x".repeat(1024 * 1024)));
        write(dir.path(), "small.rs", "fn small() {}\n");
        let commit = commit_all(dir.path());
        let mut store = Store::open_in_memory().expect("store");

        let first =
            update_within(&mut store, &repo, &commit, T0, LONG_ENOUGH, &mut Budget::for_review())
                .expect("first update");
        let second =
            update_within(&mut store, &repo, &commit, T0, LONG_ENOUGH, &mut Budget::for_review())
                .expect("second update");

        assert_eq!((first.summary().parsed, first.summary().too_large), (2, 1));
        assert_eq!((second.summary().parsed, second.summary().too_large), (0, 1));
    }

    #[test]
    fn a_blob_missing_from_the_repository_is_counted_and_left_out() {
        let (dir, repo) = new_repo();
        write(dir.path(), "present.rs", "fn present() {}\n");
        commit_all(dir.path());
        let present = run_git(dir.path(), &["rev-parse", "HEAD:present.rs"]);
        let listing = format!(
            "100644 blob {present}\tpresent.rs\n100644 blob {}\tabsent.rs\n",
            "1".repeat(40)
        );
        let tree = mktree_missing(dir.path(), &listing);
        let mut store = Store::open_in_memory().expect("store");

        let indexed =
            update_within(&mut store, &repo, &tree, T0, LONG_ENOUGH, &mut Budget::for_review())
                .expect("update");

        assert_eq!(indexed.summary().parsed, 1);
        assert_eq!(indexed.summary().missing, ["absent.rs"]);
        assert_eq!(indexed.definitions_in(&store, "absent.rs", 1..=1).expect("query"), []);
    }

    fn mktree_missing(dir: &Path, listing: &str) -> String {
        use std::io::Write as _;
        let mut child = Command::new("git")
            .args(["mktree", "--missing"])
            .current_dir(dir)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .spawn()
            .expect("git runs");
        child.stdin.take().expect("stdin").write_all(listing.as_bytes()).expect("write");
        let output = child.wait_with_output().expect("git mktree");
        assert!(output.status.success());
        String::from_utf8(output.stdout).expect("utf-8").trim_end().to_owned()
    }

    #[test]
    fn two_processes_indexing_one_tree_at_once_both_succeed_and_store_each_blob_once() {
        let (dir, repo) = new_repo();
        for i in 0..300 {
            write(dir.path(), &format!("src/f{i}.rs"), format!("pub fn f{i}() {{ g{i}(); }}\n"));
        }
        let commit = commit_all(dir.path());
        let data = TempDir::new().expect("temp dir");
        let database = data.path().join("archer.db");
        Store::open(&database).expect("create the database");

        let summaries: Vec<IndexSummary> = thread::scope(|scope| {
            let runs: Vec<_> = (0..2)
                .map(|_| {
                    scope.spawn(|| {
                        let mut store = Store::open(&database).expect("store");
                        update_within(
                            &mut store,
                            &repo,
                            &commit,
                            T0,
                            LONG_ENOUGH,
                            &mut Budget::for_review(),
                        )
                        .expect("update")
                        .summary()
                        .clone()
                    })
                })
                .collect();
            runs.into_iter().map(|run| run.join().expect("no panic")).collect()
        });

        let store = Store::open(&database).expect("store");
        assert_eq!(count(&store, "indexed_blobs"), 300);
        assert_eq!(count(&store, "definitions"), 300);
        assert_eq!(count(&store, "symbol_references"), 300);
        for summary in summaries {
            assert_eq!(summary.parsed + summary.reused, 300, "{summary:?}");
        }
    }
}
