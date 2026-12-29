//! The files of a commit or tree, and their contents, read from git's object store.

use std::fmt;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::path::PathBuf;
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::str::FromStr;
use std::sync::mpsc::{self, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use super::{
    CommitId, GitError, InvalidObjectId, ObjectId, Repo, parse_id, spawn_failed, stdout_naming,
    stdout_within, time_limit, unexpected,
};
use crate::process;

/// Longer than any header `git cat-file --batch` prints: a SHA-256 id, a type and a size.
const HEADER_LIMIT: u64 = 128;

/// How many paths one `git ls-tree` names, well under the system's limit on arguments.
const PATHS_PER_COMMAND: usize = 200;

/// The full id of a blob: 40 (SHA-1) or 64 (SHA-256) lowercase hex characters.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) struct BlobId(ObjectId);

impl BlobId {
    /// The id as lowercase hex.
    #[must_use]
    pub(crate) fn as_str(&self) -> &str {
        &self.0.0
    }
}

impl FromStr for BlobId {
    type Err = InvalidObjectId;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        s.parse().map(Self)
    }
}

impl fmt::Display for BlobId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// A regular file recorded in a tree.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct TreeFile {
    /// Relative to the root of the tree, with `/` between folders.
    pub(crate) path: String,
    /// The blob that holds its content.
    pub(crate) oid: BlobId,
    /// Whether git records it as executable (mode 100755).
    executable: bool,
}

/// The regular files of a tree.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct TreeFiles {
    /// Every regular file whose path is valid UTF-8, in git's order.
    pub(crate) files: Vec<TreeFile>,
    /// How many regular files were left out of `files` because their path is not valid UTF-8.
    non_utf8_paths: usize,
}

/// What [`BlobReader::read`] found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Blob {
    /// The blob's bytes.
    Content(Vec<u8>),
    /// The blob is larger than the reader was allowed to keep, so its bytes were discarded.
    TooLarge {
        /// The blob's size in bytes.
        size: u64,
    },
}

/// Why a blob could not be read.
#[derive(Debug, thiserror::Error)]
pub(crate) enum BlobError {
    /// The repository has no blob with this id: the object is missing, or is not a blob. The
    /// reader stays usable.
    #[error(
        "`{oid}` does not name a blob in this repository; check that the commit it came from \
         still exists, or fetch it first"
    )]
    NotFound {
        /// The id that was asked for.
        oid: BlobId,
    },
    /// Git could not be run, or its answer could not be read.
    #[error(transparent)]
    Git(#[from] GitError),
}

impl Repo {
    /// Every regular file in `tree`, recursively: any revision that names a tree, such as a
    /// tree id, a commit id or `HEAD`. Symlinks (mode 120000) and submodules (mode 160000)
    /// are left out, because neither has content in this repository to read as a file.
    ///
    /// # Errors
    ///
    /// [`GitError::UnknownRevision`] when `tree` names no tree or commit, or another
    /// [`GitError`] when git cannot be run.
    pub(crate) fn files(&self, tree: &str) -> Result<TreeFiles, GitError> {
        let peeled = format!("{tree}^{{tree}}");
        let mut command =
            self.git(&["ls-tree", "-r", "-z", "--full-tree", "--end-of-options", &peeled])?;
        let stdout = stdout_naming(&mut command, &[tree])?;
        parse_ls_tree(&command, &stdout)
    }

    /// The regular files of [`Repo::files`] inside `folder`, a path relative to the root of
    /// `tree` matched literally, so that reading one folder does not list the whole tree.
    ///
    /// # Errors
    ///
    /// [`GitError::UnknownRevision`] when `tree` names no tree or commit, or another
    /// [`GitError`] when git cannot be run.
    pub(crate) fn files_in(&self, tree: &str, folder: &str) -> Result<TreeFiles, GitError> {
        let peeled = format!("{tree}^{{tree}}");
        let mut command = self.git(&[
            "ls-tree",
            "-r",
            "-z",
            "--full-tree",
            "--end-of-options",
            &peeled,
            "--",
            folder,
        ])?;
        command.env("GIT_LITERAL_PATHSPECS", "1");
        let stdout = stdout_naming(&mut command, &[tree])?;
        parse_ls_tree(&command, &stdout)
    }

    /// The regular files of [`Repo::files`] at `paths`, relative to the root of `tree` and
    /// matched literally. A path that is a folder in `tree` gives the files inside it.
    ///
    /// # Errors
    ///
    /// [`GitError::UnknownRevision`] when `tree` names no tree or commit,
    /// [`GitError::TimedOut`] once git runs past `time_limit`, or another
    /// [`GitError`] when git cannot be run.
    pub(crate) fn files_at(
        &self,
        tree: &str,
        paths: &[&str],
        time_limit: Duration,
    ) -> Result<Vec<TreeFile>, GitError> {
        let peeled = format!("{tree}^{{tree}}");
        let ends_at = Instant::now() + time_limit;
        let mut found = Vec::new();
        for batch in paths.chunks(PATHS_PER_COMMAND) {
            let mut args =
                vec!["ls-tree", "-r", "-z", "--full-tree", "--end-of-options", &peeled, "--"];
            args.extend(batch);
            let mut command = self.git(&args)?;
            command.env("GIT_LITERAL_PATHSPECS", "1");
            let left = ends_at.saturating_duration_since(Instant::now());
            let (listing, _) = stdout_within(&mut command, &[tree], usize::MAX, left)?;
            found.extend(parse_ls_tree(&command, &listing)?.files);
        }
        Ok(found)
    }

    /// The blob of the regular file at `path` in `tree`, a revision that names a tree, or
    /// `None` when there is no regular file there: nothing, a folder, a symlink or a
    /// submodule. `path` is relative to the root of the tree and matched literally.
    ///
    /// # Errors
    ///
    /// [`GitError::UnknownRevision`] when `tree` names no tree or commit, or another
    /// [`GitError`] when git cannot be run.
    pub(crate) fn blob_at(&self, tree: &str, path: &str) -> Result<Option<BlobId>, GitError> {
        let peeled = format!("{tree}^{{tree}}");
        let mut command =
            self.git(&["ls-tree", "-z", "--full-tree", "--end-of-options", &peeled, "--", path])?;
        command.env("GIT_LITERAL_PATHSPECS", "1");
        let stdout = stdout_naming(&mut command, &[tree])?;
        for entry in stdout.split(|byte| *byte == 0).filter(|entry| !entry.is_empty()) {
            let (meta, entry_path) = entry
                .iter()
                .position(|byte| *byte == b'\t')
                .map(|tab| (&entry[..tab], &entry[tab + 1..]))
                .ok_or_else(|| unexpected(&command, "an entry has no tab before its path"))?;
            if entry_path != path.as_bytes() {
                continue;
            }
            let meta = std::str::from_utf8(meta)
                .map_err(|_| unexpected(&command, "an entry's mode, type and id are not UTF-8"))?;
            let mut fields = meta.split(' ');
            let (Some(mode), Some(_kind), Some(oid), None) =
                (fields.next(), fields.next(), fields.next(), fields.next())
            else {
                return Err(unexpected(&command, "an entry does not have a mode, type and id"));
            };
            return match mode {
                "100644" | "100755" => parse_id(&command, oid).map(Some),
                _ => Ok(None),
            };
        }
        Ok(None)
    }

    /// The bytes of the regular file at `path` in `commit`, or `None` when there is none to
    /// show: no regular file is there, its blob is missing, as in a partial clone, or it is
    /// larger than `max_bytes`.
    ///
    /// # Errors
    ///
    /// [`GitError::UnknownRevision`] when the repository has no such commit, or another
    /// [`GitError`] when git cannot be run.
    pub fn file_at(
        &self,
        commit: &CommitId,
        path: &str,
        max_bytes: u64,
    ) -> Result<Option<Vec<u8>>, GitError> {
        let Some(oid) = self.blob_at(commit.as_str(), path)? else {
            return Ok(None);
        };
        match self.blobs()?.read(&oid, max_bytes) {
            Ok(Blob::Content(bytes)) => Ok(Some(bytes)),
            Ok(Blob::TooLarge { .. }) | Err(BlobError::NotFound { .. }) => Ok(None),
            Err(BlobError::Git(error)) => Err(error),
        }
    }

    /// Starts one `git cat-file --batch` process that reads any number of blobs.
    ///
    /// # Errors
    ///
    /// A [`GitError`] when git cannot be started.
    pub(crate) fn blobs(&self) -> Result<BlobReader, GitError> {
        let process = CatFile::spawn(self)?;
        Ok(BlobReader { repo: self.clone(), ends_at: None, process: Some(process) })
    }

    /// Like [`Repo::blobs`], but git is stopped after `time_limit`, and every read fails then.
    ///
    /// # Errors
    ///
    /// A [`GitError`] when git cannot be started.
    pub(crate) fn blobs_within(&self, time_limit: Duration) -> Result<BlobReader, GitError> {
        let ends_at = Instant::now() + time_limit;
        let process = CatFile::spawn(self)?.stopped_at(ends_at)?;
        Ok(BlobReader { repo: self.clone(), ends_at: Some(ends_at), process: Some(process) })
    }
}

fn parse_ls_tree(command: &Command, stdout: &[u8]) -> Result<TreeFiles, GitError> {
    let mut listing = TreeFiles::default();
    if stdout.is_empty() {
        return Ok(listing);
    }
    let entries = stdout
        .strip_suffix(b"\0")
        .ok_or_else(|| unexpected(command, "output does not end with NUL"))?;
    for entry in entries.split(|byte| *byte == 0) {
        let (meta, path) = entry
            .iter()
            .position(|byte| *byte == b'\t')
            .map(|tab| (&entry[..tab], &entry[tab + 1..]))
            .ok_or_else(|| unexpected(command, "an entry has no tab before its path"))?;
        let meta = std::str::from_utf8(meta)
            .map_err(|_| unexpected(command, "an entry's mode, type and id are not UTF-8"))?;
        let mut fields = meta.split(' ');
        let (Some(mode), Some(_kind), Some(oid), None) =
            (fields.next(), fields.next(), fields.next(), fields.next())
        else {
            return Err(unexpected(command, "an entry does not have a mode, type and id"));
        };
        let executable = match mode {
            "100644" => false,
            "100755" => true,
            "120000" | "160000" => continue,
            _ => return Err(unexpected(command, &format!("an entry has unknown mode {mode}"))),
        };
        let Ok(path) = std::str::from_utf8(path) else {
            listing.non_utf8_paths += 1;
            continue;
        };
        listing.files.push(TreeFile {
            path: path.to_owned(),
            oid: parse_id(command, oid)?,
            executable,
        });
    }
    Ok(listing)
}

/// Reads blobs through one long-lived `git cat-file --batch` process, so reading thousands of
/// files starts git once. Dropping it ends the process.
pub(crate) struct BlobReader {
    repo: Repo,
    /// When git is stopped, if it is limited.
    ends_at: Option<Instant>,
    /// `None` after a failure left git's output out of step with the requests; the next read
    /// starts a new process.
    process: Option<CatFile>,
}

impl BlobReader {
    /// Reads the blob `oid`, keeping its bytes only if there are at most `max_bytes` of them.
    ///
    /// # Errors
    ///
    /// [`BlobError::NotFound`] when the repository has no such blob, or [`BlobError::Git`]
    /// when git fails or its answer cannot be read.
    pub(crate) fn read(&mut self, oid: &BlobId, max_bytes: u64) -> Result<Blob, BlobError> {
        let process = if let Some(process) = &mut self.process {
            process
        } else {
            let process = CatFile::spawn(&self.repo)?;
            self.process.insert(match self.ends_at {
                Some(ends_at) => process.stopped_at(ends_at)?,
                None => process,
            })
        };
        match process.exchange(oid, max_bytes) {
            Ok(Answer::Found(blob)) => Ok(blob),
            Ok(Answer::NotFound) => Err(BlobError::NotFound { oid: oid.clone() }),
            Err(error) => {
                if let Some(process) = self.process.take() {
                    process.close();
                }
                Err(error.into())
            }
        }
    }
}

impl Drop for BlobReader {
    fn drop(&mut self) {
        if let Some(process) = self.process.take() {
            process.close();
        }
    }
}

enum Answer {
    Found(Blob),
    NotFound,
}

struct CatFile {
    worktree: PathBuf,
    command: Command,
    child: Arc<Mutex<Child>>,
    /// Ends the thread that waits to stop git, when it is limited.
    watch: Option<Sender<()>>,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
}

impl CatFile {
    fn spawn(repo: &Repo) -> Result<Self, GitError> {
        let worktree = repo.worktree();
        let mut command = repo.git(&["cat-file", "--batch"])?;
        // Nothing reads stderr while blobs stream, so a pipe there could fill and stall git.
        command.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null());
        let mut child =
            process::spawn(&mut command).map_err(|source| spawn_failed(&command, source))?;
        let (Some(stdin), Some(stdout)) = (child.stdin.take(), child.stdout.take()) else {
            // Nothing useful can be done if git cannot be stopped; it has no input to wait for.
            let _ = child.kill();
            let _ = child.wait();
            return Err(GitError::Io {
                action: "connect to the pipes of git cat-file in",
                path: worktree.to_owned(),
                source: io::Error::from(io::ErrorKind::BrokenPipe),
            });
        };
        Ok(Self {
            worktree: worktree.to_owned(),
            command,
            child: Arc::new(Mutex::new(child)),
            watch: None,
            stdin,
            stdout: BufReader::new(stdout),
        })
    }

    /// This process, killed at `ends_at` if it still runs, which ends a read that waits on it.
    fn stopped_at(mut self, ends_at: Instant) -> Result<Self, GitError> {
        let (watch, closed) = mpsc::channel();
        let child = Arc::clone(&self.child);
        let watching =
            thread::Builder::new().name("archer-git-limit".to_owned()).spawn(move || {
                let left = ends_at.saturating_duration_since(Instant::now());
                if closed.recv_timeout(left) == Err(RecvTimeoutError::Timeout) {
                    // Nothing useful can be done if git cannot be stopped.
                    let _ = child.lock().unwrap_or_else(PoisonError::into_inner).kill();
                }
            });
        if let Err(source) = watching {
            let error = self.io_error("start a thread to time git cat-file in", source);
            self.close();
            return Err(error);
        }
        self.watch = Some(watch);
        Ok(self)
    }

    /// Asks for one object and reads the whole answer. An error means the output may be out
    /// of step with the requests, so the process must not be used again.
    fn exchange(&mut self, oid: &BlobId, max_bytes: u64) -> Result<Answer, GitError> {
        let limit = time_limit();
        let started = Instant::now();
        let child = Arc::clone(&self.child);
        let (done, wait) = mpsc::channel();
        let killer = thread::Builder::new()
            .name("archer-cat-file".to_owned())
            .spawn(move || {
                if wait.recv_timeout(limit) == Err(RecvTimeoutError::Timeout) {
                    // Nothing useful can be done if git cannot be stopped.
                    let _ = child.lock().unwrap_or_else(PoisonError::into_inner).kill();
                }
            })
            .map_err(|source| self.io_error("time git cat-file in", source))?;
        let result = self.exchange_now(oid, max_bytes);
        let _ = done.send(());
        let _ = killer.join();
        match result {
            Err(_) if started.elapsed() >= limit => {
                Err(GitError::TimedOut { command: super::describe(&self.command), limit })
            }
            other => other,
        }
    }

    fn exchange_now(&mut self, oid: &BlobId, max_bytes: u64) -> Result<Answer, GitError> {
        // One request is in flight at a time and its answer is read whole before the next is
        // written, so neither pipe can fill while its reader waits on the other.
        self.stdin
            .write_all(format!("{oid}\n").as_bytes())
            .and_then(|()| self.stdin.flush())
            .map_err(|source| self.io_error("write a request to git cat-file in", source))?;

        let mut header = Vec::new();
        (&mut self.stdout)
            .take(HEADER_LIMIT)
            .read_until(b'\n', &mut header)
            .map_err(|source| self.io_error("read the output of git cat-file in", source))?;
        if header.is_empty() {
            return Err(self.unexpected(&format!("git stopped before answering for {oid}")));
        }
        let header = header
            .strip_suffix(b"\n")
            .and_then(|line| std::str::from_utf8(line).ok())
            .ok_or_else(|| self.unexpected(&format!("the header for {oid} is not one line")))?;
        let mut fields = header.split(' ');
        let (kind, size) = match (fields.next(), fields.next(), fields.next(), fields.next()) {
            (Some(id), Some("missing"), None, None) if id == oid.as_str() => {
                return Ok(Answer::NotFound);
            }
            (Some(id), Some(kind), Some(size), None) if id == oid.as_str() => (kind, size),
            _ => return Err(self.unexpected(&format!("the header for {oid} is malformed"))),
        };
        let size: u64 = size
            .parse()
            .map_err(|_| self.unexpected(&format!("the size of {oid} is not a number")))?;
        let is_blob = kind == "blob";

        let answer = match usize::try_from(size) {
            Ok(len) if is_blob && size <= max_bytes => {
                let mut content = Vec::with_capacity(len);
                (&mut self.stdout)
                    .take(size)
                    .read_to_end(&mut content)
                    .map_err(|source| self.io_error("read a blob from git cat-file in", source))?;
                if content.len() != len {
                    return Err(self.unexpected(&format!("the content of {oid} is cut short")));
                }
                Answer::Found(Blob::Content(content))
            }
            _ => {
                let skipped = io::copy(&mut (&mut self.stdout).take(size), &mut io::sink())
                    .map_err(|source| self.io_error("read a blob from git cat-file in", source))?;
                if skipped != size {
                    return Err(self.unexpected(&format!("the content of {oid} is cut short")));
                }
                if is_blob { Answer::Found(Blob::TooLarge { size }) } else { Answer::NotFound }
            }
        };

        let mut end = [0];
        self.stdout
            .read_exact(&mut end)
            .map_err(|source| self.io_error("read the output of git cat-file in", source))?;
        if end != *b"\n" {
            return Err(
                self.unexpected(&format!("the content of {oid} is not followed by a newline"))
            );
        }
        Ok(answer)
    }

    fn io_error(&self, action: &'static str, source: io::Error) -> GitError {
        GitError::Io { action, path: self.worktree.clone(), source }
    }

    fn unexpected(&self, detail: &str) -> GitError {
        unexpected(&self.command, detail)
    }

    fn close(self) {
        let Self { child, watch, stdin, stdout, .. } = self;
        drop(watch);
        drop(stdin);
        // Closing stdout too stops a git still writing an answer, which would otherwise block
        // on the full pipe and never see the end of its input.
        drop(stdout);
        // Nothing useful can be done if waiting fails; git has no pipe left to block on.
        let _ = child.lock().unwrap_or_else(PoisonError::into_inner).wait();
    }
}

#[cfg(test)]
mod tests {
    use std::ffi::OsStr;
    use std::fs;
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::fs::{PermissionsExt, symlink};
    use std::path::Path;
    use std::process::Command;

    use tempfile::TempDir;

    use super::*;

    fn run_git<S: AsRef<OsStr>>(dir: &Path, args: &[S]) -> String {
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

    fn commit_all(dir: &Path) {
        run_git(dir, &["add", "-A"]);
        run_git(dir, &["commit", "-q", "-m", "Commit"]);
    }

    fn blob_of(dir: &Path, path: &str) -> BlobId {
        run_git(dir, &["rev-parse", &format!("HEAD:{path}")]).parse().expect("blob id")
    }

    fn store_blob(dir: &Path, contents: &str) -> String {
        let path = dir.join("blob-input");
        fs::write(&path, contents).expect("write");
        let blob = run_git(dir, &["hash-object", "-w", "blob-input"]);
        fs::remove_file(path).expect("remove");
        blob
    }

    fn content(blob: Blob) -> Vec<u8> {
        match blob {
            Blob::Content(bytes) => bytes,
            Blob::TooLarge { size } => panic!("expected content, got a blob of {size} bytes"),
        }
    }

    #[test]
    fn file_at_reads_a_commit_s_file_whatever_the_worktree_holds_now() {
        let (dir, repo) = new_repo();
        write(dir.path(), "src/a [1].rs", "one\n");
        symlink("a [1].rs", dir.path().join("src/link.rs")).expect("symlink");
        commit_all(dir.path());
        let commit = repo.resolve_commit("HEAD").expect("commit");
        write(dir.path(), "src/a [1].rs", "changed since\n");

        let read = |path, max_bytes| repo.file_at(&commit, path, max_bytes).expect("git runs");

        assert_eq!(read("src/a [1].rs", 4).as_deref(), Some(&b"one\n"[..]));
        assert_eq!(read("src/a [1].rs", 3), None, "larger than asked for");
        for path in ["src", "src/link.rs", "src/gone.rs"] {
            assert_eq!(read(path, 1024), None, "{path}");
        }
        let unknown = "9fceb02d0ae598e95dc970b74767f19372d61af8".parse().expect("id");
        assert!(matches!(
            repo.file_at(&unknown, "src/a [1].rs", 1024),
            Err(GitError::UnknownRevision { .. })
        ));
    }

    #[test]
    fn files_lists_regular_files_recursively_and_leaves_out_symlinks_and_submodules() {
        let (dir, repo) = new_repo();
        write(dir.path(), "README.md", "hello\n");
        write(dir.path(), "src/deep/lib.rs", "fn main() {}\n");
        write(dir.path(), "run.sh", "#!/bin/sh\n");
        fs::set_permissions(dir.path().join("run.sh"), fs::Permissions::from_mode(0o755))
            .expect("chmod");
        symlink("src", dir.path().join("link")).expect("symlink");
        run_git(dir.path(), &["add", "-A"]);
        let gitlink = format!("160000,{},vendor/sub", "1".repeat(40));
        run_git(dir.path(), &["update-index", "--add", "--cacheinfo", &gitlink]);
        run_git(dir.path(), &["commit", "-q", "-m", "Commit"]);

        let listing = repo.files("HEAD").expect("files");

        let file = |path: &str, executable| TreeFile {
            path: path.to_owned(),
            oid: blob_of(dir.path(), path),
            executable,
        };
        assert_eq!(
            listing,
            TreeFiles {
                files: vec![
                    file("README.md", false),
                    file("run.sh", true),
                    file("src/deep/lib.rs", false),
                ],
                non_utf8_paths: 0,
            }
        );
    }

    #[test]
    fn files_in_lists_only_the_files_inside_a_folder_named_literally() {
        let (dir, repo) = new_repo();
        write(dir.path(), "notes/a.md", "a\n");
        write(dir.path(), "notes/deep/b.md", "b\n");
        write(dir.path(), "notes-old/c.md", "c\n");
        write(dir.path(), "n*tes/d.md", "d\n");
        write(dir.path(), "README.md", "hello\n");
        commit_all(dir.path());

        let paths = |folder: &str| -> Vec<String> {
            let listing = repo.files_in("HEAD", folder).expect("files");
            listing.files.into_iter().map(|file| file.path).collect()
        };

        assert_eq!(paths("notes"), ["notes/a.md", "notes/deep/b.md"]);
        assert_eq!(paths("n*tes"), ["n*tes/d.md"]);
        assert_eq!(paths("missing"), Vec::<String>::new());
    }

    #[test]
    fn blob_at_finds_a_regular_file() {
        let (dir, repo) = new_repo();
        write(dir.path(), ".archerignore", "generated/\n");
        write(dir.path(), "src/lib.rs", "fn main() {}\n");
        commit_all(dir.path());

        assert_eq!(
            repo.blob_at("HEAD", ".archerignore").expect("blob_at"),
            Some(blob_of(dir.path(), ".archerignore"))
        );
        assert_eq!(
            repo.blob_at("HEAD", "src/lib.rs").expect("blob_at"),
            Some(blob_of(dir.path(), "src/lib.rs"))
        );
    }

    #[test]
    fn blob_at_finds_nothing_where_there_is_no_file() {
        let (dir, repo) = new_repo();
        write(dir.path(), "README.md", "hello\n");
        write(dir.path(), "src/.archerignore", "x\n");
        commit_all(dir.path());

        assert_eq!(repo.blob_at("HEAD", ".archerignore").expect("blob_at"), None);
        assert_eq!(repo.blob_at("HEAD", "*.md").expect("blob_at"), None, "matched literally");
    }

    #[test]
    fn blob_at_finds_nothing_at_a_folder() {
        let (dir, repo) = new_repo();
        write(dir.path(), ".archerignore/inner", "x\n");
        commit_all(dir.path());

        assert_eq!(repo.blob_at("HEAD", ".archerignore").expect("blob_at"), None);
    }

    #[test]
    fn blob_at_finds_nothing_at_a_symlink_or_a_submodule() {
        let (dir, repo) = new_repo();
        write(dir.path(), "target.txt", "generated/\n");
        symlink("target.txt", dir.path().join(".archerignore")).expect("symlink");
        run_git(dir.path(), &["add", "-A"]);
        let gitlink = format!("160000,{},vendor", "1".repeat(40));
        run_git(dir.path(), &["update-index", "--add", "--cacheinfo", &gitlink]);
        run_git(dir.path(), &["commit", "-q", "-m", "Commit"]);

        assert_eq!(repo.blob_at("HEAD", ".archerignore").expect("blob_at"), None);
        assert_eq!(repo.blob_at("HEAD", "vendor").expect("blob_at"), None);
    }

    #[test]
    fn files_at_gives_the_regular_files_among_any_number_of_paths() {
        let (dir, repo) = new_repo();
        write(dir.path(), "a.txt", "a\n");
        write(dir.path(), "src/lib.rs", "fn main() {}\n");
        symlink("a.txt", dir.path().join("link")).expect("symlink");
        commit_all(dir.path());
        let absent: Vec<String> = (0..PATHS_PER_COMMAND).map(|n| format!("no/{n}")).collect();
        let mut paths = vec!["a.txt", "link", "*.txt"];
        paths.extend(absent.iter().map(String::as_str));
        paths.push("src/lib.rs");
        let long = Duration::from_secs(60);

        let found = repo.files_at("HEAD", &paths, long).expect("files_at");

        let found: Vec<(&str, &BlobId)> =
            found.iter().map(|file| (file.path.as_str(), &file.oid)).collect();
        let expected = ["a.txt", "src/lib.rs"].map(|path| (path, blob_of(dir.path(), path)));
        assert_eq!(found, expected.each_ref().map(|(path, blob)| (*path, blob)));
        assert_eq!(repo.files_at("HEAD", &[], long).expect("no paths"), []);
    }

    #[test]
    fn a_blob_reader_past_its_time_fails_instead_of_waiting() {
        let (dir, repo) = new_repo();
        write(dir.path(), "a.txt", "a\n");
        commit_all(dir.path());
        let blob = blob_of(dir.path(), "a.txt");
        let mut in_time = repo.blobs_within(Duration::from_secs(60)).expect("blobs");
        assert_eq!(in_time.read(&blob, 10).expect("read"), Blob::Content(b"a\n".to_vec()));

        let mut late = repo.blobs_within(Duration::from_millis(1)).expect("blobs");
        thread::sleep(Duration::from_millis(300));

        assert!(matches!(late.read(&blob, 10), Err(BlobError::Git(_))));
    }

    #[test]
    fn blob_at_finds_a_path_with_spaces() {
        let (dir, repo) = new_repo();
        write(dir.path(), "my notes/a file.txt", "x\n");
        commit_all(dir.path());

        assert_eq!(
            repo.blob_at("HEAD", "my notes/a file.txt").expect("blob_at"),
            Some(blob_of(dir.path(), "my notes/a file.txt"))
        );
    }

    #[test]
    fn blob_at_an_unknown_tree_is_an_unknown_revision() {
        let (_dir, repo) = new_repo();

        let result = repo.blob_at("no-such-branch", ".archerignore");

        assert!(matches!(result, Err(GitError::UnknownRevision { .. })), "{result:?}");
    }

    #[test]
    fn files_reads_a_tree_id_and_a_commit_id_alike() {
        let (dir, repo) = new_repo();
        write(dir.path(), "a.txt", "a\n");
        commit_all(dir.path());
        let commit = run_git(dir.path(), &["rev-parse", "HEAD"]);
        let tree = run_git(dir.path(), &["rev-parse", "HEAD^{tree}"]);

        let from_commit = repo.files(&commit).expect("files of commit");
        let from_tree = repo.files(&tree).expect("files of tree");

        assert_eq!(from_commit, from_tree);
        assert_eq!(from_commit.files.len(), 1);
    }

    #[test]
    fn files_counts_paths_that_are_not_utf8_and_leaves_them_out() {
        let (dir, repo) = new_repo();
        write(dir.path(), "ok.txt", "ok\n");
        run_git(dir.path(), &["add", "-A"]);
        let blob = store_blob(dir.path(), "latin-1\n");
        let mut cacheinfo = format!("100644,{blob},caf").into_bytes();
        cacheinfo.extend_from_slice(b"\xe9.txt");
        run_git(
            dir.path(),
            &[
                OsStr::new("update-index"),
                OsStr::new("--add"),
                OsStr::new("--cacheinfo"),
                OsStr::from_bytes(&cacheinfo),
            ],
        );
        run_git(dir.path(), &["commit", "-q", "-m", "Commit"]);

        let listing = repo.files("HEAD").expect("files");

        assert_eq!(listing.non_utf8_paths, 1);
        let paths: Vec<_> = listing.files.iter().map(|file| file.path.as_str()).collect();
        assert_eq!(paths, ["ok.txt"]);
    }

    #[test]
    fn files_of_an_unknown_tree_is_an_unknown_revision() {
        let (dir, repo) = new_repo();
        write(dir.path(), "a.txt", "a\n");
        commit_all(dir.path());
        let missing = "1".repeat(40);
        let blob = blob_of(dir.path(), "a.txt");

        for rev in [missing.as_str(), blob.as_str(), "no-such-branch"] {
            let error = repo.files(rev).expect_err("unknown tree");

            assert!(
                matches!(&error, GitError::UnknownRevision { rev: named } if named == rev),
                "{error:?}"
            );
        }
    }

    #[test]
    fn one_reader_reads_200_blobs() {
        let (dir, repo) = new_repo();
        for i in 0..200 {
            write(dir.path(), &format!("files/{i}.txt"), format!("file {i}\n"));
        }
        commit_all(dir.path());
        let listing = repo.files("HEAD").expect("files");
        assert_eq!(listing.files.len(), 200);
        let mut reader = repo.blobs().expect("reader");

        for file in &listing.files {
            let bytes = content(reader.read(&file.oid, 1024).expect("read"));

            let name = file.path.strip_prefix("files/").and_then(|n| n.strip_suffix(".txt"));
            assert_eq!(bytes, format!("file {}\n", name.expect("number")).into_bytes());
        }
    }

    #[test]
    fn a_blob_over_the_cap_is_skipped_and_the_next_one_reads_correctly() {
        let (dir, repo) = new_repo();
        let large = vec![b'x'; 200_000];
        write(dir.path(), "large.bin", &large);
        write(dir.path(), "small.txt", "small\n");
        commit_all(dir.path());
        let mut reader = repo.blobs().expect("reader");

        let skipped = reader.read(&blob_of(dir.path(), "large.bin"), 1000).expect("read large");
        let small = reader.read(&blob_of(dir.path(), "small.txt"), 1000).expect("read small");
        let whole = reader.read(&blob_of(dir.path(), "large.bin"), 200_000).expect("read again");

        assert_eq!(skipped, Blob::TooLarge { size: 200_000 });
        assert_eq!(small, Blob::Content(b"small\n".to_vec()));
        assert_eq!(whole, Blob::Content(large));
    }

    #[test]
    fn a_missing_blob_is_not_found_and_the_reader_stays_usable() {
        let (dir, repo) = new_repo();
        write(dir.path(), "a.txt", "a\n");
        commit_all(dir.path());
        let tree: BlobId = run_git(dir.path(), &["rev-parse", "HEAD^{tree}"]).parse().expect("id");
        let missing: BlobId = "1".repeat(40).parse().expect("id");
        let mut reader = repo.blobs().expect("reader");

        for oid in [&missing, &tree] {
            let error = reader.read(oid, 1024).expect_err("not a blob");

            assert!(
                matches!(&error, BlobError::NotFound { oid: named } if named == oid),
                "{error:?}"
            );
            assert!(error.to_string().contains(oid.as_str()), "{error}");
        }
        let after = reader.read(&blob_of(dir.path(), "a.txt"), 1024).expect("read");
        assert_eq!(after, Blob::Content(b"a\n".to_vec()));
    }

    #[test]
    fn an_empty_file_reads_as_empty_content() {
        let (dir, repo) = new_repo();
        write(dir.path(), "empty", "");
        commit_all(dir.path());
        let mut reader = repo.blobs().expect("reader");

        let blob = reader.read(&blob_of(dir.path(), "empty"), 0).expect("read");

        assert_eq!(blob, Blob::Content(Vec::new()));
    }

    #[test]
    fn a_binary_file_reads_byte_for_byte() {
        let (dir, repo) = new_repo();
        let bytes = b"\0\n\0\n\nbinary\0\xff\xfe\n".to_vec();
        write(dir.path(), "data.bin", &bytes);
        write(dir.path(), "after.txt", "after\n");
        commit_all(dir.path());
        let mut reader = repo.blobs().expect("reader");

        let binary = reader.read(&blob_of(dir.path(), "data.bin"), 1024).expect("read binary");
        let after = reader.read(&blob_of(dir.path(), "after.txt"), 1024).expect("read after");

        assert_eq!(binary, Blob::Content(bytes));
        assert_eq!(after, Blob::Content(b"after\n".to_vec()));
    }

    #[test]
    fn a_reader_whose_git_died_reports_it_and_starts_a_new_one() {
        let (dir, repo) = new_repo();
        write(dir.path(), "a.txt", "a\n");
        commit_all(dir.path());
        let oid = blob_of(dir.path(), "a.txt");
        let mut reader = repo.blobs().expect("reader");
        let process = reader.process.as_mut().expect("running");
        let mut child = process.child.lock().expect("lock");
        child.kill().expect("kill");
        child.wait().expect("reap");
        drop(child);

        let error = reader.read(&oid, 1024).expect_err("git is gone");
        let after = reader.read(&oid, 1024).expect("read with a new git");

        assert!(matches!(error, BlobError::Git(_)), "{error:?}");
        assert_eq!(after, Blob::Content(b"a\n".to_vec()));
    }

    #[test]
    fn dropping_the_reader_ends_and_reaps_git() {
        let (dir, repo) = new_repo();
        write(dir.path(), "a.txt", "a\n");
        commit_all(dir.path());
        let mut reader = repo.blobs().expect("reader");
        reader.read(&blob_of(dir.path(), "a.txt"), 1024).expect("read");
        let pid =
            reader.process.as_ref().expect("running").child.lock().expect("lock").id().to_string();

        drop(reader);

        // `kill -0` succeeds for a zombie, so failing proves git was reaped.
        let alive = Command::new("kill").args(["-0", &pid]).status().expect("kill runs");
        assert!(!alive.success(), "git {pid} is still running or was not reaped");
    }
}
