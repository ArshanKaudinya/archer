//! Typed access to git, run through the `git` command.
//!
//! git is found once per process on Archer's own `PATH`, in a folder given as an absolute
//! path, and outside the repository it works on, which could otherwise plant a `git` of its
//! own there. It never fetches: in a partial clone a missing object stays missing.

mod files;
mod grep;
mod history;
mod tips;

use std::collections::{HashMap, HashSet};
use std::ffi::{OsStr, OsString};
use std::fmt;
use std::fs::{self, File, OpenOptions};
use std::io;
use std::ops::ControlFlow;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus, Output, Stdio};
use std::str::FromStr;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

pub(crate) use files::{Blob, BlobError, BlobId, BlobReader, TreeFile, TreeFiles};
#[cfg(test)]
pub(crate) use grep::TreeLine;
pub(crate) use grep::{WordMatches, WordSearch};
pub(crate) use history::{LineHistoryError, PastCommit};
pub(crate) use tips::{ChangedEntry, EntryKind};

use crate::process::{self, Failure, Limits, Sink};
use crate::truncate::{self, CUT_MARK};

const STDERR_LIMIT: usize = 2048;

/// How long one git command may run.
const TIME_LIMIT: Duration = Duration::from_secs(60);

pub(crate) fn time_limit() -> Duration {
    TIME_LIMIT
}

const TEMPORARY_INDEX_PREFIX: &str = "archer-temporary-index";
const EMPTY_WORKTREE_PREFIX: &str = "archer-empty-worktree";
const GENERATED_ATTRIBUTE: &str = "linguist-generated";

/// The ref that holds Archer's notes, one per reviewed commit. Archer writes only this ref.
pub(crate) const ARCHER_NOTES_REF: &str = "refs/notes/archer";

/// Variables that point git at a repository other than its working directory. An engine
/// started from inside a git hook would otherwise inherit them and act on the wrong repository.
pub(crate) const REPOSITORY_ENV_VARS: &[&str] = &[
    "GIT_ALTERNATE_OBJECT_DIRECTORIES",
    "GIT_ATTR_SOURCE",
    "GIT_COMMON_DIR",
    "GIT_DIR",
    "GIT_INDEX_FILE",
    "GIT_NAMESPACE",
    "GIT_OBJECT_DIRECTORY",
    "GIT_PREFIX",
    "GIT_WORK_TREE",
];

/// Makes git refuse a folder that is itself a git directory, whose config may name commands,
/// unless a `.git` leads there. A clone can commit such a folder but never a `.git`. Git
/// before 2.38 ignores this, so [`discovery_git`] refuses one too.
const REFUSE_UNNAMED_GIT_DIRECTORY: [&str; 2] = ["-c", "safe.bareRepository=explicit"];

/// Keeps git from running hooks, as writing an index or a note otherwise does:
/// `core.hooksPath` may name a folder the repository commits.
const NO_HOOKS: [&str; 2] = ["-c", "core.hooksPath=/dev/null"];

/// Variables that change how git reads pathspecs, which [`Repo::diff`] writes with magic.
const PATHSPEC_ENV_VARS: &[&str] =
    &["GIT_GLOB_PATHSPECS", "GIT_ICASE_PATHSPECS", "GIT_LITERAL_PATHSPECS", "GIT_NOGLOB_PATHSPECS"];

/// The line that starts each file of a diff, after the newline that ends the one before.
const FILE_HEADER: &[u8] = b"\ndiff --git ";

const DIFF_FLAGS: &[&str] = &[
    "--no-color",
    "--no-ext-diff",
    "--no-textconv",
    "--src-prefix=a/",
    "--dst-prefix=b/",
    "--submodule=short",
    "--function-context",
    // Code a small gap would hide may decide whether the change beside it is right.
    "--inter-hunk-context=10",
];

/// How many files, added and deleted, git compares the contents of to pair them as renames,
/// whatever `diff.renameLimit` says: the time that takes grows with the square of the files.
/// Files moved unchanged, or under a name of their own, are paired however many there are.
const RENAME_LIMIT: &str = "-l400";

/// How long git may take to list or print a change. Comparing [`RENAME_LIMIT`] files of 14 KB
/// takes it 1 s, of 100 KB 6 s, and of 270 KB about a minute.
const DIFF_TIME_LIMIT: Duration = Duration::from_secs(30);

/// Why a git operation failed.
#[derive(Debug, thiserror::Error)]
pub enum GitError {
    /// The path is not a directory inside a git worktree that git will work in.
    #[error("{} {reason}", path.display())]
    NotARepository {
        /// The path that was checked.
        path: PathBuf,
        /// Why git cannot use it.
        reason: NotARepositoryReason,
    },
    /// No `git` executable is in a folder of `PATH` given as an absolute path and outside
    /// the repository.
    #[error(
        "could not find git: install it, and put its folder on PATH as an absolute path \
         outside the repository"
    )]
    GitNotFound,
    /// Git ran but reported a failure.
    #[error("`{command}` failed with {status}: {stderr}")]
    CommandFailed {
        /// The command line that was run.
        command: String,
        /// How git exited.
        status: ExitStatus,
        /// Git's error output, trimmed and shortened.
        stderr: String,
    },
    /// Git ran past its time limit and was stopped.
    #[error("git did not finish within {limit:?} and was stopped: `{command}`")]
    TimedOut {
        /// The command line that was run.
        command: String,
        /// Its time limit.
        limit: Duration,
    },
    /// Git succeeded but printed something Archer cannot parse.
    #[error(
        "`{command}` printed output Archer did not expect ({detail}); check that git is up to date, and report this if it is"
    )]
    UnexpectedOutput {
        /// The command line that was run.
        command: String,
        /// What was wrong with the output.
        detail: String,
    },
    /// The revision or object id does not name anything usable in this repository.
    #[error(
        "`{rev}` does not name a commit or tree in this repository; check the name, or fetch it first"
    )]
    UnknownRevision {
        /// The revision or object id as given.
        rev: String,
    },
    /// Two commits share no history, so the changes between them cannot be told apart.
    #[error(
        "`{base}` and `{head}` share no history, so Archer cannot tell which changes `{head}` \
         made; review its commits one at a time instead"
    )]
    NoMergeBase {
        /// The older side of the range.
        base: String,
        /// The newer side of the range.
        head: String,
    },
    /// Git reported a path that is not valid UTF-8.
    #[error(
        "{} is not a valid UTF-8 path; Archer needs UTF-8 paths, so rename or move the repository",
        path.display()
    )]
    NonUtf8Path {
        /// The path, with invalid bytes replaced.
        path: PathBuf,
    },
    /// A file operation around a git command failed.
    #[error("could not {action} {}: {source}", path.display())]
    Io {
        /// What was being done, phrased to follow "could not".
        action: &'static str,
        /// The file or directory involved.
        path: PathBuf,
        /// The underlying error.
        #[source]
        source: io::Error,
    },
}

/// Why a path cannot be used as a git worktree.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NotARepositoryReason {
    /// The path is not inside any git repository, or does not exist.
    Outside,
    /// The path is in a git directory rather than a worktree: a `.git`, a bare repository,
    /// or a folder of a clone laid out as one.
    InsideGitDirectory,
    /// The repository belongs to another user, so git refuses to use it.
    DubiousOwnership,
}

impl NotARepositoryReason {
    fn from_stderr(stderr: &str) -> Option<Self> {
        if stderr.contains("not a git repository") {
            Some(Self::Outside)
        } else if stderr.contains("must be run in a work tree")
            || stderr.contains("cannot use bare repository")
        {
            Some(Self::InsideGitDirectory)
        } else if stderr.contains("dubious ownership") {
            Some(Self::DubiousOwnership)
        } else {
            None
        }
    }
}

impl fmt::Display for NotARepositoryReason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Outside => "is not a directory inside a git worktree; run Archer from inside one",
            Self::InsideGitDirectory => {
                "is in a git directory, such as a bare repository or a folder laid out as one, \
                 not in a worktree; run Archer from a worktree, outside that folder"
            }
            Self::DubiousOwnership => {
                "is in a repository owned by another user, so git refuses to use it; if you \
                 trust it, run `git config --global --add safe.directory <its top-level directory>`"
            }
        })
    }
}

/// A string that is not a full git object id.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("`{value}` is not a git object id: expected 40 or 64 lowercase hexadecimal characters")]
pub struct InvalidObjectId {
    value: String,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
struct ObjectId(String);

impl FromStr for ObjectId {
    type Err = InvalidObjectId;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let is_lower_hex = s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'));
        if matches!(s.len(), 40 | 64) && is_lower_hex {
            Ok(Self(s.to_owned()))
        } else {
            Err(InvalidObjectId { value: s.to_owned() })
        }
    }
}

/// The full id of a commit: 40 (SHA-1) or 64 (SHA-256) lowercase hex characters.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct CommitId(ObjectId);

/// How many leading characters of a commit id name it on one line, as `git log --oneline`
/// does in a small repository.
const SHORT_ID_CHARS: usize = 7;

impl CommitId {
    /// The id as lowercase hex.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0.0
    }

    /// The first 7 characters of the id, which name it on one line.
    #[must_use]
    pub fn short(&self) -> &str {
        self.as_str().get(..SHORT_ID_CHARS).unwrap_or(self.as_str())
    }
}

impl FromStr for CommitId {
    type Err = InvalidObjectId;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        s.parse().map(Self)
    }
}

impl fmt::Display for CommitId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// The full id of a tree: 40 (SHA-1) or 64 (SHA-256) lowercase hex characters.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) struct TreeId(ObjectId);

impl TreeId {
    /// The id as lowercase hex.
    #[must_use]
    pub(crate) fn as_str(&self) -> &str {
        &self.0.0
    }
}

impl FromStr for TreeId {
    type Err = InvalidObjectId;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        s.parse().map(Self)
    }
}

impl fmt::Display for TreeId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// The parts of a commit a review needs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommitInfo {
    /// The commit itself.
    id: CommitId,
    /// Parent commits, first parent first. Empty for a root commit.
    pub(crate) parents: Vec<CommitId>,
    /// The author's name as recorded in the commit.
    author_name: String,
    /// When the commit was authored, in Unix milliseconds.
    author_time_ms: i64,
    /// When the commit was made, in Unix milliseconds. Unlike the author time, an amend or
    /// a rebase moves it.
    pub committer_time_ms: i64,
    /// The first paragraph of the message, joined onto one line.
    pub subject: String,
    /// The rest of the message, without trailing whitespace.
    pub(crate) body: String,
}

/// Which change to diff.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum DiffSpec {
    /// One commit against its first parent, or against nothing for a root commit.
    Commit(CommitId),
    /// The changes `head` made since it diverged from `base`: the merge base of the two
    /// against `head`, so that exactly the commits reachable from `head` and not from `base`
    /// are covered.
    Range {
        /// The older side.
        base: CommitId,
        /// The newer side.
        head: CommitId,
    },
    /// A merge commit against one of its parents.
    Merge {
        /// The parent.
        parent: CommitId,
        /// The merge commit.
        merge: CommitId,
    },
    /// A snapshot's tree against the commit it was taken on, or against the empty tree
    /// if it was taken before the first commit.
    Snapshot(Snapshot),
}

/// How a file a change moves is shown.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Renames {
    /// As one file with two paths, which git finds by comparing the contents of files, at
    /// most as many as [`RENAME_LIMIT`] says.
    Paired,
    /// As one file deleted and another added, which takes no comparing.
    Apart,
}

/// What to list or print: a change, and how its renames are shown. A listing and a diff of
/// the same one name the same files.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Diffed<'a> {
    pub(crate) spec: &'a DiffSpec,
    pub(crate) renames: Renames,
}

/// A file a change touches, as `git diff --name-status` lists it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct DiffPath {
    /// Its path before the change; `None` for an added file.
    pub(crate) old_path: Option<String>,
    /// Its path after the change; `None` for a deleted file.
    pub(crate) new_path: Option<String>,
}

impl DiffPath {
    /// The path the file has after the change, or its old path if it was deleted.
    pub(crate) fn path(&self) -> &str {
        self.new_path.as_deref().or(self.old_path.as_deref()).unwrap_or_default()
    }
}

/// How [`Repo::diff`] shows a file git takes for binary.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Content {
    /// As binary, without its lines.
    AsGitSays,
    /// As text, whatever `.gitattributes` and its size say.
    Text,
}

/// What [`Repo::diff`] read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct DiffText {
    /// The files git printed whole, in its order.
    pub(crate) text: String,
    /// Whether git was stopped at the limit, so that the files after `text` were not read.
    pub(crate) cut: bool,
    /// When git was stopped, the start of the file it was printing, up to the end of its
    /// last whole line; otherwise empty.
    pub(crate) unfinished: String,
}

/// A tree loaded into a temporary index, so that git reads the `.gitattributes` of that
/// tree rather than the worktree's. The index is removed when this is dropped.
#[derive(Debug)]
pub(crate) struct Attributes {
    index: TemporaryIndex,
}

/// The worktree recorded as a tree, together with the `HEAD` it was taken against.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Snapshot {
    /// `HEAD` when the snapshot was taken, or `None` while `HEAD` was unborn.
    pub(crate) base: Option<CommitId>,
    /// Every file in the worktree at that moment.
    pub(crate) tree: TreeId,
}

/// One git worktree and the repository it belongs to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Repo {
    worktree: PathBuf,
    common_dir: PathBuf,
}

impl Repo {
    /// Finds the worktree that contains `path`.
    ///
    /// # Errors
    ///
    /// [`GitError::NotARepository`] when `path` is not a directory inside a git worktree,
    /// or another [`GitError`] when git cannot be run.
    pub fn discover(path: &Path) -> Result<Self, GitError> {
        let mut command =
            discovery_git(path, &["rev-parse", "--show-toplevel", "--git-common-dir"])?;
        let output = discovery_output(path, &mut command)?;
        if !output.status.success() {
            return Err(command_failed(&command, &output));
        }
        let stdout = utf8_path(output.stdout)?;
        let mut lines = stdout.lines();
        let (Some(worktree), Some(common_dir), None) = (lines.next(), lines.next(), lines.next())
        else {
            return Err(unexpected(&command, "expected exactly two lines"));
        };
        Self::found(path, worktree, common_dir)
    }

    /// A worktree of the repository whose common git directory is `common_dir`: the main one,
    /// or else the first linked one that is still there. `None` when there is none.
    ///
    /// # Errors
    ///
    /// A [`GitError`] when git cannot be run or fails in the repository.
    pub(crate) fn any_worktree_of(common_dir: &Path) -> Result<Option<Self>, GitError> {
        if !common_dir.is_dir() {
            return Ok(None);
        }
        let main = common_dir.parent().filter(|_| common_dir.ends_with(".git"));
        let installed = InstalledGit::outside(&[main.unwrap_or(common_dir)])?;
        let mut command = git(&installed, common_dir, &["worktree", "list", "--porcelain"]);
        let mut worktrees = worktrees_in(&stdout(&mut command)?);
        worktrees.extend(configured_worktree(&installed, common_dir)?);
        for worktree in worktrees {
            match Self::discover(&worktree) {
                Ok(repo) if repo.common_dir == common_dir => return Ok(Some(repo)),
                Ok(_) | Err(GitError::NotARepository { .. }) => {}
                Err(error) => return Err(error),
            }
        }
        Ok(None)
    }

    /// Like [`Repo::discover`], and also resolves `HEAD`, all with one git process: what a
    /// git hook can afford.
    ///
    /// # Errors
    ///
    /// [`GitError::UnknownRevision`] naming `HEAD` while it is unborn, and otherwise the
    /// errors of [`Repo::discover`].
    pub fn discover_with_head(path: &Path) -> Result<(Self, CommitId), GitError> {
        let head = "HEAD^{commit}";
        let mut command = discovery_git(
            path,
            &[
                "rev-parse",
                "--show-toplevel",
                "--git-common-dir",
                "--verify",
                "--quiet",
                "--end-of-options",
                head,
            ],
        )?;
        let output = discovery_output(path, &mut command)?;
        match output.status.code() {
            Some(0) => {}
            Some(1) => return Err(GitError::UnknownRevision { rev: "HEAD".to_owned() }),
            _ => return Err(command_failed(&command, &output)),
        }
        let stdout = utf8_path(output.stdout)?;
        let mut lines = stdout.lines();
        let (Some(worktree), Some(common_dir), Some(head), None) =
            (lines.next(), lines.next(), lines.next(), lines.next())
        else {
            return Err(unexpected(&command, "expected exactly three lines"));
        };
        Ok((Self::found(path, worktree, common_dir)?, parse_id(&command, head)?))
    }

    /// The repository `rev-parse` reported from `path`, with both of its paths canonical.
    fn found(path: &Path, worktree: &str, common_dir: &str) -> Result<Self, GitError> {
        Ok(Self {
            worktree: canonicalize(Path::new(worktree))?,
            common_dir: canonicalize(&path.join(common_dir))?,
        })
    }

    /// The root of this worktree, as a canonical absolute path.
    #[must_use]
    pub fn worktree(&self) -> &Path {
        &self.worktree
    }

    /// The git directory shared by every worktree of this repository, as a canonical
    /// absolute path. It identifies the repository.
    #[must_use]
    pub fn common_dir(&self) -> &Path {
        &self.common_dir
    }

    /// The folders where this repository could plant a program Archer would run: its worktree,
    /// its git directory, and its main worktree.
    #[must_use]
    pub fn own_folders(&self) -> Vec<&Path> {
        let mut folders = vec![self.worktree(), self.common_dir()];
        let main = self.common_dir.parent().filter(|_| self.common_dir.ends_with(".git"));
        folders.extend(main);
        folders
    }

    /// Resolves any revision git understands, such as `HEAD`, a branch or a short id, to
    /// the full id of the commit it names.
    ///
    /// # Errors
    ///
    /// [`GitError::UnknownRevision`] when `rev` names no commit, or another [`GitError`]
    /// when git cannot be run.
    pub fn resolve_commit(&self, rev: &str) -> Result<CommitId, GitError> {
        self.try_resolve_commit(rev)?
            .ok_or_else(|| GitError::UnknownRevision { rev: rev.to_owned() })
    }

    /// The id of the tree `commit` records.
    ///
    /// # Errors
    ///
    /// [`GitError::UnknownRevision`] when the commit does not exist, or another [`GitError`]
    /// when git cannot be run.
    pub(crate) fn tree_of(&self, commit: &CommitId) -> Result<TreeId, GitError> {
        let peeled = format!("{commit}^{{tree}}");
        let mut command =
            self.git(&["rev-parse", "--verify", "--quiet", "--end-of-options", &peeled])?;
        let output = output(&mut command)?;
        match output.status.code() {
            Some(0) => {
                let stdout = utf8(&command, output.stdout)?;
                parse_id(&command, stdout.trim_end())
            }
            Some(1) => Err(GitError::UnknownRevision { rev: commit.as_str().to_owned() }),
            _ => Err(command_failed(&command, &output)),
        }
    }

    /// Checks with one git call that every id in `ids` names a commit in this repository.
    ///
    /// # Errors
    ///
    /// [`GitError::UnknownRevision`] naming the first id that is missing or not a commit,
    /// or another [`GitError`] when git cannot be run.
    pub(crate) fn check_commits_exist(&self, ids: &[CommitId]) -> Result<(), GitError> {
        if ids.is_empty() {
            return Ok(());
        }
        let mut input = String::new();
        for id in ids {
            input.push_str(id.as_str());
            input.push('\n');
        }
        let mut command = self.git(&["cat-file", "--batch-check=%(objecttype)"])?;
        let output = output_with_input(&mut command, input.as_bytes())?;
        if !output.status.success() {
            return Err(command_failed(&command, &output));
        }
        let stdout = utf8(&command, output.stdout)?;
        let types: Vec<&str> = stdout.lines().collect();
        if types.len() != ids.len() {
            return Err(unexpected(&command, &format!("expected {} lines", ids.len())));
        }
        match ids.iter().zip(types).find(|(_, kind)| *kind != "commit") {
            Some((id, _)) => Err(GitError::UnknownRevision { rev: id.as_str().to_owned() }),
            None => Ok(()),
        }
    }

    /// Reads the parents, author and message of a commit. Text that is not UTF-8 shows up
    /// with replacement characters, because old commits often lack an encoding header.
    ///
    /// # Errors
    ///
    /// [`GitError::UnknownRevision`] when the commit does not exist, or another [`GitError`].
    pub fn commit_info(&self, id: &CommitId) -> Result<CommitInfo, GitError> {
        let mut command = self.git(&[
            "show",
            "-s",
            "--no-show-signature",
            "--no-notes",
            "--no-mailmap",
            "--encoding=UTF-8",
            // Even with `-s`, git would compare the contents of moved files.
            "--no-renames",
            "--format=%P%x00%an%x00%at%x00%ct%x00%s%x00%b",
            id.as_str(),
        ])?;
        let bytes = stdout_naming(&mut command, &[id.as_str()])?;
        let stdout = String::from_utf8_lossy(&bytes);
        let mut fields = stdout.splitn(6, '\0');
        let (
            Some(parents),
            Some(author_name),
            Some(author_time),
            Some(committer_time),
            Some(subject),
            Some(body),
        ) = (
            fields.next(),
            fields.next(),
            fields.next(),
            fields.next(),
            fields.next(),
            fields.next(),
        )
        else {
            return Err(unexpected(&command, "expected six NUL-separated fields"));
        };
        let parents = parse_ids(&command, parents.split_whitespace())?;
        let millis = |seconds: &str, which: &str| {
            seconds.parse::<i64>().ok().and_then(|seconds| seconds.checked_mul(1000)).ok_or_else(
                || unexpected(&command, &format!("{which} time is not a Unix time in seconds")),
            )
        };
        Ok(CommitInfo {
            id: id.clone(),
            parents,
            author_name: author_name.to_owned(),
            author_time_ms: millis(author_time, "author")?,
            committer_time_ms: millis(committer_time, "committer")?,
            subject: subject.to_owned(),
            body: body.trim_end().to_owned(),
        })
    }

    /// The commits reachable from `head` but not from `base`, oldest first. Parents always
    /// come before their children, whatever the commit dates say.
    ///
    /// # Errors
    ///
    /// [`GitError::UnknownRevision`] when a commit does not exist, or another [`GitError`].
    pub(crate) fn commits_in_range(
        &self,
        base: &CommitId,
        head: &CommitId,
    ) -> Result<Vec<CommitId>, GitError> {
        let exclude_base = format!("^{base}");
        let mut command =
            self.git(&["rev-list", "--topo-order", "--reverse", &exclude_base, head.as_str()])?;
        let bytes = stdout_naming(&mut command, &[base.as_str(), head.as_str()])?;
        let stdout = utf8(&command, bytes)?;
        parse_ids(&command, stdout.lines())
    }

    /// The parents of each of `ids`, first parent first, read with one git call.
    ///
    /// # Errors
    ///
    /// [`GitError::UnknownRevision`] when a commit does not exist, or another [`GitError`].
    pub(crate) fn parents(
        &self,
        ids: &[CommitId],
    ) -> Result<HashMap<CommitId, Vec<CommitId>>, GitError> {
        if ids.is_empty() {
            return Ok(HashMap::new());
        }
        let names: Vec<&str> = ids.iter().map(CommitId::as_str).collect();
        let mut args = vec!["rev-list", "--no-walk", "--parents"];
        args.extend(&names);
        let mut command = self.git(&args)?;
        let bytes = stdout_naming(&mut command, &names)?;
        let stdout = utf8(&command, bytes)?;
        let mut parents = HashMap::with_capacity(ids.len());
        for line in stdout.lines() {
            let mut line = parse_ids(&command, line.split_whitespace())?.into_iter();
            let Some(commit) = line.next() else {
                return Err(unexpected(&command, "empty line"));
            };
            parents.insert(commit, line.collect());
        }
        if parents.len() != ids.len() {
            return Err(unexpected(&command, &format!("expected {} commits", ids.len())));
        }
        Ok(parents)
    }

    /// The paths `commit` adds, changes or deletes, against its first parent, or every path
    /// of a root commit.
    ///
    /// # Errors
    ///
    /// [`GitError::UnknownRevision`] when the commit does not exist, or another [`GitError`].
    pub(crate) fn changed_paths(&self, commit: &CommitId) -> Result<HashSet<String>, GitError> {
        let mut command = self.git(&[
            "diff-tree",
            "-r",
            "--root",
            "--no-commit-id",
            "--name-only",
            "--no-renames",
            "-z",
            commit.as_str(),
        ])?;
        let bytes = stdout_naming(&mut command, &[commit.as_str()])?;
        Ok(bytes
            .split(|&byte| byte == 0)
            .filter(|path| !path.is_empty())
            .map(|path| String::from_utf8_lossy(path).into_owned())
            .collect())
    }

    /// Makes `text` the note of `commit` in [`ARCHER_NOTES_REF`], replacing the note it
    /// held there, and stops git after `time_limit`. Git writes the note's objects and moves
    /// the ref under its lock, so a failure leaves the ref as it was.
    ///
    /// # Errors
    ///
    /// [`GitError::TimedOut`] when git runs past `time_limit`, [`GitError::CommandFailed`]
    /// when it cannot write, as when the ref is locked, or another [`GitError`].
    pub(crate) fn set_archer_note(
        &self,
        commit: &CommitId,
        text: &str,
        time_limit: Duration,
    ) -> Result<(), GitError> {
        let notes_ref = format!("--ref={ARCHER_NOTES_REF}");
        let mut command = self.git_writing(&[
            "notes",
            &notes_ref,
            "add",
            "--force",
            "--file=-",
            commit.as_str(),
        ])?;
        let limits = Limits { time: time_limit, stdout_bytes: 0, stderr_bytes: STDERR_LIMIT };
        let finished = match process::run(&mut command, Some(text.as_bytes()), limits) {
            Ok(finished) => finished,
            Err(Failure::Spawn(source)) => return Err(spawn_failed(&command, source)),
            Err(Failure::TimedOut) => {
                return Err(GitError::TimedOut { command: describe(&command), limit: time_limit });
            }
            Err(Failure::Io(source)) => {
                return Err(GitError::Io {
                    action: "write a note with git in",
                    path: self.worktree.clone(),
                    source,
                });
            }
        };
        if finished.status.success() {
            return Ok(());
        }
        Err(GitError::CommandFailed {
            command: describe(&command),
            status: finished.status,
            stderr: shorten(String::from_utf8_lossy(&finished.stderr.bytes).trim()),
        })
    }

    /// Records every file in the worktree as a tree, untracked files included and ignored
    /// files excluded, together with the `HEAD` it was taken against. The user's index is
    /// left untouched: git works on a temporary copy of it, which is removed afterwards
    /// whatever happens.
    ///
    /// # Errors
    ///
    /// Any [`GitError`], including [`GitError::Io`] when the index cannot be copied.
    pub(crate) fn snapshot_worktree(&self) -> Result<Snapshot, GitError> {
        self.snapshot_worktree_keeping_mtime_with(File::set_modified)
    }

    /// A snapshot of the worktree, or `None` when it has no uncommitted changes: when the
    /// snapshot equals the tree of `HEAD`, or the empty tree while `HEAD` is unborn.
    ///
    /// # Errors
    ///
    /// Any [`GitError`], including [`GitError::Io`] when the index cannot be copied.
    pub fn uncommitted_changes(&self) -> Result<Option<Snapshot>, GitError> {
        let snapshot = self.snapshot_worktree()?;
        let base_tree = match &snapshot.base {
            Some(base) => self.tree_of(base)?,
            None => self.empty_tree()?,
        };
        Ok((snapshot.tree != base_tree).then_some(snapshot))
    }

    fn snapshot_worktree_keeping_mtime_with(
        &self,
        set_mtime: SetMtime,
    ) -> Result<Snapshot, GitError> {
        let base = self.try_resolve_commit("HEAD")?;
        let index = self.index_path()?;
        let (temporary, stat) = TemporaryIndex::copy_of(&index, set_mtime)?;
        if stat == StatData::Untrusted {
            // An index without stat data makes `add -A` hash every file: slower, but right.
            let base_tree = match &base {
                Some(base) => self.tree_of(base)?,
                None => self.empty_tree()?,
            };
            let mut read_tree =
                self.git_writing(&["read-tree", "--end-of-options", base_tree.as_str()])?;
            read_tree.env("GIT_INDEX_FILE", &temporary.path);
            stdout(&mut read_tree)?;
        }

        let mut add = self.git_writing(&["add", "-A", "--sparse"])?;
        add.env("GIT_INDEX_FILE", &temporary.path);
        stdout(&mut add)?;

        let mut write_tree = self.git_writing(&["write-tree"])?;
        write_tree.env("GIT_INDEX_FILE", &temporary.path);
        let stdout = stdout_text(&mut write_tree)?;
        let tree = parse_id(&write_tree, stdout.trim_end())?;
        Ok(Snapshot { base, tree })
    }

    /// The files `diffed` changes, as `git diff --name-status` lists them.
    ///
    /// # Errors
    ///
    /// [`GitError::UnknownRevision`] when an object does not exist, [`GitError::TimedOut`]
    /// when git runs past [`DIFF_TIME_LIMIT`], or another [`GitError`].
    pub(crate) fn diff_paths(&self, diffed: Diffed<'_>) -> Result<Vec<DiffPath>, GitError> {
        self.diff_paths_within(diffed, DIFF_TIME_LIMIT)
    }

    fn diff_paths_within(
        &self,
        diffed: Diffed<'_>,
        time_limit: Duration,
    ) -> Result<Vec<DiffPath>, GitError> {
        let (args, objects) = self.diff_args(diffed, &["--name-status", "-z"])?;
        let objects: Vec<&str> = objects.iter().map(String::as_str).collect();
        let mut command = self.git(&args.iter().map(String::as_str).collect::<Vec<_>>())?;
        let (stdout, _) = stdout_within(&mut command, &objects, usize::MAX, time_limit)?;
        let text = String::from_utf8_lossy(&stdout);
        let mut fields = text.split('\0').filter(|field| !field.is_empty());
        let mut listed = Vec::new();
        while let Some(status) = fields.next() {
            let mut path = || {
                fields
                    .next()
                    .map(str::to_owned)
                    .ok_or_else(|| unexpected(&command, "a status is not followed by its path"))
            };
            listed.push(match status.as_bytes().first() {
                Some(b'A') => DiffPath { old_path: None, new_path: Some(path()?) },
                Some(b'D') => DiffPath { old_path: Some(path()?), new_path: None },
                Some(b'R' | b'C') => {
                    let old = path()?;
                    DiffPath { old_path: Some(old), new_path: Some(path()?) }
                }
                Some(_) => {
                    let both = path()?;
                    DiffPath { old_path: Some(both.clone()), new_path: Some(both) }
                }
                None => return Err(unexpected(&command, "a status is empty")),
            });
        }
        Ok(listed)
    }

    /// Produces a unified diff of the files `diffed` changes that `pathspecs` match, all of
    /// them when there are none, with whole surrounding functions as context, and with `a/`
    /// and `b/` prefixes whatever the user's diff settings are. A file over 1 MiB is shown
    /// as binary, unless `.gitattributes` names a diff driver for it or `content` asks for
    /// text. Git's output is read as bytes and converted with [`String::from_utf8_lossy`],
    /// so content that is not UTF-8 shows up as replacement characters instead of failing
    /// the diff.
    ///
    /// Git is stopped once it prints more than `limit` bytes, and the files it printed whole
    /// are kept apart from the start of the one it was printing, so a change of any size
    /// costs at most `limit` bytes to read.
    ///
    /// The `.gitattributes` files that mark a file binary or name its diff driver are those
    /// of `attributes`, rather than the worktree's, so that the change cannot decide how it
    /// is shown. Git runs in an empty folder standing for the worktree.
    ///
    /// # Errors
    ///
    /// [`GitError::UnknownRevision`] when an object does not exist, [`GitError::TimedOut`]
    /// when git runs past [`DIFF_TIME_LIMIT`], or another [`GitError`].
    pub(crate) fn diff(
        &self,
        diffed: Diffed<'_>,
        attributes: &Attributes,
        pathspecs: &[String],
        content: Content,
        limit: usize,
    ) -> Result<DiffText, GitError> {
        self.diff_within(diffed, attributes, pathspecs, content, limit, DIFF_TIME_LIMIT)
    }

    fn diff_within(
        &self,
        diffed: Diffed<'_>,
        attributes: &Attributes,
        pathspecs: &[String],
        content: Content,
        limit: usize,
        time_limit: Duration,
    ) -> Result<DiffText, GitError> {
        let mut flags = vec!["-p"];
        flags.extend(DIFF_FLAGS);
        if content == Content::Text {
            flags.push("--text");
        }
        let (mut args, objects) = self.diff_args(diffed, &flags)?;
        let mut config = [
            "-c",
            "core.quotePath=false",
            "-c",
            "diff.suppressBlankEmpty=false",
            // Git then shows a file over 1 MiB as binary, the size past which nothing else in
            // Archer reads a file, rather than printing every line for the review to drop.
            "-c",
            "core.bigFileThreshold=1m",
        ]
        .map(str::to_owned)
        .to_vec();
        config.append(&mut args);
        let mut args = config;
        if !pathspecs.is_empty() {
            args.push("--".to_owned());
            args.extend(pathspecs.iter().cloned());
        }
        let worktree = EmptyFolder::beside(&attributes.index.path)?;
        let installed = InstalledGit::outside(&[&self.worktree, &self.common_dir])?;
        let mut command =
            git(&installed, &worktree.path, &args.iter().map(String::as_str).collect::<Vec<_>>());
        command
            .env("GIT_DIR", self.git_dir()?)
            .env("GIT_WORK_TREE", &worktree.path)
            .env("GIT_INDEX_FILE", &attributes.index.path);
        for variable in PATHSPEC_ENV_VARS {
            command.env_remove(variable);
        }
        let objects: Vec<&str> = objects.iter().map(String::as_str).collect();
        let (stdout, cut) = stdout_within(&mut command, &objects, limit, time_limit)?;
        let whole = if cut { whole_files(&stdout) } else { &stdout[..] };
        let rest = &stdout[whole.len()..];
        let unfinished =
            rest.iter().rposition(|&byte| byte == b'\n').map_or(&[][..], |end| &rest[..=end]);
        Ok(DiffText {
            text: String::from_utf8_lossy(whole).into_owned(),
            cut,
            unfinished: String::from_utf8_lossy(unfinished).into_owned(),
        })
    }

    /// The arguments of the git command that lists or prints `diffed` with `flags`, and the
    /// objects it names, which are its last arguments.
    fn diff_args(
        &self,
        diffed: Diffed<'_>,
        flags: &[&str],
    ) -> Result<(Vec<String>, Vec<String>), GitError> {
        let (command, objects): (&[&str], Vec<String>) = match diffed.spec {
            DiffSpec::Commit(id) => (
                &["diff-tree", "-r", "--root", "--diff-merges=first-parent", "--no-commit-id"],
                vec![id.as_str().to_owned()],
            ),
            DiffSpec::Range { base, head } => {
                let merge_base = self.merge_base(base, head)?;
                (&["diff"], vec![merge_base.as_str().to_owned(), head.as_str().to_owned()])
            }
            DiffSpec::Merge { parent, merge } => {
                (&["diff"], vec![parent.as_str().to_owned(), merge.as_str().to_owned()])
            }
            DiffSpec::Snapshot(Snapshot { base, tree }) => {
                let base = match base {
                    Some(base) => base.as_str().to_owned(),
                    None => self.empty_tree()?.as_str().to_owned(),
                };
                (&["diff"], vec![base, tree.as_str().to_owned()])
            }
        };
        let renames: &[&str] = match diffed.renames {
            Renames::Paired => &["-M", RENAME_LIMIT],
            Renames::Apart => &["--no-renames"],
        };
        let mut args: Vec<String> =
            command.iter().chain(flags).chain(renames).map(|&arg| arg.to_owned()).collect();
        args.extend(objects.iter().cloned());
        Ok((args, objects))
    }

    /// `tree`, a commit or tree id, loaded into a temporary index whose `.gitattributes`
    /// [`Repo::diff`] and [`Repo::generated_paths`] read, leaving the user's index alone.
    ///
    /// # Errors
    ///
    /// [`GitError::UnknownRevision`] when `tree` does not exist, or another [`GitError`].
    pub(crate) fn attributes_of(&self, tree: &str) -> Result<Attributes, GitError> {
        Ok(Attributes { index: self.index_of(tree)? })
    }

    /// A temporary index holding `tree`, a commit or tree id, leaving the user's index alone.
    fn index_of(&self, tree: &str) -> Result<TemporaryIndex, GitError> {
        let index = TemporaryIndex::beside(&self.index_path()?)?;
        let mut read_tree = self.git_writing(&["read-tree", "--end-of-options", tree])?;
        read_tree.env("GIT_INDEX_FILE", &index.path);
        stdout_naming(&mut read_tree, &[tree])?;
        Ok(index)
    }

    /// The paths among `paths` that the `.gitattributes` of `attributes` mark
    /// `linguist-generated` (set or true), rather than the worktree's.
    ///
    /// # Errors
    ///
    /// [`GitError::UnexpectedOutput`] when git's answer does not list exactly the paths
    /// asked about, in order, or another [`GitError`].
    pub(crate) fn generated_paths(
        &self,
        attributes: &Attributes,
        paths: &[&str],
    ) -> Result<HashSet<String>, GitError> {
        if paths.is_empty() {
            return Ok(HashSet::new());
        }
        let mut input = Vec::new();
        for path in paths {
            input.extend_from_slice(path.as_bytes());
            input.push(0);
        }
        let mut command =
            self.git(&["check-attr", "--cached", "-z", "--stdin", GENERATED_ATTRIBUTE])?;
        command.env("GIT_INDEX_FILE", &attributes.index.path);
        let output = output_with_input(&mut command, &input)?;
        if !output.status.success() {
            return Err(command_failed(&command, &output));
        }
        let stdout = utf8(&command, output.stdout)?;
        let fields: Vec<&str> = stdout
            .strip_suffix('\0')
            .ok_or_else(|| unexpected(&command, "output does not end with NUL"))?
            .split('\0')
            .collect();
        let triples = fields.chunks_exact(3);
        if !triples.remainder().is_empty() || triples.len() != paths.len() {
            return Err(unexpected(
                &command,
                &format!("expected {} path, attribute, value triples", paths.len()),
            ));
        }
        let mut generated = HashSet::new();
        for (triple, expected) in triples.zip(paths) {
            let [path, attribute, value] = triple else {
                return Err(unexpected(&command, "a triple does not have three fields"));
            };
            if path != expected || *attribute != GENERATED_ATTRIBUTE {
                return Err(unexpected(&command, "triples do not match the paths asked about"));
            }
            if matches!(*value, "set" | "true") {
                generated.insert((*path).to_owned());
            }
        }
        Ok(generated)
    }

    pub(crate) fn merge_base(
        &self,
        base: &CommitId,
        head: &CommitId,
    ) -> Result<CommitId, GitError> {
        let mut command = self.git(&["merge-base", base.as_str(), head.as_str()])?;
        let output = output(&mut command)?;
        match output.status.code() {
            Some(0) => {
                let stdout = utf8(&command, output.stdout)?;
                parse_id(&command, stdout.trim_end())
            }
            Some(1) if output.stderr.is_empty() => Err(GitError::NoMergeBase {
                base: base.as_str().to_owned(),
                head: head.as_str().to_owned(),
            }),
            _ => Err(failed_naming(&command, &output, &[base.as_str(), head.as_str()])),
        }
    }

    fn try_resolve_commit(&self, rev: &str) -> Result<Option<CommitId>, GitError> {
        let peeled = format!("{rev}^{{commit}}");
        let mut command =
            self.git(&["rev-parse", "--verify", "--quiet", "--end-of-options", &peeled])?;
        let output = output(&mut command)?;
        match output.status.code() {
            Some(0) => {
                let stdout = utf8(&command, output.stdout)?;
                parse_id(&command, stdout.trim_end()).map(Some)
            }
            Some(1) => Ok(None),
            _ => Err(command_failed(&command, &output)),
        }
    }

    /// The id of the tree with no files in this repository's object format: what an unborn
    /// `HEAD` is compared against.
    pub(crate) fn empty_tree(&self) -> Result<TreeId, GitError> {
        let mut command = self.git(&["hash-object", "-t", "tree", "--stdin"])?;
        let stdout = stdout_text(&mut command)?;
        parse_id(&command, stdout.trim_end())
    }

    /// The directory git runs this repository's hooks from: `core.hooksPath` when it is
    /// set, and otherwise the one shared by every worktree. It may not exist.
    ///
    /// # Errors
    ///
    /// A [`GitError`] when git cannot be run or prints no path.
    pub(crate) fn hooks_dir(&self) -> Result<PathBuf, GitError> {
        self.git_path("hooks")
    }

    /// Whether git tracks `path`, or any file under it, in this worktree. A path outside
    /// the worktree is never tracked.
    ///
    /// # Errors
    ///
    /// [`GitError::NonUtf8Path`] when `path` is not valid UTF-8, or another [`GitError`]
    /// when git cannot be run.
    pub(crate) fn tracks(&self, path: &Path) -> Result<bool, GitError> {
        let Ok(relative) = path.strip_prefix(&self.worktree) else {
            return Ok(false);
        };
        let relative =
            relative.to_str().ok_or_else(|| GitError::NonUtf8Path { path: path.to_owned() })?;
        let pathspec = format!(":(literal){}", if relative.is_empty() { "." } else { relative });
        let mut command = self.git(&["ls-files", "-z", "--", &pathspec])?;
        Ok(!stdout(&mut command)?.is_empty())
    }

    /// The git directory of this worktree alone, as a canonical absolute path: the common
    /// directory for the main worktree, and `<common>/worktrees/<id>` for a linked one.
    ///
    /// # Errors
    ///
    /// A [`GitError`] when git cannot be run or prints no path.
    pub(crate) fn git_dir(&self) -> Result<PathBuf, GitError> {
        let mut command = self.git(&["rev-parse", "--absolute-git-dir"])?;
        let stdout = utf8_path(stdout(&mut command)?)?;
        let path = stdout.strip_suffix('\n').unwrap_or(&stdout);
        if path.is_empty() {
            return Err(unexpected(&command, "empty git directory"));
        }
        canonicalize(Path::new(path))
    }

    /// Whether this worktree is one its repository knows as its own: the main worktree, or
    /// one `git worktree add` made. A folder whose `.git` file names another repository's
    /// git directory works with that repository, but is not one of its worktrees.
    ///
    /// # Errors
    ///
    /// A [`GitError`] when git cannot be run.
    pub(crate) fn is_own_worktree(&self) -> Result<bool, GitError> {
        let mut command = self.git(&["worktree", "list", "--porcelain"])?;
        if worktrees_in(&stdout(&mut command)?).iter().any(|worktree| self.is_at(worktree)) {
            return Ok(true);
        }
        let installed = InstalledGit::outside(&[&self.worktree, &self.common_dir])?;
        Ok(configured_worktree(&installed, &self.common_dir)?
            .is_some_and(|worktree| self.is_at(&worktree)))
    }

    /// Whether the repository has a main worktree: it is not bare.
    ///
    /// # Errors
    ///
    /// A [`GitError`] when git cannot be run.
    pub(crate) fn has_main_worktree(&self) -> Result<bool, GitError> {
        let installed = InstalledGit::outside(&[&self.worktree, &self.common_dir])?;
        let mut command = git(&installed, &self.common_dir, &["config", "--bool", "core.bare"]);
        let configured = output(&mut command)?;
        Ok(!(configured.status.success() && configured.stdout.starts_with(b"true")))
    }

    fn is_at(&self, path: &Path) -> bool {
        fs::canonicalize(path).is_ok_and(|path| path == self.worktree)
    }

    /// The commits with no parent that `HEAD` descends from, at most `limit` of them, or none
    /// while `HEAD` is unborn.
    ///
    /// # Errors
    ///
    /// A [`GitError`] when git cannot be run.
    pub(crate) fn root_commits(&self, limit: usize) -> Result<Vec<CommitId>, GitError> {
        let Some(head) = self.try_resolve_commit("HEAD")? else {
            return Ok(Vec::new());
        };
        let max_count = format!("--max-count={limit}");
        let mut command = self.git(&["rev-list", "--max-parents=0", &max_count, head.as_str()])?;
        let stdout = stdout_text(&mut command)?;
        parse_ids(&command, stdout.lines())
    }

    /// Whether every one of `ids` names a commit in this repository.
    ///
    /// # Errors
    ///
    /// A [`GitError`] when git cannot be run.
    pub(crate) fn has_commits(&self, ids: &[CommitId]) -> Result<bool, GitError> {
        match self.check_commits_exist(ids) {
            Ok(()) => Ok(true),
            Err(GitError::UnknownRevision { .. }) => Ok(false),
            Err(error) => Err(error),
        }
    }

    /// Whether git ignores `path`, which need not exist, through any of its ignore files. A
    /// path outside the worktree is never ignored.
    ///
    /// # Errors
    ///
    /// [`GitError::NonUtf8Path`] when `path` is not valid UTF-8, or another [`GitError`]
    /// when git cannot be run.
    pub(crate) fn ignores(&self, path: &Path) -> Result<bool, GitError> {
        let Ok(relative) = path.strip_prefix(&self.worktree) else {
            return Ok(false);
        };
        let relative =
            relative.to_str().ok_or_else(|| GitError::NonUtf8Path { path: path.to_owned() })?;
        let mut command = self.git(&["check-ignore", "-q", "--", relative])?;
        let output = output(&mut command)?;
        match output.status.code() {
            Some(0) => Ok(true),
            Some(1) => Ok(false),
            _ => Err(command_failed(&command, &output)),
        }
    }

    fn index_path(&self) -> Result<PathBuf, GitError> {
        self.git_path("index")
    }

    /// Where git keeps `name`, which `rev-parse` prints relative to the worktree or absolute.
    fn git_path(&self, name: &str) -> Result<PathBuf, GitError> {
        let mut command = self.git(&["rev-parse", "--git-path", name])?;
        let stdout = utf8_path(stdout(&mut command)?)?;
        let path = stdout.strip_suffix('\n').unwrap_or(&stdout);
        if path.is_empty() {
            return Err(unexpected(&command, &format!("empty {name} path")));
        }
        Ok(self.worktree.join(path))
    }

    /// [`Repo::git`] for a command that writes a temporary index, objects or a note.
    fn git_writing(&self, args: &[&str]) -> Result<Command, GitError> {
        // A split index would leave a new sharedindex file in the git dir on every call.
        let no_split_index = ["-c", "core.splitIndex=false"];
        self.git(&[&NO_HOOKS[..], &no_split_index, args].concat())
    }

    fn git(&self, args: &[&str]) -> Result<Command, GitError> {
        let installed = InstalledGit::outside(&[&self.worktree, &self.common_dir])?;
        Ok(git_finding_repository(&installed, &self.worktree, args))
    }
}

/// Sets a file's modification time; replaced in tests to reach the fallback for file
/// systems that refuse it.
type SetMtime = fn(&File, std::time::SystemTime) -> io::Result<()>;

/// Whether git may trust the stat data in a temporary index.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum StatData {
    Trusted,
    /// The copy is newer than the original, so git would trust the stat data of a file
    /// edited in the same second as the original index.
    Untrusted,
}

/// A private copy of an index, deleted when dropped so that no exit path leaves it behind.
#[derive(Debug)]
struct TemporaryIndex {
    path: PathBuf,
}

impl TemporaryIndex {
    /// A copy of `index` with its modification time, or no file yet if `index` does not
    /// exist.
    fn copy_of(index: &Path, set_mtime: SetMtime) -> Result<(Self, StatData), GitError> {
        let temporary = Self::beside(index)?;
        let mut source = match File::open(index) {
            Ok(file) => file,
            // Git creates an index on first use, so an absent one means an empty one.
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                return Ok((temporary, StatData::Trusted));
            }
            Err(source) => {
                return Err(GitError::Io {
                    action: "read the index",
                    path: index.to_owned(),
                    source,
                });
            }
        };
        let mut copy =
            OpenOptions::new().write(true).create_new(true).open(&temporary.path).map_err(
                |source| GitError::Io {
                    action: "create a temporary index",
                    path: temporary.path.clone(),
                    source,
                },
            )?;
        io::copy(&mut source, &mut copy).map_err(|source| GitError::Io {
            action: "copy the index to",
            path: temporary.path.clone(),
            source,
        })?;
        // Git rehashes a file whose mtime is not older than the index's.
        let modified = source.metadata().and_then(|metadata| metadata.modified());
        let stat = match modified.and_then(|time| set_mtime(&copy, time)) {
            Ok(()) => StatData::Trusted,
            Err(_) => StatData::Untrusted,
        };
        Ok((temporary, stat))
    }

    /// A fresh path in the directory of `index`, with no file there yet.
    fn beside(index: &Path) -> Result<Self, GitError> {
        let temporary = Self { path: fresh_path_beside(index, TEMPORARY_INDEX_PREFIX)? };
        // A crashed process with the same id may have left a file here; never build on it.
        match fs::remove_file(&temporary.path) {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(source) => {
                return Err(GitError::Io {
                    action: "remove a stale temporary index",
                    path: temporary.path.clone(),
                    source,
                });
            }
        }
        Ok(temporary)
    }
}

impl Drop for TemporaryIndex {
    fn drop(&mut self) {
        // Nothing useful can be done if removal fails; the file is inert and git ignores it.
        let _ = fs::remove_file(&self.path);
    }
}

/// A path in the folder of `beside` that no other call of this process uses: `prefix`, the
/// process id and a counter.
fn fresh_path_beside(beside: &Path, prefix: &str) -> Result<PathBuf, GitError> {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let directory = beside.parent().ok_or_else(|| GitError::Io {
        action: "find the folder of",
        path: beside.to_owned(),
        source: io::Error::from(io::ErrorKind::NotFound),
    })?;
    let name = format!("{prefix}.{}.{}", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed));
    Ok(directory.join(name))
}

/// An empty folder that stands for the worktree, so that git finds no `.gitattributes` in
/// it and reads them from the index alone. Removed when dropped.
struct EmptyFolder {
    path: PathBuf,
}

impl EmptyFolder {
    /// A new empty folder beside `path`.
    fn beside(path: &Path) -> Result<Self, GitError> {
        let path = fresh_path_beside(path, EMPTY_WORKTREE_PREFIX)?;
        // A crashed process with the same id may have left one here; git never writes in it.
        match fs::remove_dir(&path) {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(source) => {
                return Err(GitError::Io { action: "remove a stale empty folder", path, source });
            }
        }
        fs::create_dir(&path).map_err(|source| GitError::Io {
            action: "create an empty folder",
            path: path.clone(),
            source,
        })?;
        Ok(Self { path })
    }
}

impl Drop for EmptyFolder {
    fn drop(&mut self) {
        // Nothing useful can be done if removal fails; an empty folder is inert.
        let _ = fs::remove_dir(&self.path);
    }
}

/// The worktrees that `listing`, printed by `git worktree list --porcelain`, names, the main
/// one first. They may be gone.
fn worktrees_in(listing: &[u8]) -> Vec<PathBuf> {
    String::from_utf8_lossy(listing)
        .lines()
        .filter_map(|line| line.strip_prefix("worktree "))
        .map(PathBuf::from)
        .collect()
}

/// The main worktree that the `core.worktree` of the repository at `common_dir` puts
/// elsewhere, as for a submodule. `git worktree list` takes the main worktree to be the folder
/// holding the git directory, so only git run in the git directory itself can name this one.
fn configured_worktree(
    installed: &InstalledGit,
    common_dir: &Path,
) -> Result<Option<PathBuf>, GitError> {
    let configured = output(&mut git(installed, common_dir, &["rev-parse", "--show-toplevel"]))?;
    if !configured.status.success() {
        return Ok(None);
    }
    Ok(utf8_path(configured.stdout).ok().map(|path| PathBuf::from(path.trim_end_matches('\n'))))
}

/// Runs `command`, a `rev-parse` that finds the repository around `path`, and reports git
/// refusing to work there as [`GitError::NotARepository`]. Other failures are left to the
/// caller, whose arguments decide what they mean.
fn discovery_output(path: &Path, command: &mut Command) -> Result<Output, GitError> {
    let not_a_repository = |reason| GitError::NotARepository { path: path.to_owned(), reason };
    if !path.is_dir() {
        return Err(not_a_repository(NotARepositoryReason::Outside));
    }
    let output = output(command)?;
    if !output.status.success()
        && let Some(reason) =
            NotARepositoryReason::from_stderr(&String::from_utf8_lossy(&output.stderr))
    {
        return Err(not_a_repository(reason));
    }
    Ok(output)
}

/// git run from `path` to find out which repository holds it. Until git says, the
/// repository is taken to be the nearest folder holding a `.git`, from `path` up, which is
/// where git itself looks first. A git directory met on the way there is refused before git
/// runs, because git would take it for the repository and follow its config.
fn discovery_git(path: &Path, args: &[&str]) -> Result<Command, GitError> {
    let mut repository = None;
    if let Ok(canonical) = fs::canonicalize(path) {
        for folder in canonical.ancestors() {
            if fs::symlink_metadata(folder.join(".git")).is_ok() {
                repository = Some(folder.to_owned());
                break;
            }
            if is_git_directory(folder) {
                let reason = NotARepositoryReason::InsideGitDirectory;
                return Err(GitError::NotARepository { path: path.to_owned(), reason });
            }
        }
    }
    Ok(git_finding_repository(&InstalledGit::outside(repository.as_slice())?, path, args))
}

/// Whether git could take `folder` for a git directory: it holds a `HEAD`, and either its
/// objects and refs or a `commondir` file saying where they are.
fn is_git_directory(folder: &Path) -> bool {
    fs::symlink_metadata(folder.join("HEAD")).is_ok()
        && (folder.join("commondir").exists()
            || (folder.join("objects").exists() && folder.join("refs").exists()))
}

/// The `git` Archer runs, and the `PATH` it runs with, on which git finds the programs the
/// user's settings name, such as a `git-lfs` filter.
struct InstalledGit {
    program: PathBuf,
    search_path: OsString,
}

impl InstalledGit {
    /// The first `git` on Archer's `PATH` that is outside all of `repository`, the canonical
    /// folders of the repository it is to work on, with the folders of `PATH` outside them.
    fn outside(repository: &[impl AsRef<Path>]) -> Result<InstalledGit, GitError> {
        static FOLDERS: OnceLock<Vec<PathBuf>> = OnceLock::new();
        let folders = FOLDERS.get_or_init(|| {
            process::search_folders(&std::env::var_os("PATH").unwrap_or_default(), &[])
        });
        let folders: Vec<PathBuf> = folders
            .iter()
            .filter(|folder| !repository.iter().any(|inside| folder.starts_with(inside.as_ref())))
            .cloned()
            .collect();
        let program = process::find_in("git", &folders).ok_or(GitError::GitNotFound)?;
        Ok(InstalledGit { program, search_path: process::path_of(&folders) })
    }
}

/// [`git`], looking for the repository from `cwd` up.
fn git_finding_repository(installed: &InstalledGit, cwd: &Path, args: &[&str]) -> Command {
    git(installed, cwd, &[&REFUSE_UNNAMED_GIT_DIRECTORY[..], args].concat())
}

fn git(installed: &InstalledGit, cwd: &Path, args: &[&str]) -> Command {
    let mut command = Command::new(&installed.program);
    command
        .args(args)
        .current_dir(cwd)
        .env("PATH", &installed.search_path)
        // In a partial clone git would otherwise download each missing object from the remote.
        .env("GIT_NO_LAZY_FETCH", "1")
        // A replace ref would let a repository rewrite a commit's parents, and so what
        // governs its review.
        .env("GIT_NO_REPLACE_OBJECTS", "1")
        .env("GIT_OPTIONAL_LOCKS", "0")
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("LC_ALL", "C")
        .stdin(Stdio::null());
    for variable in REPOSITORY_ENV_VARS {
        command.env_remove(variable);
    }
    command
}

fn output(command: &mut Command) -> Result<Output, GitError> {
    output_within(command, None, time_limit())
}

/// Like [`output`], but feeds `input` to git's stdin.
fn output_with_input(command: &mut Command, input: &[u8]) -> Result<Output, GitError> {
    output_within(command, Some(input), time_limit())
}

/// Runs `command`, feeding it `input` when given, and stops it at `limit`.
fn output_within(
    command: &mut Command,
    input: Option<&[u8]>,
    limit: Duration,
) -> Result<Output, GitError> {
    let limits = Limits { time: limit, stdout_bytes: usize::MAX, stderr_bytes: STDERR_LIMIT };
    match process::run(command, input, limits) {
        Ok(finished) => Ok(Output {
            status: finished.status,
            stdout: finished.stdout.bytes,
            stderr: finished.stderr.bytes,
        }),
        Err(Failure::Spawn(source)) => Err(spawn_failed(command, source)),
        Err(Failure::TimedOut) => Err(GitError::TimedOut { command: describe(command), limit }),
        Err(Failure::Io(source)) => Err(GitError::Io {
            action: "read the output of git in",
            path: command.get_current_dir().unwrap_or(Path::new(".")).to_owned(),
            source,
        }),
    }
}

fn spawn_failed(command: &Command, source: io::Error) -> GitError {
    let cwd = command.get_current_dir().unwrap_or(Path::new("."));
    if source.kind() != io::ErrorKind::NotFound {
        GitError::Io { action: "run git in", path: cwd.to_owned(), source }
    } else if cwd.is_dir() {
        GitError::GitNotFound
    } else {
        GitError::NotARepository { path: cwd.to_owned(), reason: NotARepositoryReason::Outside }
    }
}

fn stdout(command: &mut Command) -> Result<Vec<u8>, GitError> {
    let output = output(command)?;
    if output.status.success() { Ok(output.stdout) } else { Err(command_failed(command, &output)) }
}

/// Like [`stdout`], but reports a missing object as [`GitError::UnknownRevision`] naming
/// whichever of `objects` git complained about.
fn stdout_naming(command: &mut Command, objects: &[&str]) -> Result<Vec<u8>, GitError> {
    let output = output(command)?;
    if output.status.success() {
        return Ok(output.stdout);
    }
    Err(failed_naming(command, &output, objects))
}

/// The error for a failed `command`: [`GitError::UnknownRevision`] naming whichever of
/// `objects` git said is missing, or [`GitError::CommandFailed`].
fn failed_naming(command: &Command, output: &Output, objects: &[&str]) -> GitError {
    let stderr = String::from_utf8_lossy(&output.stderr);
    let missing = [
        "bad object",
        "no such commit",
        "unknown revision",
        "Not a valid",
        "failed to unpack tree object",
    ]
    .iter()
    .any(|complaint| stderr.contains(complaint));
    match objects.iter().find(|object| stderr.contains(**object)) {
        Some(object) if missing => GitError::UnknownRevision { rev: (*object).to_owned() },
        _ => command_failed(command, output),
    }
}

/// Like [`stdout_naming`], but keeps at most `limit` bytes of stdout, and stops git once it
/// prints more or has run for `time_limit`. Returns what was kept and whether git printed
/// more, how it ended then being of no interest.
fn stdout_within(
    command: &mut Command,
    objects: &[&str],
    limit: usize,
    time_limit: Duration,
) -> Result<(Vec<u8>, bool), GitError> {
    capture_within(command, None, objects, limit, time_limit)
}

/// All that git prints to stdout when fed `input`, stopping it once it has run for
/// `time_limit`.
fn stdout_fed_within(
    command: &mut Command,
    input: &[u8],
    time_limit: Duration,
) -> Result<Vec<u8>, GitError> {
    capture_within(command, Some(input), &[], usize::MAX, time_limit).map(|(bytes, _)| bytes)
}

fn capture_within(
    command: &mut Command,
    input: Option<&[u8]>,
    objects: &[&str],
    limit: usize,
    time_limit: Duration,
) -> Result<(Vec<u8>, bool), GitError> {
    let sink = UpTo { limit, bytes: Vec::new() };
    let timed_out =
        |command: &Command| GitError::TimedOut { command: describe(command), limit: time_limit };
    let streamed = match process::stream(command, input, time_limit, sink, STDERR_LIMIT) {
        Ok(streamed) => streamed,
        Err(Failure::Spawn(source)) => return Err(spawn_failed(command, source)),
        Err(Failure::TimedOut) => return Err(timed_out(command)),
        Err(Failure::Io(source)) => {
            return Err(GitError::Io {
                action: "read the output of git in",
                path: command.get_current_dir().unwrap_or(Path::new(".")).to_owned(),
                source,
            });
        }
    };
    let mut bytes = streamed.stdout.bytes;
    if bytes.len() > limit {
        bytes.truncate(limit);
        return Ok((bytes, true));
    }
    let Some(status) = streamed.status else { return Err(timed_out(command)) };
    if !status.success() {
        let output = Output { status, stdout: Vec::new(), stderr: streamed.stderr.bytes };
        return Err(failed_naming(command, &output, objects));
    }
    Ok((bytes, false))
}

/// Takes output until it holds more than `limit` bytes.
struct UpTo {
    limit: usize,
    bytes: Vec<u8>,
}

impl Sink for UpTo {
    fn take(&mut self, bytes: &[u8]) -> ControlFlow<()> {
        self.bytes.extend_from_slice(bytes);
        if self.bytes.len() > self.limit {
            ControlFlow::Break(())
        } else {
            ControlFlow::Continue(())
        }
    }
}

/// The start of the diff `printed` that holds only whole files: up to the last file header.
fn whole_files(printed: &[u8]) -> &[u8] {
    let end = printed
        .windows(FILE_HEADER.len())
        .rposition(|window| window == FILE_HEADER)
        .map_or(0, |at| at + 1);
    &printed[..end]
}

fn stdout_text(command: &mut Command) -> Result<String, GitError> {
    let bytes = stdout(command)?;
    utf8(command, bytes)
}

fn utf8(command: &Command, bytes: Vec<u8>) -> Result<String, GitError> {
    String::from_utf8(bytes).map_err(|_| unexpected(command, "output is not valid UTF-8"))
}

fn utf8_path(bytes: Vec<u8>) -> Result<String, GitError> {
    String::from_utf8(bytes).map_err(|error| GitError::NonUtf8Path {
        path: PathBuf::from(String::from_utf8_lossy(error.as_bytes()).trim_end()),
    })
}

fn parse_id<T: FromStr<Err = InvalidObjectId>>(
    command: &Command,
    text: &str,
) -> Result<T, GitError> {
    text.parse().map_err(|error: InvalidObjectId| unexpected(command, &error.to_string()))
}

fn parse_ids<'a>(
    command: &Command,
    texts: impl Iterator<Item = &'a str>,
) -> Result<Vec<CommitId>, GitError> {
    texts.map(|text| parse_id(command, text)).collect()
}

fn canonicalize(path: &Path) -> Result<PathBuf, GitError> {
    fs::canonicalize(path).map_err(|source| GitError::Io {
        action: "resolve",
        path: path.to_owned(),
        source,
    })
}

fn command_failed(command: &Command, output: &Output) -> GitError {
    GitError::CommandFailed {
        command: describe(command),
        status: output.status,
        stderr: shorten(String::from_utf8_lossy(&output.stderr).trim()),
    }
}

fn unexpected(command: &Command, detail: &str) -> GitError {
    GitError::UnexpectedOutput { command: describe(command), detail: detail.to_owned() }
}

/// The command line, with git by its name rather than the path it was found at.
pub(super) fn describe(command: &Command) -> String {
    std::iter::once(OsStr::new("git"))
        .chain(command.get_args())
        .map(OsStr::to_string_lossy)
        .collect::<Vec<_>>()
        .join(" ")
}

fn shorten(text: &str) -> String {
    if text.len() <= STDERR_LIMIT {
        return text.to_owned();
    }
    format!("{}{CUT_MARK}", truncate::to_bytes(text, STDERR_LIMIT))
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    const AUTHOR_TIME: i64 = 1_700_000_000;

    fn run_git(dir: &Path, args: &[&str]) -> String {
        let date = format!("{AUTHOR_TIME} +0000");
        let output = Command::new("git")
            .args(args)
            .current_dir(dir)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            // `generated_paths_ignores_an_inherited_attribute_source` sets it for the code
            // under test, not for building fixtures.
            .env_remove("GIT_ATTR_SOURCE")
            .env("GIT_AUTHOR_NAME", "Ada Author")
            .env("GIT_AUTHOR_EMAIL", "ada@example.com")
            .env("GIT_AUTHOR_DATE", &date)
            .env("GIT_COMMITTER_NAME", "Cy Committer")
            .env("GIT_COMMITTER_EMAIL", "cy@example.com")
            .env("GIT_COMMITTER_DATE", &date)
            .output()
            .expect("git runs");
        assert!(
            output.status.success(),
            "git {args:?} failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout).expect("utf-8 output").trim_end().to_owned()
    }

    #[test]
    fn a_git_command_past_its_time_limit_is_stopped() {
        let mut command = Command::new("sleep");
        command.arg("30").current_dir(".");
        let started = std::time::Instant::now();

        let error = output_within(&mut command, None, Duration::from_millis(200)).unwrap_err();

        assert!(
            matches!(error, GitError::TimedOut { limit, .. } if limit == Duration::from_millis(200)),
            "{error:?}"
        );
        assert!(started.elapsed() < Duration::from_secs(5), "{:?}", started.elapsed());
    }

    fn new_repo() -> TempDir {
        let dir = TempDir::new().expect("temp dir");
        run_git(dir.path(), &["init", "-q", "-b", "main"]);
        dir
    }

    fn write(dir: &Path, name: &str, contents: &str) {
        fs::write(dir.join(name), contents).expect("write file");
    }

    fn commit_all(dir: &Path, message: &str) -> CommitId {
        run_git(dir, &["add", "-A"]);
        run_git(dir, &["commit", "-q", "-m", message]);
        run_git(dir, &["rev-parse", "HEAD"]).parse().expect("commit id")
    }

    fn commit_all_empty(dir: &Path) -> CommitId {
        run_git(dir, &["commit", "-q", "--allow-empty", "-m", "Empty"]);
        run_git(dir, &["rev-parse", "HEAD"]).parse().expect("commit id")
    }

    fn source_with_total(total: &str) -> String {
        format!(
            "fn unrelated() {{\n    1\n}}\n\nfn price(items: &[u32]) -> u32 {{\n    let base = 10;\n    let extra = 20;\n\n    let more = 30;\n    {total}\n}}\n"
        )
    }

    fn repo_with_function_change() -> (TempDir, Repo, CommitId, CommitId) {
        let dir = new_repo();
        write(dir.path(), "lib.rs", &source_with_total("items.iter().sum()"));
        let first = commit_all(dir.path(), "Add price");
        write(dir.path(), "lib.rs", &source_with_total("items.iter().sum::<u32>() + base"));
        let second = commit_all(dir.path(), "Charge the base price");
        let repo = Repo::discover(dir.path()).expect("discover");
        (dir, repo, first, second)
    }

    fn pairing(spec: &DiffSpec) -> Diffed<'_> {
        Diffed { spec, renames: Renames::Paired }
    }

    /// The whole diff of `spec`, shown as the `.gitattributes` of `attributes_from` say.
    fn diff_of(repo: &Repo, spec: &DiffSpec, attributes_from: &str) -> Result<String, GitError> {
        let attributes = repo.attributes_of(attributes_from)?;
        let read = repo.diff(pairing(spec), &attributes, &[], Content::AsGitSays, usize::MAX)?;
        assert!(!read.cut);
        Ok(read.text)
    }

    fn assert_whole_function_changed(diff: &str) {
        assert!(diff.contains("--- a/lib.rs\n+++ b/lib.rs"), "{diff}");
        assert!(diff.contains("\n fn price(items: &[u32]) -> u32 {"), "{diff}");
        assert!(diff.contains("\n     let base = 10;"), "{diff}");
        assert!(diff.contains("\n \n"), "blank context line keeps its space: {diff}");
        assert!(diff.contains("+    items.iter().sum::<u32>() + base"), "{diff}");
        assert!(!diff.contains("\n fn unrelated"), "{diff}");
    }

    fn temporary_index_leftovers(repo: &Repo) -> Vec<String> {
        fs::read_dir(repo.common_dir())
            .expect("read git dir")
            .map(|entry| entry.expect("entry").file_name().to_string_lossy().into_owned())
            .filter(|name| {
                name.starts_with(TEMPORARY_INDEX_PREFIX) || name.starts_with(EMPTY_WORKTREE_PREFIX)
            })
            .collect()
    }

    fn tree_files(dir: &Path, tree: &TreeId) -> Vec<String> {
        run_git(dir, &["ls-tree", "-r", "--name-only", tree.as_str()])
            .lines()
            .map(str::to_owned)
            .collect()
    }

    #[test]
    fn discover_from_subdirectory_finds_root_and_common_dir() {
        let dir = new_repo();
        let nested = dir.path().join("src/deep");
        fs::create_dir_all(&nested).expect("mkdir");

        let repo = Repo::discover(&nested).expect("discover");

        let root = fs::canonicalize(dir.path()).expect("canonical root");
        assert_eq!(repo.worktree(), root);
        assert_eq!(repo.common_dir(), root.join(".git"));
    }

    #[test]
    fn discover_from_linked_worktree_shares_common_dir() {
        let dir = new_repo();
        write(dir.path(), "a.txt", "a\n");
        commit_all(dir.path(), "First");
        let linked_parent = TempDir::new().expect("temp dir");
        let linked = linked_parent.path().join("linked");
        run_git(dir.path(), &["worktree", "add", "-q", linked.to_str().expect("utf-8 path")]);

        let main = Repo::discover(dir.path()).expect("discover main");
        let other = Repo::discover(&linked).expect("discover linked");

        assert_eq!(other.common_dir(), main.common_dir());
        assert_eq!(other.worktree(), fs::canonicalize(&linked).expect("canonical"));
    }

    #[test]
    fn the_main_and_a_linked_worktree_are_the_repositorys_own() {
        let dir = new_repo();
        commit_all_empty(dir.path());
        let linked_parent = TempDir::new().expect("temp dir");
        let linked = linked_parent.path().join("linked");
        run_git(dir.path(), &["worktree", "add", "-q", linked.to_str().expect("utf-8 path")]);

        assert!(Repo::discover(dir.path()).unwrap().is_own_worktree().unwrap());
        assert!(Repo::discover(&linked).unwrap().is_own_worktree().unwrap());
    }

    #[test]
    fn a_folder_whose_git_file_borrows_a_git_directory_is_not_its_worktree() {
        let dir = new_repo();
        commit_all_empty(dir.path());
        let borrower = TempDir::new().expect("temp dir");
        let git_dir = fs::canonicalize(dir.path().join(".git")).unwrap();
        write(borrower.path(), ".git", &format!("gitdir: {}\n", git_dir.display()));

        let repo = Repo::discover(borrower.path()).unwrap();

        assert_eq!(repo.common_dir(), git_dir);
        assert!(!repo.is_own_worktree().unwrap());
    }

    #[test]
    fn a_worktree_its_git_directory_names_in_core_worktree_is_its_own() {
        let dir = new_repo();
        let elsewhere = TempDir::new().expect("temp dir");
        let separate = elsewhere.path().join("separate.git");
        fs::rename(dir.path().join(".git"), &separate).unwrap();
        write(dir.path(), ".git", &format!("gitdir: {}\n", separate.display()));

        assert!(!Repo::discover(dir.path()).unwrap().is_own_worktree().unwrap());
        let worktree = fs::canonicalize(dir.path()).unwrap();
        run_git(dir.path(), &["config", "core.worktree", worktree.to_str().unwrap()]);
        assert!(Repo::discover(dir.path()).unwrap().is_own_worktree().unwrap());
    }

    #[test]
    fn root_commits_are_those_head_descends_from_and_none_while_it_is_unborn() {
        let dir = new_repo();
        let repo = Repo::discover(dir.path()).unwrap();
        assert_eq!(repo.root_commits(16).unwrap(), []);

        let root = commit_all_empty(dir.path());
        commit_all_empty(dir.path());

        assert_eq!(repo.root_commits(16).unwrap(), std::slice::from_ref(&root));
        assert!(repo.has_commits(&[root]).unwrap());
        let unknown: CommitId = "0123456789abcdef0123456789abcdef01234567".parse().unwrap();
        assert!(!repo.has_commits(&[unknown]).unwrap());
    }

    #[test]
    fn discover_rejects_a_directory_outside_any_repository() {
        let dir = TempDir::new().expect("temp dir");

        let error = Repo::discover(dir.path()).expect_err("not a repository");

        assert!(matches!(error, GitError::NotARepository { .. }), "{error:?}");
    }

    #[test]
    fn discover_rejects_a_bare_repository_and_a_git_directory() {
        let dir = TempDir::new().expect("temp dir");
        run_git(dir.path(), &["init", "-q", "--bare", "bare.git"]);
        let worktree = new_repo();

        for path in [dir.path().join("bare.git"), worktree.path().join(".git")] {
            let error = Repo::discover(&path).expect_err("no worktree");

            assert!(
                matches!(
                    error,
                    GitError::NotARepository {
                        reason: NotARepositoryReason::InsideGitDirectory,
                        ..
                    }
                ),
                "{error:?}"
            );
        }
    }

    /// A folder of `dir`'s own files that is laid out as a git directory, whose config sets
    /// `core.worktree` to `worktree` and names a command that creates the returned marker.
    fn plant_git_directory(dir: &Path, worktree: &str) -> (PathBuf, PathBuf) {
        let planted = dir.join("vendor/lib");
        fs::create_dir_all(planted.join("src")).expect("mkdir");
        for folder in ["objects", "refs"] {
            fs::create_dir(planted.join(folder)).expect("mkdir");
            write(&planted, &format!("{folder}/keep"), "");
        }
        let marker = dir.join("planted-command-ran");
        write(&planted, "HEAD", "ref: refs/heads/main\n");
        write(
            &planted,
            "config",
            &format!(
                "[core]\n\trepositoryformatversion = 0\n\tbare = false\n\tworktree = {worktree}\n\
                 \tfsmonitor = \"touch '{}'; false\"\n",
                marker.display()
            ),
        );
        (fs::canonicalize(planted).expect("canonical"), marker)
    }

    #[test]
    fn a_committed_folder_that_is_a_git_directory_is_never_used_as_a_repository() {
        for worktree in [".", "../.."] {
            let dir = new_repo();
            let (planted, marker) = plant_git_directory(dir.path(), worktree);
            commit_all(dir.path(), "Vendor a library");

            for path in [planted.clone(), planted.join("src")] {
                for found in
                    [Repo::discover(&path), Repo::discover_with_head(&path).map(|(repo, _)| repo)]
                {
                    let read = found.and_then(|repo| repo.uncommitted_changes());

                    assert!(!marker.exists(), "the planted command ran in {}", path.display());
                    assert!(
                        matches!(
                            read,
                            Err(GitError::NotARepository {
                                reason: NotARepositoryReason::InsideGitDirectory,
                                ..
                            })
                        ),
                        "{read:?}"
                    );
                }
            }
            assert_eq!(Repo::discover(dir.path()).unwrap().uncommitted_changes().unwrap(), None);
        }
    }

    #[test]
    fn a_worktree_that_became_a_git_directory_after_it_was_found_is_refused_by_git() {
        let dir = new_repo();
        let (planted, marker) = plant_git_directory(dir.path(), ".");
        let repo = Repo { worktree: planted.clone(), common_dir: planted };

        let error = repo.uncommitted_changes().expect_err("refused");

        assert!(!marker.exists(), "the planted command ran");
        assert!(error.to_string().contains("cannot use bare repository"), "{error}");
    }

    #[test]
    fn a_hook_the_repository_holds_never_runs_when_archer_writes() {
        use std::os::unix::fs::PermissionsExt;

        let (dir, repo, _, second) = repo_with_function_change();
        let hooks = dir.path().join(".githooks");
        fs::create_dir(&hooks).expect("mkdir");
        let ran = hooks.join("ran");
        for hook in ["post-index-change", "reference-transaction"] {
            write(&hooks, hook, &format!("#!/bin/sh\necho {hook} >> '{}'\n", ran.display()));
            fs::set_permissions(hooks.join(hook), fs::Permissions::from_mode(0o755)).expect("mode");
        }
        run_git(dir.path(), &["config", "user.name", "Ada Author"]);
        run_git(dir.path(), &["config", "user.email", "ada@example.com"]);
        run_git(dir.path(), &["config", "core.hooksPath", ".githooks"]);
        run_git(dir.path(), &["update-index", "--force-write-index"]);
        assert_eq!(fs::read_to_string(&ran).expect("the hook works"), "post-index-change\n");
        fs::remove_file(&ran).expect("remove");

        repo.attributes_of(second.as_str()).expect("attributes");
        repo.uncommitted_changes().expect("snapshot");
        repo.set_archer_note(&second, "note", Duration::from_secs(60)).expect("note");

        assert_eq!(fs::read_to_string(&ran).unwrap_or_default(), "");
        assert_eq!(repo.hooks_dir().expect("hooks"), repo.worktree().join(".githooks"));
    }

    #[test]
    fn git_directories_elsewhere_still_serve_their_worktrees() {
        let source = new_repo();
        write(source.path(), "a.txt", "a\n");
        commit_all(source.path(), "First");
        let from = source.path().to_str().expect("utf-8 path");
        let dir = TempDir::new().expect("temp dir");
        run_git(dir.path(), &["clone", "-q", "--bare", from, "bare.git"]);
        let bare = dir.path().join("bare.git");
        run_git(&bare, &["worktree", "add", "-q", "../beside"]);
        run_git(&bare, &["worktree", "add", "-q", "inside"]);
        run_git(dir.path(), &["init", "-q", "outer"]);
        let outer = dir.path().join("outer");
        let allow_file = ["-c", "protocol.file.allow=always"];
        run_git(&outer, &[&allow_file[..], &["submodule", "add", "-q", from, "sub"]].concat());

        for (worktree, has_main) in [
            (dir.path().join("beside"), false),
            (bare.join("inside"), false),
            (outer.join("sub"), true),
        ] {
            let (repo, _) = Repo::discover_with_head(&worktree).expect("discover");

            assert_eq!(repo.worktree(), fs::canonicalize(&worktree).expect("canonical"));
            assert!(repo.is_own_worktree().unwrap(), "{}", worktree.display());
            assert_eq!(repo.has_main_worktree().unwrap(), has_main);
            assert_eq!(repo.uncommitted_changes().unwrap(), None);
            write(&worktree, "new.txt", "new\n");
            let snapshot = repo.uncommitted_changes().unwrap().expect("a change");
            assert_eq!(
                repo.diff_paths(pairing(&DiffSpec::Snapshot(snapshot))).unwrap(),
                [DiffPath { old_path: None, new_path: Some("new.txt".to_owned()) }]
            );
        }
    }

    #[test]
    fn git_refusing_a_repository_of_another_user_says_how_to_trust_it() {
        let stderr = "fatal: detected dubious ownership in repository at '/srv/shop'\n\
                      To add an exception for this directory, call:\n";

        let reason = NotARepositoryReason::from_stderr(stderr).expect("a reason");

        assert_eq!(reason, NotARepositoryReason::DubiousOwnership);
        assert!(reason.to_string().contains("git config --global --add safe.directory"));
    }

    #[test]
    fn discover_rejects_a_missing_path() {
        let dir = TempDir::new().expect("temp dir");

        let error = Repo::discover(&dir.path().join("missing")).expect_err("missing");

        assert!(matches!(error, GitError::NotARepository { .. }), "{error:?}");
    }

    #[test]
    fn discover_with_head_finds_the_repository_and_its_head_from_a_subdirectory() {
        let (dir, _, _, second) = repo_with_function_change();
        let nested = dir.path().join("src");
        fs::create_dir_all(&nested).expect("mkdir");

        let (repo, head) = Repo::discover_with_head(&nested).expect("discover");

        assert_eq!(repo, Repo::discover(dir.path()).expect("discover"));
        assert_eq!(head, second);
    }

    #[test]
    fn discover_with_head_reports_an_unborn_head_as_unknown() {
        let dir = new_repo();

        let error = Repo::discover_with_head(dir.path()).expect_err("unborn");

        assert!(matches!(&error, GitError::UnknownRevision { rev } if rev == "HEAD"), "{error:?}");
    }

    #[test]
    fn discover_with_head_rejects_a_directory_outside_any_repository() {
        let dir = TempDir::new().expect("temp dir");

        let error = Repo::discover_with_head(dir.path()).expect_err("not a repository");

        assert!(
            matches!(error, GitError::NotARepository { reason: NotARepositoryReason::Outside, .. }),
            "{error:?}"
        );
    }

    #[test]
    fn uncommitted_changes_are_none_in_a_clean_worktree() {
        let (_dir, repo, _, _) = repo_with_function_change();

        assert_eq!(repo.uncommitted_changes().expect("snapshot"), None);
    }

    #[test]
    fn uncommitted_changes_include_an_untracked_file() {
        let (dir, repo, _, second) = repo_with_function_change();
        write(dir.path(), "new.txt", "new\n");

        let snapshot = repo.uncommitted_changes().expect("snapshot").expect("changes");

        assert_eq!(snapshot.base, Some(second));
        assert_eq!(tree_files(dir.path(), &snapshot.tree), ["lib.rs", "new.txt"]);
    }

    #[test]
    fn uncommitted_changes_before_the_first_commit_are_compared_with_the_empty_tree() {
        let dir = new_repo();
        let repo = Repo::discover(dir.path()).expect("discover");
        assert_eq!(repo.uncommitted_changes().expect("snapshot"), None);

        write(dir.path(), "first.txt", "first\n");

        let snapshot = repo.uncommitted_changes().expect("snapshot").expect("changes");
        assert_eq!(snapshot.base, None);
    }

    #[test]
    fn resolve_commit_accepts_head_and_short_ids() {
        let (dir, repo, _, second) = repo_with_function_change();
        let short = &second.as_str()[..7];

        assert_eq!(repo.resolve_commit("HEAD").expect("HEAD"), second);
        assert_eq!(repo.resolve_commit(short).expect("short id"), second);
        drop(dir);
    }

    #[test]
    fn resolve_commit_rejects_unknown_revisions() {
        let (_dir, repo, _, _) = repo_with_function_change();

        for rev in ["no-such-branch", "HEAD~5", ""] {
            let error = repo.resolve_commit(rev).expect_err("unknown revision");
            assert!(
                matches!(&error, GitError::UnknownRevision { rev: r } if r == rev),
                "{rev}: {error:?}"
            );
        }
    }

    #[test]
    fn resolve_commit_reports_unborn_head_as_unknown() {
        let dir = new_repo();
        let repo = Repo::discover(dir.path()).expect("discover");

        let error = repo.resolve_commit("HEAD").expect_err("unborn");

        assert!(matches!(error, GitError::UnknownRevision { .. }), "{error:?}");
    }

    #[test]
    fn tree_of_gives_the_tree_a_commit_records() {
        let (dir, repo, first, second) = repo_with_function_change();

        for commit in [first, second] {
            let expected = run_git(dir.path(), &["rev-parse", &format!("{commit}^{{tree}}")]);
            assert_eq!(repo.tree_of(&commit).expect("tree").as_str(), expected);
        }
    }

    #[test]
    fn tree_of_reports_a_missing_commit_as_an_unknown_revision() {
        let (_dir, repo, _, _) = repo_with_function_change();
        let missing: CommitId = "1".repeat(40).parse().expect("id");

        let error = repo.tree_of(&missing).expect_err("missing commit");

        assert!(
            matches!(&error, GitError::UnknownRevision { rev } if rev == missing.as_str()),
            "{error:?}"
        );
    }

    #[test]
    fn check_commits_exist_reads_hundreds_of_ids_in_one_call() {
        let (_dir, repo, first, second) = repo_with_function_change();
        let ids: Vec<CommitId> =
            [first, second].into_iter().cycle().take(crate::event::MAX_REWRITES).collect();

        repo.check_commits_exist(&ids).expect("all exist");
    }

    #[test]
    fn check_commits_exist_names_the_first_id_that_is_not_a_commit() {
        let (dir, repo, first, _) = repo_with_function_change();
        let missing: CommitId = "1".repeat(40).parse().expect("id");
        let tree: CommitId =
            run_git(dir.path(), &["rev-parse", "HEAD^{tree}"]).parse().expect("id");

        for bad in [missing, tree] {
            let error = repo.check_commits_exist(&[first.clone(), bad.clone()]).expect_err("bad");

            assert!(
                matches!(&error, GitError::UnknownRevision { rev } if rev == bad.as_str()),
                "{error:?}"
            );
        }
    }

    #[test]
    fn empty_tree_matches_the_object_format_of_the_repository() {
        for format in ["sha1", "sha256"] {
            let dir = TempDir::new().expect("temp dir");
            run_git(dir.path(), &["init", "-q", &format!("--object-format={format}")]);
            let repo = Repo::discover(dir.path()).expect("discover");

            let empty = repo.empty_tree().expect("empty tree");

            assert_eq!(empty.as_str(), run_git(dir.path(), &["write-tree"]), "{format}");
        }
    }

    #[test]
    fn commit_info_reads_a_root_commit() {
        let dir = new_repo();
        write(dir.path(), "a.txt", "a\n");
        let root =
            commit_all(dir.path(), "Start the project\n\nFirst line of body.\nSecond line.\n");
        let repo = Repo::discover(dir.path()).expect("discover");

        let info = repo.commit_info(&root).expect("info");

        assert_eq!(
            info,
            CommitInfo {
                id: root,
                parents: Vec::new(),
                author_name: "Ada Author".to_owned(),
                author_time_ms: AUTHOR_TIME * 1000,
                committer_time_ms: AUTHOR_TIME * 1000,
                subject: "Start the project".to_owned(),
                body: "First line of body.\nSecond line.".to_owned(),
            }
        );
    }

    #[test]
    fn commit_info_reads_the_committer_time_apart_from_the_author_time() {
        let dir = new_repo();
        write(dir.path(), "a.txt", "a\n");
        commit_all(dir.path(), "Start");
        run_git(dir.path(), &["commit", "-q", "--amend", "--no-edit", "--date=1600000000 +0000"]);
        let repo = Repo::discover(dir.path()).expect("discover");
        let head = repo.resolve_commit("HEAD").expect("head");

        let info = repo.commit_info(&head).expect("info");

        assert_eq!(info.author_time_ms, 1_600_000_000_000);
        assert_eq!(info.committer_time_ms, AUTHOR_TIME * 1000);
    }

    #[test]
    fn commit_info_lists_the_parent() {
        let (_dir, repo, first, second) = repo_with_function_change();

        let info = repo.commit_info(&second).expect("info");

        assert_eq!(info.parents, vec![first]);
        assert_eq!(info.subject, "Charge the base price");
        assert_eq!(info.body, "");
    }

    #[test]
    fn commit_info_lists_the_parent_a_replace_ref_grafts_away() {
        let (dir, repo, first, second) = repo_with_function_change();
        run_git(dir.path(), &["replace", "--graft", second.as_str()]);

        let info = repo.commit_info(&second).expect("info");

        assert_eq!(info.parents, vec![first]);
    }

    #[test]
    fn commit_info_reads_latin1_text_without_an_encoding_header() {
        let dir = new_repo();
        let empty_tree = run_git(dir.path(), &["write-tree"]);
        let mut raw = format!("tree {empty_tree}\n").into_bytes();
        raw.extend_from_slice(b"author J\xf6rg <j@example.com> 1700000000 +0000\n");
        raw.extend_from_slice(b"committer J\xf6rg <j@example.com> 1700000000 +0000\n");
        raw.extend_from_slice(b"\nCaf\xe9 au lait\n\nCr\xe8me.\n");
        let raw_path = dir.path().join("raw-commit");
        fs::write(&raw_path, raw).expect("write raw commit");
        let id: CommitId = run_git(
            dir.path(),
            &["hash-object", "-t", "commit", "-w", raw_path.to_str().expect("utf-8 path")],
        )
        .parse()
        .expect("commit id");
        let repo = Repo::discover(dir.path()).expect("discover");

        let info = repo.commit_info(&id).expect("info");

        assert_eq!(info.author_name, "J\u{fffd}rg");
        assert_eq!(info.subject, "Caf\u{fffd} au lait");
        assert_eq!(info.body, "Cr\u{fffd}me.");
    }

    #[test]
    fn missing_objects_are_reported_as_unknown_revisions() {
        let (dir, repo, first, _) = repo_with_function_change();
        let missing: CommitId = "1".repeat(40).parse().expect("id");
        let missing_tree: TreeId = "2".repeat(40).parse().expect("id");
        let assert_unknown = |result: Result<(), GitError>, expected: &str| {
            let error = result.expect_err("missing object");
            assert!(
                matches!(&error, GitError::UnknownRevision { rev } if rev == expected),
                "{error:?}"
            );
        };

        assert_unknown(repo.commit_info(&missing).map(drop), missing.as_str());
        assert_unknown(repo.commits_in_range(&first, &missing).map(drop), missing.as_str());
        assert_unknown(repo.commits_in_range(&missing, &first).map(drop), missing.as_str());
        assert_unknown(
            diff_of(&repo, &DiffSpec::Commit(missing.clone()), "HEAD").map(drop),
            missing.as_str(),
        );
        assert_unknown(
            diff_of(&repo, &DiffSpec::Range { base: first.clone(), head: missing.clone() }, "HEAD")
                .map(drop),
            missing.as_str(),
        );
        assert_unknown(
            diff_of(
                &repo,
                &DiffSpec::Snapshot(Snapshot { base: Some(first), tree: missing_tree.clone() }),
                "HEAD",
            )
            .map(drop),
            missing_tree.as_str(),
        );
        drop(dir);
    }

    #[test]
    fn commits_in_range_are_oldest_first_and_exclude_base() {
        let dir = new_repo();
        let mut commits = Vec::new();
        for n in 0..4 {
            write(dir.path(), "n.txt", &format!("{n}\n"));
            commits.push(commit_all(dir.path(), &format!("Commit {n}")));
        }
        let repo = Repo::discover(dir.path()).expect("discover");

        let range = repo.commits_in_range(&commits[0], &commits[3]).expect("range");

        assert_eq!(range, commits[1..]);
    }

    #[test]
    fn parents_lists_each_commits_parents_first_parent_first() {
        let dir = new_repo();
        write(dir.path(), "main.txt", "main\n");
        let root = commit_all(dir.path(), "Main");
        run_git(dir.path(), &["checkout", "-q", "-b", "topic"]);
        write(dir.path(), "topic.txt", "topic\n");
        let topic = commit_all(dir.path(), "Topic");
        run_git(dir.path(), &["checkout", "-q", "main"]);
        write(dir.path(), "main.txt", "main 2\n");
        let main = commit_all(dir.path(), "Main 2");
        run_git(dir.path(), &["merge", "-q", "--no-ff", "-m", "Merge topic", "topic"]);
        let repo = Repo::discover(dir.path()).expect("discover");
        let merge = repo.resolve_commit("HEAD").expect("merge");

        let parents = repo.parents(&[merge.clone(), topic.clone(), root.clone()]).expect("parents");

        assert_eq!(parents.len(), 3);
        assert_eq!(parents[&merge], [main, topic.clone()]);
        assert_eq!(parents[&topic], std::slice::from_ref(&root));
        assert_eq!(parents[&root], []);
        let missing: CommitId = "1".repeat(40).parse().unwrap();
        assert!(matches!(
            repo.parents(&[root, missing]),
            Err(GitError::UnknownRevision { rev }) if rev == "1".repeat(40)
        ));
    }

    #[test]
    fn diff_of_a_commit_shows_the_whole_changed_function() {
        let (_dir, repo, _, second) = repo_with_function_change();

        let diff = diff_of(&repo, &DiffSpec::Commit(second), "HEAD").expect("diff");

        assert_whole_function_changed(&diff);
    }

    #[test]
    fn diff_shows_the_code_between_two_changes_near_each_other() {
        let source = |first: &str, last: &str| {
            format!(
                "fn first() -> u32 {{\n    {first}\n}}\n\nfn guard(user: u32) -> bool {{\n    \
                 let owner = owner_of();\n    log(user);\n    log(owner);\n    user == owner\n}}\n\n\
                 fn last() -> u32 {{\n    {last}\n}}\n"
            )
        };
        let dir = new_repo();
        write(dir.path(), "lib.rs", &source("1", "1"));
        commit_all(dir.path(), "Add guard");
        write(dir.path(), "lib.rs", &source("2", "2"));
        let second = commit_all(dir.path(), "Change the functions around it");
        let repo = Repo::discover(dir.path()).expect("discover");

        let diff = diff_of(&repo, &DiffSpec::Commit(second), "HEAD").expect("diff");

        assert!(diff.contains("\n     user == owner\n"), "{diff}");
        assert_eq!(diff.matches("\n@@ ").count(), 1, "{diff}");
    }

    #[test]
    fn diff_of_a_root_commit_shows_added_files() {
        let (_dir, repo, first, _) = repo_with_function_change();

        let diff = diff_of(&repo, &DiffSpec::Commit(first), "HEAD").expect("diff");

        assert!(diff.contains("--- /dev/null\n+++ b/lib.rs"), "{diff}");
    }

    #[test]
    fn diff_of_a_merge_commit_is_against_its_first_parent() {
        let dir = new_repo();
        write(dir.path(), "main.txt", "main\n");
        commit_all(dir.path(), "Main");
        run_git(dir.path(), &["checkout", "-q", "-b", "topic"]);
        write(dir.path(), "topic.txt", "topic\n");
        commit_all(dir.path(), "Topic");
        run_git(dir.path(), &["checkout", "-q", "main"]);
        write(dir.path(), "main.txt", "main 2\n");
        commit_all(dir.path(), "Main 2");
        run_git(dir.path(), &["merge", "-q", "--no-ff", "-m", "Merge topic", "topic"]);
        let repo = Repo::discover(dir.path()).expect("discover");
        let merge = repo.resolve_commit("HEAD").expect("merge");

        let diff = diff_of(&repo, &DiffSpec::Commit(merge), "HEAD").expect("diff");

        assert!(diff.contains("+++ b/topic.txt"), "{diff}");
        assert!(!diff.contains("main.txt"), "{diff}");
    }

    #[test]
    fn diff_of_a_range_covers_only_the_commits_after_the_merge_base() {
        let dir = new_repo();
        write(dir.path(), "shared.txt", "shared\n");
        let fork = commit_all(dir.path(), "Fork point");
        run_git(dir.path(), &["checkout", "-q", "-b", "feature"]);
        write(dir.path(), "feature.txt", "feature\n");
        let head = commit_all(dir.path(), "Add feature");
        run_git(dir.path(), &["checkout", "-q", "main"]);
        write(dir.path(), "main.txt", "main\n");
        let base = commit_all(dir.path(), "Add main");
        let repo = Repo::discover(dir.path()).expect("discover");

        let diff =
            diff_of(&repo, &DiffSpec::Range { base: base.clone(), head: head.clone() }, "HEAD")
                .expect("diff");

        assert_eq!(repo.commits_in_range(&base, &head).expect("range"), [head]);
        assert_ne!(base, fork);
        assert!(diff.contains("+++ b/feature.txt"), "{diff}");
        assert!(!diff.contains("main.txt"), "{diff}");
    }

    #[test]
    fn diff_of_a_range_without_shared_history_names_both_commits() {
        let dir = new_repo();
        write(dir.path(), "a.txt", "a\n");
        let base = commit_all(dir.path(), "First history");
        run_git(dir.path(), &["checkout", "-q", "--orphan", "other"]);
        write(dir.path(), "b.txt", "b\n");
        let head = commit_all(dir.path(), "Second history");
        let repo = Repo::discover(dir.path()).expect("discover");

        let error =
            diff_of(&repo, &DiffSpec::Range { base: base.clone(), head: head.clone() }, "HEAD")
                .expect_err("no merge base");

        assert!(
            matches!(&error, GitError::NoMergeBase { base: b, head: h } if *b == base.as_str() && *h == head.as_str()),
            "{error:?}"
        );
    }

    #[test]
    fn diff_of_a_range_reports_a_missing_commit_as_an_unknown_revision() {
        let (_dir, repo, first, _) = repo_with_function_change();
        let missing: CommitId = "0123456789abcdef0123456789abcdef01234567".parse().expect("id");

        let error = diff_of(&repo, &DiffSpec::Range { base: first, head: missing.clone() }, "HEAD")
            .expect_err("missing");

        assert!(
            matches!(&error, GitError::UnknownRevision { rev } if *rev == missing.as_str()),
            "{error:?}"
        );
    }

    #[test]
    fn diff_of_a_range_shows_the_whole_changed_function() {
        let (_dir, repo, first, second) = repo_with_function_change();

        let diff =
            diff_of(&repo, &DiffSpec::Range { base: first, head: second }, "HEAD").expect("diff");

        assert_whole_function_changed(&diff);
    }

    #[test]
    fn diff_of_a_snapshot_compares_it_with_the_head_it_was_taken_on() {
        let dir = new_repo();
        write(dir.path(), "lib.rs", &source_with_total("items.iter().sum()"));
        let first = commit_all(dir.path(), "Add price");
        write(dir.path(), "lib.rs", &source_with_total("items.iter().sum::<u32>() + base"));
        let repo = Repo::discover(dir.path()).expect("discover");
        let snapshot = repo.snapshot_worktree().expect("snapshot");
        commit_all(dir.path(), "Charge the base price");

        let diff = diff_of(&repo, &DiffSpec::Snapshot(snapshot.clone()), "HEAD").expect("diff");

        assert_eq!(snapshot.base, Some(first));
        assert_whole_function_changed(&diff);
    }

    #[test]
    fn diff_shows_a_text_file_over_1_mib_as_binary_without_reading_its_lines() {
        let dir = new_repo();
        write(dir.path(), "small.csv", "id,total\n");
        commit_all(dir.path(), "Add a small table");
        write(dir.path(), "large.csv", &"1,2\n".repeat(300_000));
        write(dir.path(), "small.csv", "id,total\n1,2\n");
        let second = commit_all(dir.path(), "Add a large table");
        let repo = Repo::discover(dir.path()).expect("discover");

        let diff = diff_of(&repo, &DiffSpec::Commit(second), "HEAD").expect("diff");

        assert!(diff.contains("Binary files /dev/null and b/large.csv differ"), "{diff}");
        assert!(diff.contains("+1,2\n"), "{diff}");
        assert!(diff.len() < 1024, "{} bytes", diff.len());
    }

    #[test]
    fn diff_reads_the_attributes_of_the_given_tree_not_those_of_the_change_or_worktree() {
        let dir = new_repo();
        fs::create_dir(dir.path().join("sub")).expect("mkdir");
        write(dir.path(), "lib.py", "x = 1\n");
        write(dir.path(), "sub/mod.py", "y = 1\n");
        let first = commit_all(dir.path(), "Start");
        write(dir.path(), ".gitattributes", "* -diff\n");
        write(dir.path(), "sub/.gitattributes", "* -diff\n");
        write(dir.path(), "lib.py", "x = 2\n");
        write(dir.path(), "sub/mod.py", "y = 2\n");
        let second = commit_all(dir.path(), "Hide the change");
        write(dir.path(), "sub/.gitattributes", "* binary\n");
        let repo = Repo::discover(dir.path()).expect("discover");

        let before =
            diff_of(&repo, &DiffSpec::Commit(second.clone()), first.as_str()).expect("diff");
        let after =
            diff_of(&repo, &DiffSpec::Commit(second.clone()), second.as_str()).expect("diff");

        for shown in ["+* -diff", "+x = 2", "+y = 2"] {
            assert!(before.contains(shown), "{shown}: {before}");
        }
        assert!(after.contains("Binary files a/lib.py and b/lib.py differ"), "{after}");
        assert!(after.contains("Binary files a/sub/mod.py and b/sub/mod.py differ"), "{after}");
        assert_eq!(temporary_index_leftovers(&repo), Vec::<String>::new());
    }

    #[test]
    fn diff_of_a_snapshot_with_unborn_head_compares_with_the_empty_tree() {
        let dir = new_repo();
        write(dir.path(), "new.txt", "hello\n");
        let repo = Repo::discover(dir.path()).expect("discover");
        let snapshot = repo.snapshot_worktree().expect("snapshot");

        let diff = diff_of(&repo, &DiffSpec::Snapshot(snapshot.clone()), snapshot.tree.as_str())
            .expect("diff");

        assert_eq!(snapshot.base, None);
        assert!(diff.contains("--- /dev/null\n+++ b/new.txt"), "{diff}");
    }

    #[test]
    fn diff_ignores_repository_settings_that_change_its_format() {
        let (dir, repo, first, second) = repo_with_function_change();
        for (key, value) in [
            ("diff.noprefix", "true"),
            ("diff.mnemonicPrefix", "true"),
            ("color.ui", "always"),
            ("diff.external", "false"),
            ("diff.suppressBlankEmpty", "true"),
            ("diff.submodule", "log"),
        ] {
            run_git(dir.path(), &["config", key, value]);
        }
        run_git(dir.path(), &["reset", "-q", "--hard", first.as_str()]);
        write(dir.path(), "lib.rs", &source_with_total("items.iter().sum::<u32>() + base"));
        let snapshot = repo.snapshot_worktree().expect("snapshot");

        for spec in [
            DiffSpec::Commit(second.clone()),
            DiffSpec::Range { base: first, head: second },
            DiffSpec::Snapshot(snapshot),
        ] {
            let diff = diff_of(&repo, &spec, "HEAD").expect("diff");

            assert_whole_function_changed(&diff);
            assert!(!diff.contains('\u{1b}'), "{spec:?}: {diff}");
        }
    }

    #[test]
    fn snapshot_includes_untracked_files_and_leaves_the_index_alone() {
        let (dir, repo, _, second) = repo_with_function_change();
        write(dir.path(), "lib.rs", "changed\n");
        write(dir.path(), "untracked.txt", "new\n");
        write(dir.path(), ".gitignore", "ignored.txt\n");
        write(dir.path(), "ignored.txt", "secret\n");
        let index = repo.common_dir().join("index");
        let status_before = run_git(dir.path(), &["status", "--porcelain"]);
        let index_before = fs::read(&index).expect("index");

        let snapshot = repo.snapshot_worktree().expect("snapshot");

        assert_eq!(snapshot.base, Some(second));
        assert_eq!(
            tree_files(dir.path(), &snapshot.tree),
            [".gitignore", "lib.rs", "untracked.txt"]
        );
        assert_eq!(run_git(dir.path(), &["status", "--porcelain"]), status_before);
        assert_eq!(fs::read(&index).expect("index"), index_before);
        assert_eq!(temporary_index_leftovers(&repo), Vec::<String>::new());
    }

    /// A repository whose index and whose only file, edited since the commit without a
    /// change in size, all carry the same modification time.
    fn repo_edited_in_the_same_second_as_its_index() -> (TempDir, Repo, CommitId) {
        let dir = new_repo();
        run_git(dir.path(), &["config", "core.trustctime", "false"]);
        let file = dir.path().join("calc.py");
        let one_second = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_700_000_000);
        let set_mtime = |path: &Path| {
            let handle = OpenOptions::new().write(true).open(path).expect("open");
            handle.set_modified(one_second).expect("set mtime");
        };
        write(dir.path(), "calc.py", "total = 1\n");
        set_mtime(&file);
        let head = commit_all(dir.path(), "Add total");
        write(dir.path(), "calc.py", "total = 2\n");
        set_mtime(&file);
        let repo = Repo::discover(dir.path()).expect("discover");
        set_mtime(&repo.common_dir().join("index"));
        (dir, repo, head)
    }

    #[test]
    fn snapshot_sees_an_edit_made_in_the_same_second_as_the_index() {
        let (_dir, repo, head) = repo_edited_in_the_same_second_as_its_index();

        let snapshot = repo.snapshot_worktree().expect("snapshot");

        assert_ne!(snapshot.tree, repo.tree_of(&head).expect("tree"));
    }

    #[test]
    fn snapshot_hashes_every_file_when_the_index_mtime_cannot_be_kept() {
        let (dir, repo, head) = repo_edited_in_the_same_second_as_its_index();
        write(dir.path(), "untracked.txt", "new\n");
        let index = repo.common_dir().join("index");
        let index_before = fs::read(&index).expect("index");
        let refuse: SetMtime = |_, _| Err(io::Error::other("not supported here"));

        let snapshot = repo.snapshot_worktree_keeping_mtime_with(refuse).expect("snapshot");

        assert_eq!(snapshot.base, Some(head));
        assert_eq!(tree_files(dir.path(), &snapshot.tree), ["calc.py", "untracked.txt"]);
        let calc = run_git(dir.path(), &["show", &format!("{}:calc.py", snapshot.tree)]);
        assert_eq!(calc, "total = 2");
        assert_eq!(fs::read(&index).expect("index"), index_before);
        assert_eq!(temporary_index_leftovers(&repo), Vec::<String>::new());
    }

    #[test]
    fn snapshot_works_before_the_index_exists() {
        let dir = new_repo();
        write(dir.path(), "first.txt", "first\n");
        let repo = Repo::discover(dir.path()).expect("discover");
        let index = repo.common_dir().join("index");
        assert!(!index.exists());

        let snapshot = repo.snapshot_worktree().expect("snapshot");

        assert_eq!(tree_files(dir.path(), &snapshot.tree), ["first.txt"]);
        assert!(!index.exists());
        assert_eq!(temporary_index_leftovers(&repo), Vec::<String>::new());
    }

    #[test]
    fn snapshot_of_a_sparse_checkout_includes_new_files_outside_the_cone() {
        let dir = new_repo();
        fs::create_dir_all(dir.path().join("inside")).expect("mkdir");
        fs::create_dir_all(dir.path().join("outside")).expect("mkdir");
        write(dir.path(), "inside/kept.txt", "kept\n");
        write(dir.path(), "outside/hidden.txt", "hidden\n");
        commit_all(dir.path(), "Two directories");
        run_git(dir.path(), &["sparse-checkout", "set", "--cone", "inside"]);
        fs::create_dir_all(dir.path().join("outside")).expect("mkdir");
        write(dir.path(), "outside/new.txt", "new\n");
        let repo = Repo::discover(dir.path()).expect("discover");

        let snapshot = repo.snapshot_worktree().expect("snapshot");

        assert_eq!(
            tree_files(dir.path(), &snapshot.tree),
            ["inside/kept.txt", "outside/hidden.txt", "outside/new.txt"]
        );
        assert_eq!(temporary_index_leftovers(&repo), Vec::<String>::new());
    }

    #[test]
    fn snapshot_leaves_no_shared_index_behind_when_the_repository_splits_its_index() {
        let (dir, repo, _, _) = repo_with_function_change();
        run_git(dir.path(), &["config", "core.splitIndex", "true"]);
        run_git(dir.path(), &["update-index", "--split-index"]);
        let shared_indexes = || {
            fs::read_dir(repo.common_dir())
                .expect("read git dir")
                .filter(|entry| {
                    entry
                        .as_ref()
                        .expect("entry")
                        .file_name()
                        .to_string_lossy()
                        .starts_with("sharedindex.")
                })
                .count()
        };
        let before = shared_indexes();
        write(dir.path(), "untracked.txt", "new\n");

        let snapshot = repo.snapshot_worktree().expect("snapshot");

        assert!(tree_files(dir.path(), &snapshot.tree).contains(&"untracked.txt".to_owned()));
        assert_eq!(shared_indexes(), before);
        assert_eq!(temporary_index_leftovers(&repo), Vec::<String>::new());
    }

    #[test]
    fn diff_paths_lists_additions_deletions_changes_and_renames_without_quoting() {
        let dir = new_repo();
        let lines = (0..20).map(|n| format!("line {n}\n")).collect::<Vec<_>>().concat();
        write(dir.path(), "kept.rs", "a\n");
        write(dir.path(), "gone.rs", "b\n");
        write(dir.path(), "old name.rs", &lines);
        commit_all(dir.path(), "Start");
        fs::remove_file(dir.path().join("gone.rs")).expect("remove");
        fs::rename(dir.path().join("old name.rs"), dir.path().join("naïve\tname.rs"))
            .expect("rename");
        write(dir.path(), "kept.rs", "c\n");
        write(dir.path(), "new.rs", "d\n");
        let commit = commit_all(dir.path(), "Change");
        let repo = Repo::discover(dir.path()).expect("discover");

        let listed = repo.diff_paths(pairing(&DiffSpec::Commit(commit))).expect("paths");

        let path = |path: &str| Some(path.to_owned());
        assert_eq!(
            listed,
            [
                DiffPath { old_path: path("gone.rs"), new_path: None },
                DiffPath { old_path: path("kept.rs"), new_path: path("kept.rs") },
                DiffPath { old_path: path("old name.rs"), new_path: path("naïve\tname.rs") },
                DiffPath { old_path: None, new_path: path("new.rs") },
            ]
        );
    }

    /// A commit that moves `files` files, each changed a little on the way.
    fn commit_moving_files(dir: &Path, files: usize) -> CommitId {
        let body = |file: usize| {
            (0..20).fold(String::new(), |text, line| text + &format!("file {file} line {line}\n"))
        };
        for folder in ["old", "new"] {
            fs::create_dir(dir.join(folder)).expect("mkdir");
        }
        for file in 0..files {
            write(dir, &format!("old/{file}.txt"), &body(file));
        }
        commit_all(dir, "Add files");
        for file in 0..files {
            fs::remove_file(dir.join(format!("old/{file}.txt"))).expect("remove");
            write(dir, &format!("new/moved-{file}.txt"), &(body(file) + "one more\n"));
        }
        commit_all(dir, "Move files")
    }

    #[test]
    fn renames_are_paired_up_to_a_fixed_number_of_files_whatever_the_settings_say() {
        for (files, paired) in [(400, true), (401, false)] {
            let dir = new_repo();
            run_git(dir.path(), &["config", "diff.renameLimit", if paired { "1" } else { "0" }]);
            let spec = DiffSpec::Commit(commit_moving_files(dir.path(), files));
            let repo = Repo::discover(dir.path()).expect("discover");

            let listed = repo.diff_paths(pairing(&spec)).expect("paths");
            let text = diff_of(&repo, &spec, "HEAD").expect("diff");

            let renamed =
                listed.iter().filter(|file| file.old_path.is_some() && file.new_path.is_some());
            assert_eq!(renamed.count(), if paired { files } else { 0 });
            assert_eq!(listed.len(), if paired { files } else { 2 * files });
            assert_eq!(text.contains("\nrename from "), paired);
        }
    }

    #[test]
    fn renames_shown_apart_are_a_deleted_and_an_added_file_in_the_listing_and_the_diff() {
        let dir = new_repo();
        let spec = DiffSpec::Commit(commit_moving_files(dir.path(), 2));
        let repo = Repo::discover(dir.path()).expect("discover");
        let attributes = repo.attributes_of("HEAD").expect("attributes");
        let apart = Diffed { spec: &spec, renames: Renames::Apart };

        let listed = repo.diff_paths(apart).expect("paths");
        let read =
            repo.diff(apart, &attributes, &[], Content::AsGitSays, usize::MAX).expect("diff");

        assert_eq!(listed.len(), 4);
        assert!(listed.iter().all(|file| file.old_path.is_none() || file.new_path.is_none()));
        assert_eq!(read.text.matches("\ndeleted file mode ").count(), 2);
        assert_eq!(read.text.matches("\nnew file mode ").count(), 2);
        assert!(!read.text.contains("\nrename from "));
    }

    #[test]
    fn a_change_git_cannot_diff_in_time_is_given_up() {
        let (_dir, repo, _, second) = repo_with_function_change();
        let attributes = repo.attributes_of(second.as_str()).expect("attributes");
        let spec = DiffSpec::Commit(second);

        let listed = repo.diff_paths_within(pairing(&spec), Duration::ZERO).map(drop);
        let diffed = repo
            .diff_within(
                pairing(&spec),
                &attributes,
                &[],
                Content::AsGitSays,
                1 << 20,
                Duration::ZERO,
            )
            .map(drop);

        for read in [listed, diffed] {
            assert!(
                matches!(read, Err(GitError::TimedOut { limit: Duration::ZERO, .. })),
                "{read:?}"
            );
        }
    }

    #[test]
    fn a_program_that_never_stops_printing_is_stopped_past_the_limit() {
        let mut command = Command::new("yes");

        let read = stdout_within(&mut command, &[], 3, Duration::from_secs(60)).expect("cut");

        assert_eq!(read, (b"y\ny".to_vec(), true));
    }

    #[test]
    fn commit_info_never_compares_the_contents_of_moved_files() {
        let dir = new_repo();
        let commit = commit_moving_files(dir.path(), 2);
        let listing = run_git(dir.path(), &["ls-tree", "-r", "HEAD"]);
        for blob in listing.lines().filter_map(|line| line.split_whitespace().nth(2)) {
            let (folder, name) = blob.split_at(2);
            fs::remove_file(dir.path().join(".git/objects").join(folder).join(name))
                .expect("remove the blob");
        }

        let info = Repo::discover(dir.path()).unwrap().commit_info(&commit).expect("info");

        assert_eq!(info.subject, "Move files");
    }

    #[test]
    fn diff_stops_git_past_the_limit_and_keeps_the_whole_files_apart_from_the_next_ones_lines() {
        let dir = new_repo();
        let lines = (0..50).map(|n| format!("line {n}\n")).collect::<Vec<_>>().concat();
        for name in ["a.rs", "b.rs", "c.rs"] {
            write(dir.path(), name, &lines);
        }
        let commit = commit_all(dir.path(), "Add");
        let repo = Repo::discover(dir.path()).expect("discover");
        let attributes = repo.attributes_of(commit.as_str()).expect("attributes");
        let spec = DiffSpec::Commit(commit);
        let whole = repo
            .diff(pairing(&spec), &attributes, &[], Content::AsGitSays, usize::MAX)
            .expect("diff");
        let first_file = whole.text.find("diff --git a/b.rs").expect("second file");

        let cut = repo
            .diff(pairing(&spec), &attributes, &[], Content::AsGitSays, first_file + 30)
            .expect("diff");

        assert!(!whole.cut);
        assert_eq!(
            cut,
            DiffText {
                text: whole.text[..first_file].to_owned(),
                cut: true,
                unfinished: "diff --git a/b.rs b/b.rs\n".to_owned(),
            }
        );
    }

    #[test]
    fn generated_paths_lists_only_paths_marked_set_or_true() {
        let dir = new_repo();
        write(
            dir.path(),
            ".gitattributes",
            "gen/** linguist-generated\n\
             schema.rs linguist-generated=true\n\
             unset.rs -linguist-generated\n\
             false.rs linguist-generated=false\n\
             other.rs linguist-vendored\n",
        );
        let commit = commit_all(dir.path(), "Mark generated code");
        let repo = Repo::discover(dir.path()).expect("discover");

        let generated = repo
            .generated_paths(
                &repo.attributes_of(commit.as_str()).expect("attributes"),
                &["gen/api.rs", "src/schema.rs", "unset.rs", "false.rs", "other.rs", "plain.rs"],
            )
            .expect("check attributes");

        assert_eq!(generated, HashSet::from(["gen/api.rs".to_owned(), "src/schema.rs".to_owned()]));
        assert_eq!(temporary_index_leftovers(&repo), Vec::<String>::new());
    }

    #[test]
    fn generated_paths_reads_the_attributes_of_the_tree_not_the_worktree() {
        let dir = new_repo();
        write(dir.path(), ".gitattributes", "gen.rs linguist-generated\n");
        write(dir.path(), "gen.rs", "fn generated() {}\n");
        write(dir.path(), "lib.rs", "fn written() {}\n");
        let commit = commit_all(dir.path(), "Add code");
        write(dir.path(), ".gitattributes", "* linguist-generated\n");
        let repo = Repo::discover(dir.path()).expect("discover");

        let generated = repo
            .generated_paths(
                &repo.attributes_of(commit.as_str()).expect("attributes"),
                &["gen.rs", "lib.rs"],
            )
            .expect("check attributes");

        assert_eq!(generated, HashSet::from(["gen.rs".to_owned()]));
    }

    #[test]
    fn generated_paths_reads_a_snapshot_tree() {
        let dir = new_repo();
        write(dir.path(), "lib.rs", "fn written() {}\n");
        commit_all(dir.path(), "Add code");
        write(dir.path(), ".gitattributes", "lib.rs linguist-generated\n");
        let repo = Repo::discover(dir.path()).expect("discover");
        let snapshot = repo.snapshot_worktree().expect("snapshot");

        let generated = repo
            .generated_paths(
                &repo.attributes_of(snapshot.tree.as_str()).expect("attributes"),
                &["lib.rs"],
            )
            .expect("check attributes");

        assert_eq!(generated, HashSet::from(["lib.rs".to_owned()]));
    }

    #[test]
    fn generated_paths_handles_spaces_and_non_ascii_characters() {
        let dir = new_repo();
        write(dir.path(), ".gitattributes", "*é.rs linguist-generated\n");
        let commit = commit_all(dir.path(), "Mark generated code");
        let repo = Repo::discover(dir.path()).expect("discover");

        let generated = repo
            .generated_paths(
                &repo.attributes_of(commit.as_str()).expect("attributes"),
                &["dir with space/naïve é.rs", "dir with space/plain.rs"],
            )
            .expect("check attributes");

        assert_eq!(generated, HashSet::from(["dir with space/naïve é.rs".to_owned()]));
    }

    #[test]
    fn generated_paths_reads_more_output_than_a_pipe_holds() {
        let dir = new_repo();
        write(dir.path(), ".gitattributes", "*.gen.rs linguist-generated\n");
        let commit = commit_all(dir.path(), "Mark generated code");
        let repo = Repo::discover(dir.path()).expect("discover");
        let paths: Vec<String> =
            (0..20_000).map(|i| format!("src/module_{i:05}/file.gen.rs")).collect();
        let paths: Vec<&str> = paths.iter().map(String::as_str).collect();

        let attributes = repo.attributes_of(commit.as_str()).expect("attributes");
        let generated = repo.generated_paths(&attributes, &paths).expect("check attributes");

        assert_eq!(generated.len(), paths.len());
    }

    #[test]
    fn attributes_of_a_missing_tree_is_an_unknown_revision() {
        let dir = new_repo();
        let repo = Repo::discover(dir.path()).expect("discover");
        let missing = "0123456789abcdef0123456789abcdef01234567";

        let error = repo.attributes_of(missing).expect_err("missing tree");

        assert!(matches!(&error, GitError::UnknownRevision { rev } if rev == missing), "{error:?}");
        assert_eq!(temporary_index_leftovers(&repo), Vec::<String>::new());
    }

    #[test]
    fn generated_paths_of_no_paths_does_not_run_git() {
        let dir = new_repo();
        let repo = Repo::discover(dir.path()).expect("discover");
        let empty = repo.empty_tree().expect("empty tree");
        let attributes = repo.attributes_of(empty.as_str()).expect("attributes");
        drop(dir);

        assert_eq!(repo.generated_paths(&attributes, &[]).expect("no paths"), HashSet::new());
        assert!(
            repo.generated_paths(&attributes, &["a.rs"]).is_err(),
            "git fails without a worktree"
        );
    }

    #[test]
    fn generated_paths_ignores_an_inherited_attribute_source() {
        // Setting the variable in this process would need `unsafe`, which the workspace
        // forbids, so another test runs in a child process that inherits it.
        let child = "git::tests::generated_paths_lists_only_paths_marked_set_or_true";
        let output = Command::new(std::env::current_exe().expect("test binary"))
            .args([child, "--exact", "--test-threads=1"])
            .env("GIT_ATTR_SOURCE", "garbage")
            .output()
            .expect("run test binary");

        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(output.status.success() && stdout.contains("1 passed"), "{stdout}");
    }

    #[test]
    fn object_ids_accept_full_lowercase_hex() {
        let sha1 = "a".repeat(40);
        let sha256 = "0123456789abcdef".repeat(4);

        assert_eq!(sha1.parse::<CommitId>().expect("sha1").as_str(), sha1);
        assert_eq!(sha256.parse::<TreeId>().expect("sha256").to_string(), sha256);
    }

    #[test]
    fn object_ids_reject_anything_else() {
        let rejected = [
            String::new(),
            "a".repeat(39),
            "a".repeat(41),
            "a".repeat(63),
            "a".repeat(65),
            "A".repeat(40),
            "g".repeat(40),
            format!(" {}", "a".repeat(39)),
            "HEAD".to_owned(),
        ];
        for value in rejected {
            assert!(value.parse::<CommitId>().is_err(), "{value:?}");
            assert!(value.parse::<TreeId>().is_err(), "{value:?}");
        }
    }

    #[test]
    fn git_dir_is_the_common_dir_in_the_main_worktree_and_its_own_in_a_linked_one() {
        let dir = new_repo();
        run_git(dir.path(), &["commit", "-q", "--allow-empty", "-m", "First"]);
        let linked = TempDir::new().expect("temp dir");
        let linked_path = linked.path().join("side");
        run_git(
            dir.path(),
            &["worktree", "add", "-q", "-b", "side", linked_path.to_str().expect("utf-8")],
        );
        let main = Repo::discover(dir.path()).expect("repo");
        let side = Repo::discover(&linked_path).expect("repo");

        assert_eq!(main.git_dir().expect("git dir"), main.common_dir());
        assert_eq!(side.git_dir().expect("git dir"), main.common_dir().join("worktrees/side"));
    }

    #[test]
    fn ignores_follows_the_repositorys_ignore_files_for_a_path_that_does_not_exist() {
        let dir = new_repo();
        run_git(dir.path(), &["config", "core.excludesFile", "/dev/null"]);
        write(dir.path(), ".gitignore", "/ignored/\n");
        let repo = Repo::discover(dir.path()).expect("repo");
        let worktree = repo.worktree().to_owned();

        assert!(repo.ignores(&worktree.join("ignored/file")).expect("check-ignore"));
        assert!(!repo.ignores(&worktree.join("kept/file")).expect("check-ignore"));
        assert!(!repo.ignores(Path::new("/elsewhere/ignored/file")).expect("check-ignore"));
    }

    #[test]
    fn long_stderr_is_shortened_on_a_character_boundary() {
        let text = "é".repeat(STDERR_LIMIT);

        let short = shorten(&text);

        assert!(short.len() <= STDERR_LIMIT + '…'.len_utf8());
        assert!(short.ends_with('…'));
    }
}
