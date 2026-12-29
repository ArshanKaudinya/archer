//! Closing the findings whose code is gone everywhere the user is working: `fixed` when their
//! evidence has left their file, `stale` when the file was deleted. One closed by mistake
//! hides a real defect, so whatever cannot be told leaves a finding as it is.

use std::collections::hash_map::Entry;
use std::collections::{HashMap, HashSet};
use std::hash::Hash;
use std::rc::Rc;
use std::time::{Duration, Instant};

use super::repository::{self, OpenError};
use crate::diff::escape_for_prompt;
use crate::finding::{self, Closable, Closing, Finding, FindingError, FindingId};
use crate::git::{Blob, BlobError, BlobId, BlobReader, ChangedEntry, CommitId, EntryKind};
use crate::git::{GitError, Repo, TreeId};
use crate::queue::{Job, Target};
use crate::review::{Deadline, MIN_EVIDENCE_CHARS};
use crate::store::Store;
use crate::time::Timestamp;

/// Git shows a larger file as binary, so no finding quotes one.
const MAX_FILE_BYTES: u64 = 1 << 20;
/// How long one job may look for outdated findings before it leaves the rest to later jobs.
const TIME_BUDGET: Duration = Duration::from_secs(10);
/// How many trees one git command compares with a finding's, so that a finding whose code is
/// in one of the first is not compared with hundreds.
const TREES_PER_DIFF: usize = 32;
/// How many bytes of files are kept to be compared with the next finding.
const MAX_KEPT_BYTES: usize = 64 << 20;

/// What [`close_outdated`] did.
#[derive(Debug, Default)]
pub(super) struct Closed {
    /// The findings it marked `fixed`.
    pub(super) fixed: Vec<FindingId>,
    /// The findings it marked `stale`.
    pub(super) stale: Vec<FindingId>,
    /// The first failure, which left at least one finding as it was.
    pub(super) failure: Option<ClosingError>,
}

/// Why a finding could not be checked or closed.
#[derive(Debug, thiserror::Error)]
pub(super) enum ClosingError {
    /// The repository could not be opened.
    #[error(transparent)]
    Repository(#[from] OpenError),
    /// Git failed.
    #[error(transparent)]
    Git(#[from] GitError),
    /// A version of a file could not be read.
    #[error(transparent)]
    Blob(#[from] BlobError),
    /// The findings could not be read or written.
    #[error(transparent)]
    Finding(#[from] FindingError),
    /// [`TIME_BUDGET`] ran out. Later jobs go on, so this is never reported.
    #[error("the time to look for outdated findings ran out")]
    OutOfTime,
}

/// Closes the findings of `job`'s repository whose code is gone, whichever change removed it,
/// except those the job itself reported and those the user accepted again after an earlier
/// close. Uncommitted changes close nothing. A finding that cannot be checked is left as it
/// is, and the rest are still closed, until [`TIME_BUDGET`] on `clock` runs out.
pub(super) fn close_outdated(
    store: &mut Store,
    job: &Job,
    now: Timestamp,
    clock: &dyn Fn() -> Instant,
) -> Closed {
    let mut closed = Closed::default();
    let deadline = Deadline::new(TIME_BUDGET, clock);
    if let Err(error) = close_each(store, job, now, &deadline, &mut closed)
        && !deadline.has_passed()
    {
        closed.failure.get_or_insert(error);
    }
    closed.fixed.sort_unstable();
    closed.stale.sort_unstable();
    closed
}

fn close_each(
    store: &mut Store,
    job: &Job,
    now: Timestamp,
    deadline: &Deadline<'_>,
    closed: &mut Closed,
) -> Result<(), ClosingError> {
    let (Target::Commit(reviewed) | Target::Range { head: reviewed, .. }) = &job.target else {
        return Ok(());
    };
    let mut candidates = finding::closable(store, job.repo)?;
    candidates.retain(|candidate| candidate.finding.job != job.id);
    if candidates.is_empty() {
        return Ok(());
    }
    let first = first_checked(job.id.0, candidates.len());
    candidates.rotate_left(first);

    let repo = repository::open(store, job)?;
    let paths = candidates.iter().map(|candidate| candidate.finding.path.as_str()).collect();
    let mut current = CurrentCode::resolve(&repo, reviewed, paths, deadline)?;
    for candidate in &candidates {
        let finding = &candidate.finding;
        let closing = match current.outdated(candidate) {
            Ok(None) => continue,
            Ok(Some(closing)) => closing,
            // An error that came with the end of the time is git being stopped.
            Err(_) if deadline.has_passed() => break,
            Err(error) => {
                closed.failure.get_or_insert(error);
                continue;
            }
        };
        let reason = match closing {
            Closing::EvidenceGone => "the code it quotes is gone",
            Closing::FileDeleted => "its file was deleted",
        };
        let reason = format!("{reason} as of {}", reviewed.short());
        match finding::close(store, finding.id, closing, &reason, now) {
            Ok(true) => match closing {
                Closing::EvidenceGone => closed.fixed.push(finding.id),
                Closing::FileDeleted => closed.stale.push(finding.id),
            },
            Ok(false) => {}
            Err(error) => {
                closed.failure.get_or_insert(error.into());
            }
        }
    }
    Ok(())
}

/// Which of `count` findings job `job` checks first: another one for each job, so that those
/// that take long but stay open do not keep the rest from ever being reached.
fn first_checked(job: i64, count: usize) -> usize {
    usize::try_from(job.unsigned_abs()).unwrap_or_default() % count.max(1)
}

/// `code` without whitespace and commas, which formatters add and remove.
fn compacted(code: &str) -> String {
    code.chars().filter(|c| !c.is_whitespace() && *c != ',').collect()
}

/// A finding's evidence as it is looked for in [`compacted`] code.
struct Quote {
    whole: String,
    /// Its lines that say something: those of [`MIN_EVIDENCE_CHARS`] or more, or when it has
    /// none that long, those with a letter or a digit.
    lines: Vec<String>,
    /// Whether one of `lines` is long enough to prove something on its own.
    each_line_proves: bool,
}

impl Quote {
    fn new(evidence: &str) -> Quote {
        let is_long = |line: &String| line.chars().count() >= MIN_EVIDENCE_CHARS;
        let all: Vec<String> = evidence.lines().map(compacted).collect();
        let each_line_proves = all.iter().any(is_long);
        let lines = all
            .into_iter()
            .filter(|line| {
                if each_line_proves { is_long(line) } else { line.contains(char::is_alphanumeric) }
            })
            .collect();
        Quote { whole: compacted(evidence), lines, each_line_proves }
    }

    fn is_whole_in(&self, code: &str) -> bool {
        code.contains(&self.whole)
    }

    /// Whether `code` has all of it, perhaps with other code between its lines.
    fn is_in(&self, code: &str) -> bool {
        self.is_whole_in(code)
            || (!self.lines.is_empty() && self.lines.iter().all(|line| code.contains(line)))
    }

    /// Whether `code` still has enough of it that the defect may be there.
    fn may_remain_in(&self, code: &str) -> bool {
        self.is_in(code)
            || (self.each_line_proves && self.lines.iter().any(|line| code.contains(line)))
    }

    /// Whether the ASCII characters of all of it are in `code`, which has no others.
    fn is_in_ascii(&self, code: &str) -> bool {
        let ascii: String = self.whole.chars().filter(char::is_ascii_graphic).collect();
        code.contains(&ascii)
    }
}

/// A file's content as evidence is looked for in it.
enum Code {
    /// [`compacted`], each line in the escaped form evidence is stored in.
    Text(String),
    /// Not UTF-8 text, or with a NUL as UTF-16 has: only its ASCII characters, [`compacted`].
    Undecodable(String),
    /// Larger than [`MAX_FILE_BYTES`].
    TooLarge,
}

impl Code {
    fn read(bytes: &[u8]) -> Code {
        match std::str::from_utf8(bytes) {
            Ok(text) if !bytes.contains(&0) => {
                let lines = text.split('\n').map(|line| compacted(&escape_for_prompt(line)));
                Code::Text(lines.collect())
            }
            _ => {
                let ascii = bytes.iter().filter(|byte| byte.is_ascii_graphic() && **byte != b',');
                Code::Undecodable(ascii.map(|&byte| char::from(byte)).collect())
            }
        }
    }

    fn len(&self) -> usize {
        match self {
            Code::Text(code) | Code::Undecodable(code) => code.len(),
            Code::TooLarge => 0,
        }
    }
}

/// What changed between a tree and some later ones.
struct Changes {
    /// How many later trees there are.
    trees: usize,
    /// Each change, and how many of the trees have it.
    entries: HashMap<ChangedEntry, usize>,
}

impl Changes {
    /// Whether one of the later trees has `path` as the earlier one has it.
    fn leave_somewhere(&self, path: &str) -> bool {
        let changed_in: usize = self
            .entries
            .iter()
            .filter(|(entry, _)| was_at(entry, path))
            .map(|(_, trees)| trees)
            .sum();
        changed_in < self.trees
    }
}

fn was_at(entry: &ChangedEntry, path: &str) -> bool {
    entry.old_path.as_deref() == Some(path.as_bytes())
}

/// The code everywhere the user is working: at the reviewed commit, at the `HEAD` of every
/// worktree, at the tips of the default branch, and for each finding, at the tip of every
/// local branch that has a commit it was reported in.
struct CurrentCode<'a> {
    repo: &'a Repo,
    deadline: &'a Deadline<'a>,
    /// The paths of the findings.
    paths: Vec<&'a str>,
    /// The commits looked at for every finding.
    common: Vec<CommitId>,
    /// The trees of `common`.
    common_trees: Vec<TreeId>,
    /// The trees at the tips of the local branches that have a commit.
    branches: HashMap<CommitId, Rc<[TreeId]>>,
    /// Whether a commit is in the history of `common`.
    in_common_history: HashMap<CommitId, bool>,
    /// The regular files at `paths` in a commit or a tree, by its id.
    files: HashMap<String, HashMap<String, BlobId>>,
    /// What changed between the commit of a finding and some of the trees looked at for it.
    changes: HashMap<(CommitId, Rc<[TreeId]>), Rc<Changes>>,
    blobs: BlobReader,
    kept: HashMap<BlobId, Rc<Code>>,
    kept_bytes: usize,
}

impl<'a> CurrentCode<'a> {
    fn resolve(
        repo: &'a Repo,
        reviewed: &CommitId,
        mut paths: Vec<&'a str>,
        deadline: &'a Deadline<'a>,
    ) -> Result<CurrentCode<'a>, ClosingError> {
        paths.sort_unstable();
        paths.dedup();
        let mut common = vec![reviewed.clone()];
        common.extend(repo.worktree_heads(time_left(deadline)?)?);
        common.extend(repo.default_branch_tips(time_left(deadline)?)?);
        let common = distinct(common);
        let common_trees = distinct(repo.trees_of(&common, time_left(deadline)?)?);
        Ok(CurrentCode {
            repo,
            deadline,
            paths,
            common,
            common_trees,
            branches: HashMap::new(),
            in_common_history: HashMap::new(),
            files: HashMap::new(),
            changes: HashMap::new(),
            blobs: repo.blobs_within(time_left(deadline)?)?,
            kept: HashMap::new(),
            kept_bytes: 0,
        })
    }

    /// Why a finding no longer applies, or `None` when it still may.
    fn outdated(&mut self, candidate: &Closable) -> Result<Option<Closing>, ClosingError> {
        let Closable { finding, commit, .. } = candidate;
        let quote = Quote::new(&finding.evidence);
        // These need no git process of their own, and decide for most findings.
        for tree in self.common_trees.clone() {
            if self.may_have_at_its_path(&tree, finding, &quote)? {
                return Ok(None);
            }
        }
        // Absence says nothing about evidence that the finding's own commit removed.
        let original = match self.file_at(commit.as_str(), &finding.path) {
            Err(ClosingError::Git(GitError::UnknownRevision { .. })) => return Ok(None),
            original => original?,
        };
        let Some(original) = original else { return Ok(None) };
        if !matches!(&*self.read(&original)?, Code::Text(code) if quote.is_whole_in(code)) {
            return Ok(None);
        }
        if !self.is_in_history(commit)? {
            return Ok(None);
        }
        let mut file_exists = false;
        let mut without_it = HashSet::new();
        for trees in self.trees_for(candidate)?.chunks(TREES_PER_DIFF) {
            let changes = self.changes_since(commit, trees)?;
            if changes.leave_somewhere(&finding.path) {
                return Ok(None);
            }
            for entry in changes.entries.keys() {
                let is_its_file = was_at(entry, &finding.path);
                file_exists |= is_its_file && entry.now != EntryKind::Deleted;
                if !without_it.insert((entry.now.clone(), is_its_file)) {
                    continue;
                }
                if self.may_have(&entry.now, is_its_file, &quote)? {
                    return Ok(None);
                }
            }
        }
        Ok(Some(if file_exists { Closing::EvidenceGone } else { Closing::FileDeleted }))
    }

    /// Whether `tree` has a regular file at the finding's path that may still have the defect.
    fn may_have_at_its_path(
        &mut self,
        tree: &TreeId,
        finding: &Finding,
        quote: &Quote,
    ) -> Result<bool, ClosingError> {
        match self.file_at(tree.as_str(), &finding.path)? {
            Some(blob) => self.may_have(&EntryKind::File(blob), true, quote),
            None => Ok(false),
        }
    }

    /// Whether what is now at a path, that of the finding's own file or of another its code may
    /// have moved to, may have the defect. What cannot be looked into may, but for another
    /// file that is a symlink or over [`MAX_FILE_BYTES`].
    fn may_have(
        &mut self,
        now: &EntryKind,
        is_its_file: bool,
        quote: &Quote,
    ) -> Result<bool, ClosingError> {
        let blob = match now {
            EntryKind::File(blob) => blob,
            EntryKind::Submodule => return Ok(true),
            EntryKind::Symlink => return Ok(is_its_file),
            EntryKind::Deleted => return Ok(false),
        };
        Ok(match &*self.read(blob)? {
            Code::Text(code) if is_its_file => quote.may_remain_in(code),
            Code::Text(code) => quote.is_in(code),
            Code::Undecodable(code) => is_its_file || quote.is_in_ascii(code),
            Code::TooLarge => is_its_file,
        })
    }

    /// Whether `commit` is in the history of a commit the user is working on, unlike one that
    /// was amended or rebased since.
    fn is_in_history(&mut self, commit: &CommitId) -> Result<bool, ClosingError> {
        if !self.branches_with(commit)?.is_empty() {
            return Ok(true);
        }
        match self.in_common_history.entry(commit.clone()) {
            Entry::Occupied(known) => Ok(*known.get()),
            Entry::Vacant(unknown) => {
                let left = time_left(self.deadline)?;
                Ok(*unknown.insert(self.repo.is_in_history_of(commit, &self.common, left)?))
            }
        }
    }

    /// The trees to look at for a finding. A branch it was first found on counts though it was
    /// seen again on another since.
    fn trees_for(&mut self, candidate: &Closable) -> Result<Vec<TreeId>, ClosingError> {
        let mut trees = self.common_trees.clone();
        for commit in std::iter::once(&candidate.commit).chain(&candidate.reported_in) {
            trees.extend_from_slice(&self.branches_with(commit)?);
        }
        Ok(distinct(trees))
    }

    /// The trees at the tips of the local branches that have `commit`: none when git no longer
    /// has it.
    fn branches_with(&mut self, commit: &CommitId) -> Result<Rc<[TreeId]>, ClosingError> {
        match self.branches.entry(commit.clone()) {
            Entry::Occupied(known) => Ok(Rc::clone(known.get())),
            Entry::Vacant(unknown) => {
                let left = time_left(self.deadline)?;
                let trees = match self.repo.branch_trees_containing(commit, left) {
                    Err(GitError::UnknownRevision { .. }) => Vec::new(),
                    trees => trees?,
                };
                Ok(Rc::clone(unknown.insert(trees.into())))
            }
        }
    }

    /// The regular file at `path` in the commit or tree `id`.
    fn file_at(&mut self, id: &str, path: &str) -> Result<Option<BlobId>, ClosingError> {
        let files = match self.files.entry(id.to_owned()) {
            Entry::Occupied(known) => known.into_mut(),
            Entry::Vacant(unread) => {
                let left = time_left(self.deadline)?;
                let files = self.repo.files_at(id, &self.paths, left)?;
                unread.insert(files.into_iter().map(|file| (file.path, file.oid)).collect())
            }
        };
        Ok(files.get(path).cloned())
    }

    fn changes_since(
        &mut self,
        commit: &CommitId,
        trees: &[TreeId],
    ) -> Result<Rc<Changes>, ClosingError> {
        match self.changes.entry((commit.clone(), trees.into())) {
            Entry::Occupied(known) => Ok(Rc::clone(known.get())),
            Entry::Vacant(unread) => {
                let left = time_left(self.deadline)?;
                let changed = self.repo.changes_since(commit, trees, left)?;
                let mut entries = HashMap::new();
                for entry in changed.into_iter().flatten() {
                    *entries.entry(entry).or_default() += 1;
                }
                Ok(Rc::clone(unread.insert(Rc::new(Changes { trees: trees.len(), entries }))))
            }
        }
    }

    fn read(&mut self, blob: &BlobId) -> Result<Rc<Code>, ClosingError> {
        if let Some(known) = self.kept.get(blob) {
            return Ok(Rc::clone(known));
        }
        time_left(self.deadline)?;
        let code = Rc::new(match self.blobs.read(blob, MAX_FILE_BYTES)? {
            Blob::Content(bytes) => Code::read(&bytes),
            Blob::TooLarge { .. } => Code::TooLarge,
        });
        if self.kept_bytes + code.len() > MAX_KEPT_BYTES {
            self.kept.clear();
            self.kept_bytes = 0;
        }
        self.kept_bytes += code.len();
        self.kept.insert(blob.clone(), Rc::clone(&code));
        Ok(code)
    }
}

/// How long a git command started now may take.
fn time_left(deadline: &Deadline<'_>) -> Result<Duration, ClosingError> {
    if deadline.has_passed() {
        return Err(ClosingError::OutOfTime);
    }
    Ok(deadline.remaining().unwrap_or(TIME_BUDGET))
}

/// `ids` without repeats, in the same order.
fn distinct<T: Clone + Eq + Hash>(mut ids: Vec<T>) -> Vec<T> {
    let mut seen = HashSet::with_capacity(ids.len());
    ids.retain(|id| seen.insert(id.clone()));
    ids
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;
    use std::fs;
    use std::io::Write;
    use std::os::unix::fs::symlink;
    use std::path::Path;
    use std::process::{Command, Stdio};

    use tempfile::TempDir;

    use super::*;
    use crate::finding::{
        Actor, Category, Filter, MinConfidence, NewFinding, Origin, Pass, Report, Resolution,
        Severity, State, Stored, Threshold, Verdict,
    };
    use crate::queue::{self, JobId, NewJob, Priority, RepoId, Request};
    use crate::review::Triage;

    const T0: Timestamp = Timestamp::from_millis(1_765_532_400_000);
    const LATER: Timestamp = Timestamp::from_millis(1_765_532_460_000);
    const CORRECT: &str = "def total(items):\n    return sum(items)\n";
    const BUGGY: &str = "def total(items):\n    return sum(items) - 1\n";
    const EVIDENCE: &str = "return sum(items) - 1";

    fn run_git(dir: &Path, args: &[&str]) -> String {
        let output = Command::new("git")
            .args(args)
            .current_dir(dir)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_AUTHOR_NAME", "Ada Author")
            .env("GIT_AUTHOR_EMAIL", "ada@example.com")
            .env("GIT_COMMITTER_NAME", "Ada Author")
            .env("GIT_COMMITTER_EMAIL", "ada@example.com")
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout).unwrap().trim_end().to_owned()
    }

    /// A repository whose first commit adds a correct `calc.py`, and its findings.
    struct Fixture {
        dir: TempDir,
        store: Store,
        repo: RepoId,
    }

    impl Fixture {
        fn new() -> Fixture {
            let dir = TempDir::new().unwrap();
            run_git(dir.path(), &["init", "-q", "-b", "main"]);
            let mut store = Store::open_in_memory().unwrap();
            let common_dir = Repo::discover(dir.path()).unwrap().common_dir().to_owned();
            let repo = queue::register_repo(&mut store, &common_dir, T0).unwrap();
            let fixture = Fixture { dir, store, repo };
            fixture.commit("calc.py", CORRECT);
            fixture
        }

        fn git(&self, args: &[&str]) -> String {
            run_git(self.dir.path(), args)
        }

        fn commit(&self, path: &str, contents: impl AsRef<[u8]>) -> CommitId {
            fs::write(self.dir.path().join(path), contents).unwrap();
            self.commit_all()
        }

        fn commit_all(&self) -> CommitId {
            self.git(&["add", "-A"]);
            self.git(&["commit", "-q", "--allow-empty", "-m", "Change"]);
            self.head()
        }

        fn head(&self) -> CommitId {
            self.git(&["rev-parse", "HEAD"]).parse().unwrap()
        }

        fn job(&mut self, target: Target) -> Job {
            let job = NewJob {
                repo: self.repo,
                worktree: self.dir.path().to_owned(),
                target,
                priority: Priority::UserCommit,
                agent: None,
                session: None,
                transcript: None,
                requested: Request::Review { force: true },
            };
            queue::enqueue(&mut self.store, &job, T0).unwrap();
            let job = queue::claim_next(&mut self.store, T0).unwrap().unwrap();
            // Ended, so that the same target can be reviewed again.
            queue::complete_triaged(&mut self.store, job.id, &Triage::default(), T0).unwrap();
            job
        }

        fn store_for(
            &mut self,
            job: JobId,
            commit: Option<CommitId>,
            path: &str,
            evidence: &str,
        ) -> Stored {
            let origin = Origin { job, commit, model: "m".to_owned(), prompt_version: 1 };
            let finding = NewFinding {
                path: path.to_owned(),
                line_start: 2,
                line_end: 2,
                pass: Pass::Correctness,
                category: Category::Logic,
                severity: Severity::High,
                confidence: 0.9,
                title: "The total is off by one".to_owned(),
                body: "Subtracting one is wrong.".to_owned(),
                evidence: evidence.to_owned(),
            };
            let threshold = Threshold {
                min_severity: Severity::Low,
                min_confidence: MinConfidence::try_from(0.5).unwrap(),
            };
            let reports = [Report { finding: finding.clone(), prompt_version: 1 }];
            finding::store(&mut self.store, &origin, &finding, &reports, threshold, T0).unwrap()
        }

        /// A finding the review of `commit` stored as new.
        fn found(&mut self, commit: &CommitId, path: &str, evidence: &str) -> FindingId {
            let job = self.job(Target::Commit(commit.clone())).id;
            match self.store_for(job, Some(commit.clone()), path, evidence) {
                Stored::Inserted(id) => id,
                other => panic!("expected a new finding, got {other:?}"),
            }
        }

        /// The bug committed to `calc.py`, and its finding.
        fn bug(&mut self) -> FindingId {
            let commit = self.commit("calc.py", BUGGY);
            self.found(&commit, "calc.py", EVIDENCE)
        }

        fn close(&mut self, target: Target) -> Closed {
            let job = self.job(target);
            close_outdated(&mut self.store, &job, LATER, &Instant::now)
        }

        /// How many findings the review of `commit` marks fixed and stale, with no failure.
        fn closed_by(&mut self, commit: CommitId) -> (usize, usize) {
            let closed = self.close(Target::Commit(commit));
            assert!(closed.failure.is_none(), "{:?}", closed.failure);
            (closed.fixed.len(), closed.stale.len())
        }

        fn state(&self, id: FindingId) -> State {
            finding::get(&self.store, id).unwrap().unwrap().state
        }

        /// The verdicts on `id`, oldest first, as (verdict, reason, actor).
        fn verdicts(&self, id: FindingId) -> Vec<(String, String, String)> {
            self.store
                .read(|conn| {
                    let mut stmt = conn.prepare(
                        "SELECT verdict, reason, actor FROM verdicts WHERE finding_id = ?1 \
                         ORDER BY id",
                    )?;
                    let rows =
                        stmt.query_map([id.0], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?;
                    Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
                })
                .unwrap()
        }
    }

    #[test]
    fn a_commit_that_removes_the_evidence_fixes_the_finding_with_archers_verdict() {
        let mut fixture = Fixture::new();
        let id = fixture.bug();
        let fix = fixture.commit("calc.py", CORRECT);

        assert_eq!(fixture.closed_by(fix.clone()), (1, 0));

        assert_eq!(fixture.state(id), State::Fixed);
        let reason = format!("the code it quotes is gone as of {}", fix.short());
        assert_eq!(fixture.verdicts(id), [("fixed".to_owned(), reason, "archer".to_owned())]);
        assert_eq!(fixture.closed_by(fix), (0, 0), "a second review closes nothing again");
        assert_eq!(fixture.verdicts(id).len(), 1);
    }

    #[test]
    fn a_range_that_removes_the_evidence_fixes_the_finding() {
        let mut fixture = Fixture::new();
        let id = fixture.bug();
        let base = fixture.head();
        fixture.commit("notes.txt", "one\n");
        fixture.commit("calc.py", CORRECT);
        let head = fixture.commit("notes.txt", "two\n");

        let closed = fixture.close(Target::Range { base, head });

        assert_eq!((closed.fixed.len(), closed.stale.len()), (1, 0));
        assert_eq!(fixture.state(id), State::Fixed);
    }

    #[test]
    fn a_range_that_adds_the_file_and_then_fixes_it_fixes_the_finding() {
        let mut fixture = Fixture::new();
        let base = fixture.head();
        let added = fixture.commit("sums.py", BUGGY);
        let id = fixture.found(&added, "sums.py", EVIDENCE);
        let head = fixture.commit("sums.py", CORRECT);

        assert_eq!(fixture.close(Target::Range { base, head }).fixed.len(), 1);
        assert_eq!(fixture.state(id), State::Fixed);
    }

    #[test]
    fn evidence_still_in_the_file_on_other_lines_with_other_whitespace_keeps_the_finding() {
        let mut fixture = Fixture::new();
        let id = fixture.bug();
        let moved = "import math\n\ndef total(items):\n\treturn  sum(items)\n\t\t- 1\n";
        let commit = fixture.commit("calc.py", moved);

        assert_eq!(fixture.closed_by(commit), (0, 0));
        assert_eq!(fixture.state(id), State::Open);
    }

    #[test]
    fn evidence_stored_in_the_escaped_form_is_compared_in_that_form() {
        let mut fixture = Fixture::new();
        let shown = r"SEPARATOR = '\u{b}'";
        let bug = fixture.commit("calc.py", "SEPARATOR = '\u{b}'\nWIDTH = 1\n");
        let id = fixture.found(&bug, "calc.py", shown);

        let kept = fixture.commit("calc.py", "SEPARATOR = '\u{b}'\nWIDTH = 2\n");
        assert_eq!(fixture.closed_by(kept), (0, 0));
        let fix = fixture.commit("calc.py", "SEPARATOR = ','\nWIDTH = 2\n");
        assert_eq!(fixture.closed_by(fix), (1, 0));
        assert_eq!(fixture.state(id), State::Fixed);
    }

    #[test]
    fn a_finding_that_quotes_a_line_its_own_commit_removed_is_left_alone() {
        let mut fixture = Fixture::new();
        fixture.commit("calc.py", "def total(items):\n    check(items)\n    return sum(items)\n");
        let removal = fixture.commit("calc.py", CORRECT);
        let id = fixture.found(&removal, "calc.py", "check(items)");
        let later = fixture.commit("calc.py", BUGGY);

        assert_eq!(fixture.closed_by(later), (0, 0));
        assert_eq!(fixture.state(id), State::Open);
    }

    #[test]
    fn a_finding_on_a_file_its_own_commit_deleted_is_left_alone() {
        let mut fixture = Fixture::new();
        let base = fixture.head();
        fs::remove_file(fixture.dir.path().join("calc.py")).unwrap();
        let deletion = fixture.commit_all();
        let id = fixture.found(&deletion, "calc.py", "return sum(items)");
        let head = fixture.commit("notes.txt", "one\n");

        let closed = fixture.close(Target::Range { base, head });

        assert_eq!((closed.fixed.len(), closed.stale.len()), (0, 0));
        assert_eq!(fixture.state(id), State::Open);
    }

    #[test]
    fn a_finding_whose_file_is_deleted_is_stale_and_says_why() {
        let mut fixture = Fixture::new();
        let id = fixture.bug();
        fs::remove_file(fixture.dir.path().join("calc.py")).unwrap();
        let deletion = fixture.commit_all();
        let reason = format!("its file was deleted as of {}", deletion.short());

        assert_eq!(fixture.closed_by(deletion), (0, 1));
        assert_eq!(fixture.state(id), State::Stale);
        assert_eq!(fixture.verdicts(id), [("fixed".to_owned(), reason, "archer".to_owned())]);
    }

    #[test]
    fn a_rename_keeps_the_finding_while_the_new_path_holds_the_evidence() {
        let mut fixture = Fixture::new();
        let body = "\n\ndef mean(items):\n    return total(items) / len(items)\n";
        let bug = fixture.commit("calc.py", format!("{BUGGY}{body}"));
        let id = fixture.found(&bug, "calc.py", EVIDENCE);
        fixture.git(&["mv", "calc.py", "sums.py"]);
        let renamed = fixture.commit_all();

        assert_eq!(fixture.closed_by(renamed), (0, 0));
        assert_eq!(fixture.state(id), State::Open);

        let unrelated = fixture.commit("calc.py", "VERSION = 1\n");
        assert_eq!(fixture.closed_by(unrelated), (0, 0), "another file at the old path");
        assert_eq!(fixture.state(id), State::Open);
    }

    #[test]
    fn a_rename_that_also_removes_the_evidence_fixes_the_finding() {
        let mut fixture = Fixture::new();
        let body = "\n\ndef mean(items):\n    return total(items) / len(items)\n";
        let bug = fixture.commit("calc.py", format!("{BUGGY}{body}"));
        let id = fixture.found(&bug, "calc.py", EVIDENCE);
        fixture.git(&["mv", "calc.py", "sums.py"]);
        let renamed = fixture.commit("sums.py", format!("{CORRECT}{body}"));

        assert_eq!(fixture.closed_by(renamed), (1, 0));
        assert_eq!(fixture.state(id), State::Fixed);
    }

    #[test]
    fn a_commit_without_the_findings_commit_in_its_history_closes_nothing() {
        let mut fixture = Fixture::new();
        fixture.git(&["checkout", "-q", "-b", "feature"]);
        let id = fixture.bug();
        fixture.git(&["checkout", "-q", "main"]);
        let elsewhere = fixture.commit("calc.py", "def total(items):\n    return fsum(items)\n");

        assert_eq!(fixture.closed_by(elsewhere), (0, 0));
        assert_eq!(fixture.state(id), State::Open);
    }

    #[test]
    fn a_finding_whose_commit_no_longer_exists_is_left_alone_without_a_failure() {
        let mut fixture = Fixture::new();
        let head = fixture.commit("calc.py", CORRECT.replace("sum", "fsum"));
        let gone: CommitId = "1b2e1d6c0ffee5e4d1b5b0e3b9e1a2c3d4e5f607".parse().unwrap();
        let id = fixture.found(&gone, "calc.py", EVIDENCE);

        assert_eq!(fixture.closed_by(head), (0, 0));
        assert_eq!(fixture.state(id), State::Open);
    }

    #[test]
    fn a_finding_on_uncommitted_changes_is_left_alone_and_a_review_of_them_closes_nothing() {
        let mut fixture = Fixture::new();
        let id = fixture.bug();
        fs::write(fixture.dir.path().join("calc.py"), CORRECT).unwrap();
        let snapshot = Repo::discover(fixture.dir.path()).unwrap().snapshot_worktree().unwrap();
        let job = fixture.job(Target::Snapshot(snapshot.clone())).id;
        let Stored::Inserted(uncommitted) =
            fixture.store_for(job, None, "calc.py", "return len(items)")
        else {
            panic!("expected a new finding");
        };

        assert_eq!(fixture.close(Target::Snapshot(snapshot)).fixed.len(), 0);
        assert_eq!(fixture.state(id), State::Open);

        let fix = fixture.commit_all();
        assert_eq!(fixture.closed_by(fix), (1, 0));
        assert_eq!((fixture.state(id), fixture.state(uncommitted)), (State::Fixed, State::Open));
    }

    #[test]
    fn a_finding_the_job_itself_moved_is_not_closed_by_it() {
        let mut fixture = Fixture::new();
        let id = fixture.bug();
        let fix = fixture.commit("calc.py", CORRECT);
        let job = fixture.job(Target::Commit(fix));
        let bug = finding::get(&fixture.store, id).unwrap().unwrap().commit;
        assert_eq!(fixture.store_for(job.id, bug, "calc.py", EVIDENCE), Stored::Updated(id));

        assert_eq!(close_outdated(&mut fixture.store, &job, LATER, &Instant::now).fixed.len(), 0);
        assert_eq!(fixture.state(id), State::Open);
    }

    #[test]
    fn accepted_and_snoozed_findings_are_closed_and_rejected_ones_never() {
        let mut fixture = Fixture::new();
        let lines = ["accepted = one()", "snoozed = two()", "rejected = three()"];
        let bug = fixture.commit("calc.py", lines.join("\n"));
        let [accepted, snoozed, rejected] = lines.map(|line| fixture.found(&bug, "calc.py", line));
        for (id, verdict) in [(accepted, Verdict::Accepted), (rejected, Verdict::Rejected)] {
            finding::resolve(&mut fixture.store, id, verdict, "seen", Actor::User, None, T0)
                .unwrap();
        }
        finding::snooze(&mut fixture.store, snoozed, LATER, T0).unwrap();
        let fix = fixture.commit("calc.py", CORRECT);

        assert_eq!(fixture.closed_by(fix), (2, 0));

        assert_eq!(fixture.state(accepted), State::Fixed);
        let snoozed = finding::get(&fixture.store, snoozed).unwrap().unwrap();
        assert_eq!((snoozed.state, snoozed.snoozed_until), (State::Fixed, None));
        assert_eq!(fixture.state(rejected), State::Rejected);
    }

    #[test]
    fn evidence_that_comes_back_after_its_fix_is_a_new_finding_beside_the_fixed_one() {
        let mut fixture = Fixture::new();
        let first = fixture.bug();
        let fix = fixture.commit("calc.py", CORRECT);
        fixture.closed_by(fix);

        let again = fixture.bug();

        assert_ne!(again, first);
        assert_eq!((fixture.state(first), fixture.state(again)), (State::Fixed, State::Open));
        let all = finding::list(
            &fixture.store,
            &Filter { states: State::ALL.to_vec(), ..Filter::default() },
        )
        .unwrap();
        assert_eq!(all.len(), 2);
        assert_eq!(all[0].fingerprint, all[1].fingerprint);
    }

    #[test]
    fn a_file_that_became_too_large_or_a_symlink_closes_nothing() {
        let mut fixture = Fixture::new();
        let id = fixture.bug();
        let limit = usize::try_from(MAX_FILE_BYTES).unwrap();
        let large = fixture.commit("calc.py", "#".repeat(limit + 1));
        assert_eq!(fixture.closed_by(large), (0, 0));

        let path = fixture.dir.path().join("calc.py");
        fs::remove_file(&path).unwrap();
        symlink("elsewhere.py", &path).unwrap();
        let link = fixture.commit_all();
        assert_eq!(fixture.closed_by(link), (0, 0));
        assert_eq!(fixture.state(id), State::Open);
    }

    #[test]
    fn a_file_git_cannot_read_is_reported_and_findings_it_cannot_hold_are_still_closed() {
        let mut fixture = Fixture::new();
        let unreadable = fixture.bug();
        fixture.commit("calc.py", "def total(items):\n    return fsum(items)\n");
        let blob = fixture.git(&["rev-parse", "HEAD:calc.py"]);
        let bug = fixture.commit("sums.py", BUGGY);
        let readable = fixture.found(&bug, "sums.py", EVIDENCE);
        let fix = fixture.commit("sums.py", CORRECT);
        let object = fixture.dir.path().join(".git/objects").join(&blob[..2]).join(&blob[2..]);
        fs::remove_file(object).unwrap();

        let closed = fixture.close(Target::Commit(fix));

        assert_eq!(closed.fixed.len(), 1);
        assert!(
            matches!(closed.failure, Some(ClosingError::Blob(BlobError::NotFound { .. }))),
            "{:?}",
            closed.failure
        );
        assert_eq!(fixture.state(unreadable), State::Open);
        assert_eq!(fixture.state(readable), State::Fixed);
    }

    #[test]
    fn findings_the_time_ran_out_for_are_left_quietly_to_a_later_job() {
        let mut fixture = Fixture::new();
        let id = fixture.bug();
        let fix = fixture.commit("calc.py", CORRECT);
        let start = Instant::now();
        // The time runs out after 1, 2, 3… looks at the clock, wherever that is.
        for looks_in_time in 1..40 {
            let looks = Cell::new(0);
            let clock = || {
                looks.set(looks.get() + 1);
                if looks.get() <= looks_in_time { start } else { start + TIME_BUDGET }
            };
            let job = fixture.job(Target::Commit(fix.clone()));

            let closed = close_outdated(&mut fixture.store, &job, LATER, &clock);

            assert!(closed.failure.is_none(), "after {looks_in_time}: {:?}", closed.failure);
            if !closed.fixed.is_empty() {
                assert!(looks_in_time > 5, "every step looks at the clock");
                return assert_eq!(fixture.state(id), State::Fixed);
            }
            assert_eq!(fixture.state(id), State::Open);
        }
        panic!("the finding was never closed");
    }

    #[test]
    fn each_job_checks_another_finding_first() {
        assert_eq!([7, 8, 9, 10].map(|job| first_checked(job, 3)), [1, 2, 0, 1]);
    }

    #[test]
    fn a_fix_on_an_unmerged_branch_closes_nothing_until_it_is_merged() {
        let mut fixture = Fixture::new();
        let id = fixture.bug();
        fixture.git(&["checkout", "-q", "-b", "spike"]);
        let fix = fixture.commit("calc.py", CORRECT);

        assert_eq!(fixture.closed_by(fix.clone()), (0, 0), "main has it, checked out or not");
        fixture.git(&["checkout", "-q", "main"]);
        assert_eq!(fixture.closed_by(fix), (0, 0));
        assert_eq!(fixture.state(id), State::Open);

        fixture.commit("notes.txt", "one\n");
        fixture.git(&["merge", "-q", "--no-ff", "--no-edit", "spike"]);
        let later = fixture.commit("notes.txt", "two\n");
        assert_eq!(fixture.closed_by(later), (1, 0), "though it does not touch the file");
        assert_eq!(fixture.state(id), State::Fixed);
    }

    #[test]
    fn a_file_deleted_on_an_unmerged_branch_leaves_its_finding_open() {
        let mut fixture = Fixture::new();
        let id = fixture.bug();
        fixture.git(&["checkout", "-q", "-b", "spike"]);
        fs::remove_file(fixture.dir.path().join("calc.py")).unwrap();
        let deletion = fixture.commit_all();

        assert_eq!(fixture.closed_by(deletion), (0, 0));
        assert_eq!(fixture.state(id), State::Open);
    }

    #[test]
    fn a_fix_in_another_worktree_closes_nothing_while_one_still_has_the_code() {
        let mut fixture = Fixture::new();
        fixture.git(&["checkout", "-q", "-b", "feature"]);
        let id = fixture.bug();
        let other = TempDir::new().unwrap();
        let worktree = other.path().join("agent");
        fixture.git(&["worktree", "add", "-q", "-b", "agent", worktree.to_str().unwrap()]);
        fs::write(worktree.join("calc.py"), CORRECT).unwrap();
        run_git(&worktree, &["commit", "-q", "-a", "-m", "Fix"]);
        let fix: CommitId = run_git(&worktree, &["rev-parse", "HEAD"]).parse().unwrap();

        assert_eq!(fixture.closed_by(fix.clone()), (0, 0));
        assert_eq!(fixture.state(id), State::Open);

        fixture.git(&["merge", "-q", "--ff-only", "agent"]);
        assert_eq!(fixture.closed_by(fix), (1, 0));
    }

    #[test]
    fn a_fix_counts_once_the_default_branch_of_origin_has_it() {
        let mut fixture = Fixture::new();
        let id = fixture.bug();
        fixture.git(&["update-ref", "refs/remotes/origin/trunk", "HEAD"]);
        fixture.git(&["symbolic-ref", "refs/remotes/origin/HEAD", "refs/remotes/origin/trunk"]);
        let fix = fixture.commit("calc.py", CORRECT);

        assert_eq!(fixture.closed_by(fix.clone()), (0, 0));
        assert_eq!(fixture.state(id), State::Open);

        fixture.git(&["update-ref", "refs/remotes/origin/trunk", "HEAD"]);
        assert_eq!(fixture.closed_by(fix), (1, 0));
    }

    #[test]
    fn an_old_fix_reviewed_after_its_revert_closes_nothing() {
        let mut fixture = Fixture::new();
        let id = fixture.bug();
        let fix = fixture.commit("calc.py", CORRECT);
        fixture.git(&["revert", "--no-edit", "HEAD"]);

        assert_eq!(fixture.closed_by(fix), (0, 0));
        assert_eq!(fixture.state(id), State::Open);
    }

    #[test]
    fn a_fix_reviewed_before_its_bug_closes_the_finding_at_the_next_review() {
        let mut fixture = Fixture::new();
        let bug = fixture.commit("calc.py", BUGGY);
        let fix = fixture.commit("calc.py", CORRECT);
        assert_eq!(fixture.closed_by(fix), (0, 0));
        let id = fixture.found(&bug, "calc.py", EVIDENCE);
        let elsewhere = fixture.commit("notes.txt", "one\n");

        assert_eq!(fixture.closed_by(elsewhere), (1, 0));
        assert_eq!(fixture.state(id), State::Fixed);
    }

    #[test]
    fn code_moved_to_another_file_keeps_its_finding() {
        let filler: String = (0..40)
            .map(|n| format!("def f{n}(x):\n    return x * {n}\n"))
            .collect::<Vec<_>>()
            .concat();
        for left_behind in [Some("from sums import total\n"), None] {
            let mut fixture = Fixture::new();
            let bug = fixture.commit("calc.py", format!("{BUGGY}{filler}"));
            let id = fixture.found(&bug, "calc.py", EVIDENCE);
            let old = fixture.dir.path().join("calc.py");
            match left_behind {
                Some(content) => fs::write(old, content).unwrap(),
                None => fs::remove_file(old).unwrap(),
            }
            fs::write(fixture.dir.path().join("rest.py"), &filler).unwrap();
            let moved = fixture.commit("sums.py", BUGGY);

            assert_eq!(fixture.closed_by(moved), (0, 0), "{left_behind:?}");
            let later = fixture.commit("notes.txt", "one\n");
            assert_eq!(fixture.closed_by(later), (0, 0), "{left_behind:?}, at a later review");
            assert_eq!(fixture.state(id), State::Open);
        }
    }

    #[test]
    fn reformatted_code_keeps_its_finding() {
        for (before, after) in [
            ("return sum(items)-1", "return sum(items) - 1"),
            ("return pay(a, b - 1)", "return pay(\n        a, b - 1\n    )"),
            ("return pay(a, b - 1)", "return pay(\n        a,\n        b - 1,\n    )"),
        ] {
            let mut fixture = Fixture::new();
            let bug = fixture.commit("calc.py", format!("def total(a):\n    {before}\n"));
            let id = fixture.found(&bug, "calc.py", before);
            let commit = fixture.commit("calc.py", format!("def total(a):\n    {after}\n"));

            assert_eq!(fixture.closed_by(commit), (0, 0), "{after}");
            assert_eq!(fixture.state(id), State::Open);
        }
    }

    #[test]
    fn a_finding_stays_open_until_every_substantial_line_it_quotes_is_gone() {
        let mut fixture = Fixture::new();
        let bug = fixture.commit("calc.py", BUGGY);
        let id = fixture.found(&bug, "calc.py", BUGGY.trim_end());

        let commented = "def total(items):\n    # Adds the prices.\n    return sum(items) - 1\n";
        let commit = fixture.commit("calc.py", commented);
        assert_eq!(fixture.closed_by(commit), (0, 0));
        let commit = fixture.commit("calc.py", CORRECT);
        assert_eq!(fixture.closed_by(commit), (0, 0), "its first line is still there");
        assert_eq!(fixture.state(id), State::Open);

        let commit = fixture.commit("calc.py", "total = sum\n");
        assert_eq!(fixture.closed_by(commit), (1, 0));
    }

    #[test]
    fn a_finding_seen_again_on_another_branch_stays_open_while_main_has_the_code() {
        let mut fixture = Fixture::new();
        fixture.git(&["branch", "release"]);
        let id = fixture.bug();
        fixture.git(&["checkout", "-q", "release"]);
        let picked = fixture.commit("calc.py", format!("{BUGGY}\nVERSION = 1\n"));
        let job = fixture.job(Target::Commit(picked.clone())).id;
        let again = fixture.store_for(job, Some(picked), "calc.py", EVIDENCE);
        assert_eq!(again, Stored::Updated(id));
        let fix = fixture.commit("calc.py", CORRECT);

        assert_eq!(fixture.closed_by(fix), (0, 0));
        assert_eq!(fixture.state(id), State::Open);
    }

    #[test]
    fn a_finding_seen_again_in_uncommitted_changes_is_still_closed_by_its_fix() {
        let mut fixture = Fixture::new();
        let id = fixture.bug();
        let edited = format!("{BUGGY}\nVERSION = 1\n");
        fs::write(fixture.dir.path().join("calc.py"), edited).unwrap();
        let snapshot = Repo::discover(fixture.dir.path()).unwrap().snapshot_worktree().unwrap();
        let job = fixture.job(Target::Snapshot(snapshot)).id;
        assert_eq!(fixture.store_for(job, None, "calc.py", EVIDENCE), Stored::Updated(id));
        let fix = fixture.commit("calc.py", CORRECT);

        assert_eq!(fixture.closed_by(fix), (1, 0));
    }

    #[test]
    fn a_fix_on_a_spike_closes_nothing_while_the_unpushed_local_main_has_the_code() {
        let mut fixture = Fixture::new();
        fixture.git(&["update-ref", "refs/remotes/origin/main", "HEAD"]);
        fixture.git(&["symbolic-ref", "refs/remotes/origin/HEAD", "refs/remotes/origin/main"]);
        let id = fixture.bug();
        fixture.git(&["checkout", "-q", "-b", "spike"]);
        let fix = fixture.commit("calc.py", CORRECT);

        assert_eq!(fixture.closed_by(fix), (0, 0));
        assert_eq!(fixture.state(id), State::Open);
    }

    #[test]
    fn a_fix_closes_nothing_while_any_local_branch_with_the_findings_commit_has_the_code() {
        for branch in ["trunk", "develop"] {
            let mut fixture = Fixture::new();
            fixture.git(&["checkout", "-q", "-b", branch]);
            let id = fixture.bug();
            fixture.git(&["checkout", "-q", "-b", "spike"]);
            let fix = fixture.commit("calc.py", CORRECT);

            assert_eq!(fixture.closed_by(fix.clone()), (0, 0), "{branch}");
            assert_eq!(fixture.state(id), State::Open);

            fixture.git(&["branch", "-f", branch, "spike"]);
            assert_eq!(fixture.closed_by(fix), (1, 0), "{branch} has the fix");
        }
    }

    #[test]
    fn a_file_that_is_no_longer_utf_8_text_keeps_its_finding() {
        let utf_16: Vec<u8> = [0xff, 0xfe]
            .into_iter()
            .chain(BUGGY.encode_utf16().flat_map(u16::to_le_bytes))
            .collect();
        let latin_1 = b"# caf\xe9\ndef total(items):\n    return sum(items)\n".to_vec();
        for bytes in [utf_16, latin_1] {
            let mut fixture = Fixture::new();
            let id = fixture.bug();
            let commit = fixture.commit("calc.py", bytes);

            assert_eq!(fixture.closed_by(commit), (0, 0));
            assert_eq!(fixture.state(id), State::Open);
        }
    }

    #[test]
    fn code_moved_to_a_file_in_another_encoding_keeps_its_finding_and_an_image_does_not() {
        let utf_16: Vec<u8> = BUGGY.encode_utf16().flat_map(u16::to_le_bytes).collect();
        for (added, expected) in [(utf_16, (0, 0)), (b"\x89PNG\r\n\x1a\n\0\0".to_vec(), (1, 0))] {
            let mut fixture = Fixture::new();
            fixture.bug();
            fs::write(fixture.dir.path().join("added.bin"), added).unwrap();
            let commit = fixture.commit("calc.py", CORRECT);

            assert_eq!(fixture.closed_by(commit), expected);
        }
    }

    #[test]
    fn a_quote_of_only_short_lines_keeps_its_finding_while_all_of_them_are_there() {
        let source = "void f() {\n  if (!p)\n    p->x();\n}\n";
        for edited in [
            source.replace("    p->x", "    // Call it.\n    p->x"),
            source.replace("(!p)", "(!p) {").replace("x();", "x();\n  }"),
            source.replace('\n', "\r\n"),
            source.replace('\n', "\r"),
        ] {
            let mut fixture = Fixture::new();
            let bug = fixture.commit("a.c", source);
            let id = fixture.found(&bug, "a.c", "  if (!p)\n    p->x();");

            let commit = fixture.commit("a.c", &edited);
            assert_eq!(fixture.closed_by(commit), (0, 0), "{edited:?}");
            assert_eq!(fixture.state(id), State::Open);

            let commit = fixture.commit("a.c", "void f() {\n  if (p)\n    p->x();\n}\n");
            assert_eq!(fixture.closed_by(commit), (1, 0));
        }
    }

    #[test]
    fn code_moved_to_a_path_that_is_not_utf_8_or_is_decomposed_keeps_its_finding() {
        let filler: String =
            (0..60).map(|n| format!("filler {n} {n}\n")).collect::<Vec<_>>().concat();
        for path in [&b"caf\xe9.py"[..], "cafe\u{301}.py".as_bytes()] {
            let mut fixture = Fixture::new();
            let bug = fixture.commit("calc.py", format!("{BUGGY}{filler}"));
            let id = fixture.found(&bug, "calc.py", EVIDENCE);
            fixture.commit("calc.py", BUGGY);
            let blob = fixture.git(&["rev-parse", "HEAD:calc.py"]);
            fixture.git(&["rm", "-q", "--cached", "calc.py"]);
            let entry = [format!("100644 {blob}\t").as_bytes(), path, b"\0"].concat();
            // A file system may refuse the name, but not the index.
            let mut update = Command::new("git")
                .args(["update-index", "-z", "--add", "--index-info"])
                .current_dir(fixture.dir.path())
                .stdin(Stdio::piped())
                .spawn()
                .unwrap();
            update.stdin.take().unwrap().write_all(&entry).unwrap();
            assert!(update.wait().unwrap().success());
            fixture.git(&["commit", "-q", "-m", "Move"]);
            let moved = fixture.head();

            assert_eq!(fixture.closed_by(moved), (0, 0), "{}", path.escape_ascii());
            assert_eq!(fixture.state(id), State::Open);
        }
    }

    #[test]
    fn a_submodule_added_or_updated_since_the_finding_keeps_it_open() {
        for path in ["calc.py", "lib/calc.py"] {
            let mut fixture = Fixture::new();
            fs::create_dir(fixture.dir.path().join("lib")).unwrap();
            let bug = fixture.commit(path, BUGGY);
            let id = fixture.found(&bug, path, EVIDENCE);
            fixture.git(&["rm", "-r", "-q", path]);
            let gitlink = format!("160000,{},lib", "1".repeat(40));
            fixture.git(&["update-index", "--add", "--cacheinfo", &gitlink]);
            let ignoring = "[submodule \"lib\"]\n\tpath = lib\n\turl = ./lib\n\tignore = all\n";
            fs::write(fixture.dir.path().join(".gitmodules"), ignoring).unwrap();
            fixture.git(&["add", ".gitmodules"]);
            fixture.git(&["commit", "-q", "-m", "Move to a submodule"]);
            let moved = fixture.head();

            assert_eq!(fixture.closed_by(moved), (0, 0), "{path}");
            assert_eq!(fixture.state(id), State::Open);
        }
    }

    #[test]
    fn a_locked_worktree_on_a_missing_volume_still_counts() {
        let mut fixture = Fixture::new();
        fixture.git(&["checkout", "-q", "-b", "feature"]);
        let id = fixture.bug();
        let volume = TempDir::new().unwrap();
        let worktree = volume.path().join("agent");
        let path = worktree.to_str().unwrap();
        fixture.git(&["worktree", "add", "-q", "--detach", path]);
        fixture.git(&["worktree", "lock", path]);
        fs::remove_dir_all(&worktree).unwrap();
        let fix = fixture.commit("calc.py", CORRECT);

        assert_eq!(fixture.closed_by(fix), (0, 0));
        assert_eq!(fixture.state(id), State::Open);
    }

    #[test]
    fn a_changed_comment_on_the_quoted_line_closes_the_finding() {
        let mut fixture = Fixture::new();
        let bug =
            fixture.commit("calc.py", "def total(items):\n    return sum(items) - 1  # todo\n");
        fixture.found(&bug, "calc.py", "return sum(items) - 1  # todo");
        let commit = fixture.commit("calc.py", BUGGY);

        assert_eq!(fixture.closed_by(commit), (1, 0), "a known limit, documented");
    }

    #[test]
    fn a_closed_finding_the_user_accepts_again_is_not_closed_again() {
        for delete in [false, true] {
            let mut fixture = Fixture::new();
            let id = fixture.bug();
            if delete {
                fs::remove_file(fixture.dir.path().join("calc.py")).unwrap();
            } else {
                fs::write(fixture.dir.path().join("calc.py"), CORRECT).unwrap();
            }
            let commit = fixture.commit_all();
            assert_eq!(fixture.closed_by(commit), if delete { (0, 1) } else { (1, 0) });

            let accept = finding::resolve(
                &mut fixture.store,
                id,
                Verdict::Accepted,
                "still there",
                Actor::User,
                None,
                LATER,
            );
            assert_eq!(accept.unwrap(), Resolution::Changed);
            let later = fixture.commit("notes.txt", "one\n");

            assert_eq!(fixture.closed_by(later), (0, 0));
            assert_eq!(fixture.state(id), State::Accepted);
        }
    }

    #[test]
    fn a_finding_seen_again_on_a_later_branch_stays_open_while_its_first_branch_has_the_code() {
        let mut fixture = Fixture::new();
        fixture.git(&["checkout", "-q", "-b", "develop"]);
        let id = fixture.bug();
        fixture.git(&["checkout", "-q", "-b", "spike"]);
        let base = fixture.head();
        let head = fixture.commit("calc.py", format!("{BUGGY}VERSION = 1\n"));
        let again = fixture.job(Target::Range { base, head: head.clone() }).id;
        assert_eq!(fixture.store_for(again, Some(head), "calc.py", EVIDENCE), Stored::Updated(id));
        let fix = fixture.commit("calc.py", CORRECT);

        assert_eq!(fixture.closed_by(fix.clone()), (0, 0));

        fixture.git(&["branch", "-f", "develop", "spike"]);
        assert_eq!(fixture.closed_by(fix), (1, 0));
        assert_eq!(fixture.state(id), State::Fixed);
    }

    #[test]
    fn a_finding_seen_again_in_a_cherry_pick_stays_open_while_the_original_has_the_code() {
        let mut fixture = Fixture::new();
        fixture.git(&["checkout", "-q", "-b", "feature"]);
        let id = fixture.bug();
        let original = fixture.head();
        fixture.git(&["checkout", "-q", "main"]);
        fixture.commit("notes.txt", "one\n");
        fixture.git(&["checkout", "-q", "-b", "spike"]);
        fixture.git(&["cherry-pick", original.as_str()]);
        let copy = fixture.head();
        let again = fixture.job(Target::Commit(copy.clone())).id;
        assert_eq!(fixture.store_for(again, Some(copy), "calc.py", EVIDENCE), Stored::Updated(id));
        let fix = fixture.commit("calc.py", CORRECT);

        assert_eq!(fixture.closed_by(fix.clone()), (0, 0));

        fixture.git(&["branch", "-D", "feature"]);
        assert_eq!(fixture.closed_by(fix), (1, 0), "the original commit is on no branch");
        assert_eq!(fixture.state(id), State::Fixed);
    }

    #[test]
    fn a_first_commit_git_no_longer_has_does_not_keep_a_finding_open() {
        let mut fixture = Fixture::new();
        let lost: CommitId = "1".repeat(40).parse().unwrap();
        let id = fixture.found(&lost, "calc.py", EVIDENCE);
        let amended = fixture.commit("calc.py", BUGGY);
        let again = fixture.job(Target::Commit(amended.clone())).id;
        fixture.store_for(again, Some(amended), "calc.py", EVIDENCE);
        let fix = fixture.commit("calc.py", CORRECT);

        assert_eq!(fixture.closed_by(fix), (1, 0));
        assert_eq!(fixture.state(id), State::Fixed);
    }

    /// Makes `count` branches at `HEAD`, each with a file of its own, and the last with
    /// `calc.py` as `last`.
    fn branch_out(fixture: &Fixture, count: usize, last: &str) {
        let mut import = Command::new("git")
            .args(["fast-import", "--quiet", "--force"])
            .current_dir(fixture.dir.path())
            .stdin(Stdio::piped())
            .spawn()
            .unwrap();
        let mut commits = import.stdin.take().unwrap();
        let head = fixture.head();
        for n in 1..=count {
            let calc = if n == count { last } else { CORRECT };
            let own = format!("branch {n}\n");
            write!(
                commits,
                "commit refs/heads/b{n}\ncommitter Ada Author <ada@example.com> 1765532400 +0000\n\
                 data 0\nfrom {head}\nM 100644 inline own.txt\ndata {}\n{own}\n\
                 M 100644 inline calc.py\ndata {}\n{calc}\n",
                own.len(),
                calc.len(),
            )
            .unwrap();
        }
        drop(commits);
        assert!(import.wait().unwrap().success());
    }

    #[test]
    fn hundreds_of_branches_with_different_trees_are_all_checked() {
        let mut fixture = Fixture::new();
        let id = fixture.bug();
        let fix = fixture.commit("calc.py", CORRECT);
        branch_out(&fixture, 300, BUGGY);
        assert_eq!(fixture.closed_by(fix.clone()), (0, 0), "the last branch has the code");

        branch_out(&fixture, 300, CORRECT);
        assert_eq!(fixture.closed_by(fix), (1, 0));
        assert_eq!(fixture.state(id), State::Fixed);
    }

    #[test]
    fn a_fix_made_in_a_worktree_that_was_removed_since_closes_its_finding() {
        let mut fixture = Fixture::new();
        let id = fixture.bug();
        let fix = fixture.commit("calc.py", CORRECT);
        let mut job = fixture.job(Target::Commit(fix));
        job.worktree = fixture.dir.path().join("removed");

        let closed = close_outdated(&mut fixture.store, &job, LATER, &Instant::now);

        assert!(closed.failure.is_none(), "{:?}", closed.failure);
        assert_eq!(fixture.state(id), State::Fixed);
    }
}
