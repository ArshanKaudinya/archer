//! Typed access to git, run through the `git` command.

use std::ffi::OsStr;
use std::fmt;
use std::fs::{self, File, OpenOptions};
use std::io;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus, Output, Stdio};
use std::str::FromStr;
use std::sync::atomic::{AtomicU64, Ordering};

const STDERR_LIMIT: usize = 2048;
const SNAPSHOT_INDEX_PREFIX: &str = "archer-snapshot-index";

/// Variables that point git at a repository other than its working directory. An engine
/// started from inside a git hook would otherwise inherit them and act on the wrong repository.
const REPOSITORY_ENV_VARS: &[&str] = &[
    "GIT_ALTERNATE_OBJECT_DIRECTORIES",
    "GIT_COMMON_DIR",
    "GIT_DIR",
    "GIT_INDEX_FILE",
    "GIT_NAMESPACE",
    "GIT_OBJECT_DIRECTORY",
    "GIT_PREFIX",
    "GIT_WORK_TREE",
];

const DIFF_FLAGS: &[&str] = &[
    "--no-color",
    "--no-ext-diff",
    "--no-textconv",
    "--src-prefix=a/",
    "--dst-prefix=b/",
    "--submodule=short",
    "-M",
    "--function-context",
];

/// Why a git operation failed.
#[derive(Debug, thiserror::Error)]
pub enum GitError {
    /// The path is not a directory inside a git worktree.
    #[error("{} is not a directory inside a git worktree; run Archer from inside one", path.display())]
    NotARepository {
        /// The path that was checked.
        path: PathBuf,
    },
    /// The `git` executable could not be found.
    #[error("could not run git: install git and make sure it is on PATH")]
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

/// A string that is not a full git object id.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("`{value}` is not a git object id: expected 40 or 64 lowercase hexadecimal characters")]
pub struct InvalidObjectId {
    value: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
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
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct CommitId(ObjectId);

impl CommitId {
    /// The id as lowercase hex.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0.0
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
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct TreeId(ObjectId);

impl TreeId {
    /// The id as lowercase hex.
    #[must_use]
    pub fn as_str(&self) -> &str {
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
    pub id: CommitId,
    /// Parent commits, first parent first. Empty for a root commit.
    pub parents: Vec<CommitId>,
    /// The author's name as recorded in the commit.
    pub author_name: String,
    /// When the commit was authored, in Unix milliseconds.
    pub author_time_ms: i64,
    /// The first paragraph of the message, joined onto one line.
    pub subject: String,
    /// The rest of the message, without trailing whitespace.
    pub body: String,
}

/// Which change to diff.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DiffSpec {
    /// One commit against its first parent, or against nothing for a root commit.
    Commit(CommitId),
    /// `base` against `head`.
    Range {
        /// The older side.
        base: CommitId,
        /// The newer side.
        head: CommitId,
    },
    /// A snapshot's tree against the commit it was taken on, or against the empty tree
    /// if it was taken before the first commit.
    Snapshot(Snapshot),
}

/// The worktree recorded as a tree, together with the `HEAD` it was taken against.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Snapshot {
    /// `HEAD` when the snapshot was taken, or `None` while `HEAD` was unborn.
    pub base: Option<CommitId>,
    /// Every file in the worktree at that moment.
    pub tree: TreeId,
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
        if !path.is_dir() {
            return Err(GitError::NotARepository { path: path.to_owned() });
        }
        let mut command = git(path, &["rev-parse", "--show-toplevel", "--git-common-dir"]);
        let output = output(&mut command)?;
        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            if stderr.contains("not a git repository") {
                return Err(GitError::NotARepository { path: path.to_owned() });
            }
            return Err(command_failed(&command, &output));
        }
        let stdout = utf8_path(output.stdout)?;
        let mut lines = stdout.lines();
        let (Some(worktree), Some(common_dir), None) = (lines.next(), lines.next(), lines.next())
        else {
            return Err(unexpected(&command, "expected exactly two lines"));
        };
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
            "--format=%P%x00%an%x00%at%x00%s%x00%b",
            id.as_str(),
        ]);
        let bytes = stdout_naming(&mut command, &[id.as_str()])?;
        let stdout = String::from_utf8_lossy(&bytes);
        let mut fields = stdout.splitn(5, '\0');
        let (Some(parents), Some(author_name), Some(author_time), Some(subject), Some(body)) =
            (fields.next(), fields.next(), fields.next(), fields.next(), fields.next())
        else {
            return Err(unexpected(&command, "expected five NUL-separated fields"));
        };
        let parents = parse_ids(&command, parents.split_whitespace())?;
        let author_time_ms = author_time
            .parse::<i64>()
            .ok()
            .and_then(|seconds| seconds.checked_mul(1000))
            .ok_or_else(|| unexpected(&command, "author time is not a Unix time in seconds"))?;
        Ok(CommitInfo {
            id: id.clone(),
            parents,
            author_name: author_name.to_owned(),
            author_time_ms,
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
    pub fn commits_in_range(
        &self,
        base: &CommitId,
        head: &CommitId,
    ) -> Result<Vec<CommitId>, GitError> {
        let exclude_base = format!("^{base}");
        let mut command =
            self.git(&["rev-list", "--topo-order", "--reverse", &exclude_base, head.as_str()]);
        let bytes = stdout_naming(&mut command, &[base.as_str(), head.as_str()])?;
        let stdout = utf8(&command, bytes)?;
        parse_ids(&command, stdout.lines())
    }

    /// Records every file in the worktree as a tree, untracked files included and ignored
    /// files excluded, together with the `HEAD` it was taken against. The user's index is
    /// left untouched: git works on a temporary copy of it, which is removed afterwards
    /// whatever happens.
    ///
    /// # Errors
    ///
    /// Any [`GitError`], including [`GitError::Io`] when the index cannot be copied.
    pub fn snapshot_worktree(&self) -> Result<Snapshot, GitError> {
        let base = self.try_resolve_commit("HEAD")?;
        let index = self.index_path()?;
        let temporary = TemporaryIndex::copy_of(&index)?;
        // A split index would leave a new sharedindex file in the git dir on every snapshot.
        let no_split_index = ["-c", "core.splitIndex=false"];

        let mut add = self.git(&[&no_split_index[..], &["add", "-A", "--sparse"]].concat());
        add.env("GIT_INDEX_FILE", &temporary.path);
        stdout(&mut add)?;

        let mut write_tree = self.git(&[&no_split_index[..], &["write-tree"]].concat());
        write_tree.env("GIT_INDEX_FILE", &temporary.path);
        let stdout = stdout_text(&mut write_tree)?;
        let tree = parse_id(&write_tree, stdout.trim_end())?;
        Ok(Snapshot { base, tree })
    }

    /// Produces a unified diff with whole surrounding functions as context, and with
    /// `a/` and `b/` prefixes whatever the user's diff settings are. Git's output is read
    /// as bytes and converted with [`String::from_utf8_lossy`], so content that is not
    /// UTF-8 shows up as replacement characters instead of failing the diff.
    ///
    /// # Errors
    ///
    /// [`GitError::UnknownRevision`] when an object does not exist, or another [`GitError`].
    pub fn diff(&self, spec: &DiffSpec) -> Result<String, GitError> {
        let mut args = vec!["-c", "core.quotePath=false", "-c", "diff.suppressBlankEmpty=false"];
        let empty_tree;
        let objects: Vec<&str>;
        match spec {
            DiffSpec::Commit(id) => {
                args.extend(["diff-tree", "-p", "--root", "-m", "--first-parent"]);
                args.push("--no-commit-id");
                args.extend(DIFF_FLAGS);
                objects = vec![id.as_str()];
            }
            DiffSpec::Range { base, head } => {
                args.push("diff");
                args.extend(DIFF_FLAGS);
                objects = vec![base.as_str(), head.as_str()];
            }
            DiffSpec::Snapshot(Snapshot { base, tree }) => {
                args.push("diff");
                args.extend(DIFF_FLAGS);
                let base = if let Some(base) = base {
                    base.as_str()
                } else {
                    empty_tree = self.empty_tree()?;
                    empty_tree.as_str()
                };
                objects = vec![base, tree.as_str()];
            }
        }
        args.extend(&objects);
        let mut command = self.git(&args);
        Ok(String::from_utf8_lossy(&stdout_naming(&mut command, &objects)?).into_owned())
    }

    fn try_resolve_commit(&self, rev: &str) -> Result<Option<CommitId>, GitError> {
        let peeled = format!("{rev}^{{commit}}");
        let mut command =
            self.git(&["rev-parse", "--verify", "--quiet", "--end-of-options", &peeled]);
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

    fn empty_tree(&self) -> Result<TreeId, GitError> {
        let mut command = self.git(&["hash-object", "-t", "tree", "--stdin"]);
        let stdout = stdout_text(&mut command)?;
        parse_id(&command, stdout.trim_end())
    }

    fn index_path(&self) -> Result<PathBuf, GitError> {
        let mut command = self.git(&["rev-parse", "--git-path", "index"]);
        let stdout = utf8_path(stdout(&mut command)?)?;
        let index = stdout.strip_suffix('\n').unwrap_or(&stdout);
        if index.is_empty() {
            return Err(unexpected(&command, "empty index path"));
        }
        Ok(self.worktree.join(index))
    }

    fn git(&self, args: &[&str]) -> Command {
        git(&self.worktree, args)
    }
}

/// A private copy of an index, deleted when dropped so that no exit path leaves it behind.
struct TemporaryIndex {
    path: PathBuf,
}

impl TemporaryIndex {
    fn copy_of(index: &Path) -> Result<Self, GitError> {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let directory = index.parent().ok_or_else(|| GitError::Io {
            action: "find the directory of the index",
            path: index.to_owned(),
            source: io::Error::from(io::ErrorKind::NotFound),
        })?;
        let name = format!(
            "{SNAPSHOT_INDEX_PREFIX}.{}.{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        );
        let temporary = Self { path: directory.join(name) };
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
        let mut source = match File::open(index) {
            Ok(file) => file,
            // Git creates an index on first use, so an absent one means an empty one.
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(temporary),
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
        Ok(temporary)
    }
}

impl Drop for TemporaryIndex {
    fn drop(&mut self) {
        // Nothing useful can be done if removal fails; the file is inert and git ignores it.
        let _ = fs::remove_file(&self.path);
    }
}

fn git(cwd: &Path, args: &[&str]) -> Command {
    let mut command = Command::new("git");
    command
        .args(args)
        .current_dir(cwd)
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
    command.output().map_err(|source| {
        let cwd = command.get_current_dir().unwrap_or(Path::new("."));
        if source.kind() != io::ErrorKind::NotFound {
            GitError::Io { action: "run git in", path: cwd.to_owned(), source }
        } else if cwd.is_dir() {
            GitError::GitNotFound
        } else {
            GitError::NotARepository { path: cwd.to_owned() }
        }
    })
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
    let stderr = String::from_utf8_lossy(&output.stderr);
    let missing = stderr.contains("bad object") || stderr.contains("unknown revision");
    match objects.iter().find(|object| stderr.contains(**object)) {
        Some(object) if missing => Err(GitError::UnknownRevision { rev: (*object).to_owned() }),
        _ => Err(command_failed(command, &output)),
    }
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

fn describe(command: &Command) -> String {
    std::iter::once(command.get_program())
        .chain(command.get_args())
        .map(OsStr::to_string_lossy)
        .collect::<Vec<_>>()
        .join(" ")
}

fn shorten(text: &str) -> String {
    if text.len() <= STDERR_LIMIT {
        return text.to_owned();
    }
    let mut end = STDERR_LIMIT;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}…", &text[..end])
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

    fn assert_whole_function_changed(diff: &str) {
        assert!(diff.contains("--- a/lib.rs\n+++ b/lib.rs"), "{diff}");
        assert!(diff.contains("\n fn price(items: &[u32]) -> u32 {"), "{diff}");
        assert!(diff.contains("\n     let base = 10;"), "{diff}");
        assert!(diff.contains("\n \n"), "blank context line keeps its space: {diff}");
        assert!(diff.contains("+    items.iter().sum::<u32>() + base"), "{diff}");
        assert!(!diff.contains("\n fn unrelated"), "{diff}");
    }

    fn snapshot_index_leftovers(repo: &Repo) -> Vec<String> {
        fs::read_dir(repo.common_dir())
            .expect("read git dir")
            .map(|entry| entry.expect("entry").file_name().to_string_lossy().into_owned())
            .filter(|name| name.starts_with(SNAPSHOT_INDEX_PREFIX))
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
    fn discover_rejects_a_directory_outside_any_repository() {
        let dir = TempDir::new().expect("temp dir");

        let error = Repo::discover(dir.path()).expect_err("not a repository");

        assert!(matches!(error, GitError::NotARepository { .. }), "{error:?}");
    }

    #[test]
    fn discover_rejects_a_missing_path() {
        let dir = TempDir::new().expect("temp dir");

        let error = Repo::discover(&dir.path().join("missing")).expect_err("missing");

        assert!(matches!(error, GitError::NotARepository { .. }), "{error:?}");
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
                subject: "Start the project".to_owned(),
                body: "First line of body.\nSecond line.".to_owned(),
            }
        );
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
        assert_unknown(repo.diff(&DiffSpec::Commit(missing.clone())).map(drop), missing.as_str());
        assert_unknown(
            repo.diff(&DiffSpec::Range { base: first.clone(), head: missing.clone() }).map(drop),
            missing.as_str(),
        );
        assert_unknown(
            repo.diff(&DiffSpec::Snapshot(Snapshot {
                base: Some(first),
                tree: missing_tree.clone(),
            }))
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
    fn diff_of_a_commit_shows_the_whole_changed_function() {
        let (_dir, repo, _, second) = repo_with_function_change();

        let diff = repo.diff(&DiffSpec::Commit(second)).expect("diff");

        assert_whole_function_changed(&diff);
    }

    #[test]
    fn diff_of_a_root_commit_shows_added_files() {
        let (_dir, repo, first, _) = repo_with_function_change();

        let diff = repo.diff(&DiffSpec::Commit(first)).expect("diff");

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
        run_git(dir.path(), &["merge", "-q", "--no-ff", "-m", "Merge topic", "topic"]);
        let repo = Repo::discover(dir.path()).expect("discover");
        let merge = repo.resolve_commit("HEAD").expect("merge");

        let diff = repo.diff(&DiffSpec::Commit(merge)).expect("diff");

        assert!(diff.contains("+++ b/topic.txt"), "{diff}");
        assert!(!diff.contains("main.txt"), "{diff}");
    }

    #[test]
    fn diff_of_a_range_shows_the_whole_changed_function() {
        let (_dir, repo, first, second) = repo_with_function_change();

        let diff = repo.diff(&DiffSpec::Range { base: first, head: second }).expect("diff");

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

        let diff = repo.diff(&DiffSpec::Snapshot(snapshot.clone())).expect("diff");

        assert_eq!(snapshot.base, Some(first));
        assert_whole_function_changed(&diff);
    }

    #[test]
    fn diff_of_a_snapshot_with_unborn_head_compares_with_the_empty_tree() {
        let dir = new_repo();
        write(dir.path(), "new.txt", "hello\n");
        let repo = Repo::discover(dir.path()).expect("discover");
        let snapshot = repo.snapshot_worktree().expect("snapshot");

        let diff = repo.diff(&DiffSpec::Snapshot(snapshot.clone())).expect("diff");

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
            let diff = repo.diff(&spec).expect("diff");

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
        assert_eq!(snapshot_index_leftovers(&repo), Vec::<String>::new());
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
        assert_eq!(snapshot_index_leftovers(&repo), Vec::<String>::new());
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
        assert_eq!(snapshot_index_leftovers(&repo), Vec::<String>::new());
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
        assert_eq!(snapshot_index_leftovers(&repo), Vec::<String>::new());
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
    fn long_stderr_is_shortened_on_a_character_boundary() {
        let text = "é".repeat(STDERR_LIMIT);

        let short = shorten(&text);

        assert!(short.len() <= STDERR_LIMIT + '…'.len_utf8());
        assert!(short.ends_with('…'));
    }
}
