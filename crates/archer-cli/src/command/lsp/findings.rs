//! The worktree's findings as the language server last read them, and noticing when they
//! change. It never changes a finding and never creates the database.

use std::fs;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

use archer_core::actionable::{self, Scope};
use archer_core::escape;
use archer_core::finding::{Finding, FindingId, Gate, Severity};
use archer_core::git::Repo;
use archer_core::queue;
use archer_core::store::{DataVersion, Store};
use archer_core::time::Timestamp;

use crate::command::open_existing;
use crate::output::Failure;

/// A git worktree, and the repository it belongs to.
#[derive(Debug, Clone)]
pub(super) struct Worktree {
    /// The worktree's root, as a canonical absolute path, as reviews record it.
    pub(super) root: PathBuf,
    /// The git directory shared by every worktree of the repository, which identifies it.
    pub(super) git_dir: PathBuf,
}

impl Worktree {
    pub(super) fn of(repo: &Repo) -> Worktree {
        Worktree { root: repo.worktree().to_path_buf(), git_dir: repo.common_dir().to_path_buf() }
    }
}

/// The findings to act on whose review came from one worktree, as `archer findings` lists
/// them by default, less the dictated ones, as `list_findings` lists them by default.
pub(super) struct Findings {
    worktree: Worktree,
    database: PathBuf,
    connection: Option<Connection>,
    actionable: Vec<Finding>,
    /// When the first snooze still running at the last read ends, so they must be read again.
    next_snooze_end: Option<Timestamp>,
}

/// The connection kept open to notice changes, and the database as it last read it.
struct Connection {
    store: Store,
    seen: DataVersion,
    /// The file it opened, so that a database replaced by another file is opened again.
    file: FileIdentity,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct FileIdentity {
    device: u64,
    inode: u64,
}

impl FileIdentity {
    fn of(path: &Path) -> Option<FileIdentity> {
        let metadata = fs::metadata(path).ok()?;
        Some(FileIdentity { device: metadata.dev(), inode: metadata.ino() })
    }
}

/// What a diagnostic shows of a finding, or depends on to show it at all.
#[derive(PartialEq)]
struct Shown<'a> {
    id: FindingId,
    gate: Gate,
    severity: Severity,
    lines: (u32, u32),
    path: &'a str,
    title: &'a str,
    body: &'a str,
    evidence: &'a str,
}

impl<'a> Shown<'a> {
    fn of(finding: &'a Finding) -> Shown<'a> {
        Shown {
            id: finding.id,
            gate: finding.gate,
            severity: finding.severity,
            lines: (finding.line_start, finding.line_end),
            path: &finding.path,
            title: &finding.title,
            body: &finding.body,
            evidence: &finding.evidence,
        }
    }
}

impl Findings {
    /// The findings of `worktree` in the database at `database`, which may not exist yet.
    /// None is read until [`Findings::refresh`].
    pub(super) fn new(worktree: Worktree, database: PathBuf) -> Findings {
        Findings {
            worktree,
            database,
            connection: None,
            actionable: Vec::new(),
            next_snooze_end: None,
        }
    }

    pub(super) fn root(&self) -> &Path {
        &self.worktree.root
    }

    pub(super) fn worktree(&self) -> &Worktree {
        &self.worktree
    }

    pub(super) fn database(&self) -> &Path {
        &self.database
    }

    /// Reads the findings to act on at `now` again if the database appeared, was replaced or
    /// changed since they were last read, or a snooze ended, and says whether a diagnostic
    /// would show them differently. After a failure the findings last read stay, and the
    /// next call opens the database afresh.
    ///
    /// # Errors
    ///
    /// The failure, on one escaped line, when the database cannot be opened or read.
    pub(super) fn refresh(&mut self, now: Timestamp) -> Result<bool, String> {
        let snooze_ended = self.next_snooze_end.is_some_and(|end| end <= now);
        self.read_if_changed(now, snooze_ended)
            .map_err(|failure| escape::error_line(failure.as_ref()))
    }

    fn read_if_changed(&mut self, now: Timestamp, snooze_ended: bool) -> Result<bool, Failure> {
        let (store, file) = match (self.connection.take(), FileIdentity::of(&self.database)) {
            (Some(connection), Some(file)) if connection.file == file => {
                if !snooze_ended && connection.store.data_version()? == connection.seen {
                    self.connection = Some(connection);
                    return Ok(false);
                }
                (connection.store, file)
            }
            (_, None) => return Ok(self.replace(Vec::new(), None)),
            (_, Some(file)) => match open_existing(&self.database)? {
                Some(store) => (store, file),
                None => return Ok(self.replace(Vec::new(), None)),
            },
        };
        let seen = store.data_version()?;
        let (found, next_snooze_end) = match queue::find_repo(&store, &self.worktree.git_dir)? {
            None => (Vec::new(), None),
            Some(repo) => {
                let scope = Scope::Worktree { repo, root: &self.worktree.root };
                let mut found = actionable::findings(&store, scope, now)?;
                // A dictated wording may be a planted instruction, as `list_findings` knows.
                found.retain(|finding| !finding.dictated);
                (found, actionable::next_snooze_end(&store, scope, now)?)
            }
        };
        self.connection = Some(Connection { store, seen, file });
        Ok(self.replace(found, next_snooze_end))
    }

    /// Keeps `found` as the findings, and says whether a diagnostic would show them
    /// differently from those it replaces.
    fn replace(&mut self, found: Vec<Finding>, next_snooze_end: Option<Timestamp>) -> bool {
        let changed = !found.iter().map(Shown::of).eq(self.actionable.iter().map(Shown::of));
        self.actionable = found;
        self.next_snooze_end = next_snooze_end;
        changed
    }

    /// The findings on `path`, relative to the worktree's root.
    pub(super) fn on<'a>(&'a self, path: &'a str) -> impl Iterator<Item = &'a Finding> {
        self.actionable.iter().filter(move |finding| finding.path == path)
    }
}
