//! The worktree's findings as the language server last read them, and noticing when they
//! change. It never changes a finding and never creates the database.

use std::fs;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

use archer_core::finding::{self, Filter, Finding, FindingId, Gate, Severity, State};
use archer_core::git::Repo;
use archer_core::queue;
use archer_core::store::{DataVersion, Store};
use archer_core::time::Timestamp;

use crate::command::{ACTIONABLE, is_snooze_running, open_existing};
use crate::output::{self, Failure};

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

/// The findings `archer findings` lists by default whose review came from one worktree.
pub(super) struct Findings {
    worktree: Worktree,
    database: PathBuf,
    connection: Option<Connection>,
    actionable: Vec<Finding>,
    /// When the first snooze among them that is still running ends.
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
    state: State,
    snoozed_until: Option<Timestamp>,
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
            state: finding.state,
            snoozed_until: finding.snoozed_until,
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

    /// Reads the findings again if the database appeared, was replaced or changed since they
    /// were last read, and says whether diagnostics may show differently at `now`: a finding
    /// changed in what they show, or a snooze ended. After a failure the findings last read
    /// stay, and the next call opens the database afresh.
    ///
    /// # Errors
    ///
    /// The failure, on one escaped line, when the database cannot be opened or read.
    pub(super) fn refresh(&mut self, now: Timestamp) -> Result<bool, String> {
        let changed =
            self.read_if_changed().map_err(|failure| output::one_line(failure.as_ref()))?;
        let snooze_ended = self.next_snooze_end.is_some_and(|end| end <= now);
        if changed || snooze_ended {
            self.next_snooze_end = self
                .actionable
                .iter()
                .filter(|finding| is_snooze_running(finding, now))
                .filter_map(|finding| finding.snoozed_until)
                .min();
        }
        Ok(changed || snooze_ended)
    }

    fn read_if_changed(&mut self) -> Result<bool, Failure> {
        let (store, file) = match (self.connection.take(), FileIdentity::of(&self.database)) {
            (Some(connection), Some(file)) if connection.file == file => {
                if connection.store.data_version()? == connection.seen {
                    self.connection = Some(connection);
                    return Ok(false);
                }
                (connection.store, file)
            }
            (_, None) => return Ok(self.replace(Vec::new())),
            (_, Some(file)) => match open_existing(&self.database)? {
                Some(store) => (store, file),
                None => return Ok(self.replace(Vec::new())),
            },
        };
        let seen = store.data_version()?;
        let found = actionable(&store, &self.worktree)?;
        self.connection = Some(Connection { store, seen, file });
        Ok(self.replace(found))
    }

    /// Keeps `found` as the findings, and says whether a diagnostic would show them
    /// differently from those it replaces.
    fn replace(&mut self, found: Vec<Finding>) -> bool {
        let changed = !found.iter().map(Shown::of).eq(self.actionable.iter().map(Shown::of));
        self.actionable = found;
        changed
    }

    /// The findings on `path`, relative to the worktree's root, to show at `now`: a snoozed
    /// one only once its snooze has ended.
    pub(super) fn on<'a>(
        &'a self,
        path: &'a str,
        now: Timestamp,
    ) -> impl Iterator<Item = &'a Finding> {
        self.actionable
            .iter()
            .filter(move |finding| finding.path == path && !is_snooze_running(finding, now))
    }
}

fn actionable(store: &Store, worktree: &Worktree) -> Result<Vec<Finding>, Failure> {
    let Some(repo) = queue::find_repo(store, &worktree.git_dir)? else {
        return Ok(Vec::new());
    };
    let filter = Filter { repo: Some(repo), states: ACTIONABLE.to_vec(), limit: None };
    let mut found = finding::list(store, &filter)?;
    found.retain(|finding| finding.worktree == worktree.root);
    Ok(found)
}
