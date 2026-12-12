//! The history around a commit: earlier commits on given lines, and the branch that holds it.

use std::io::{self, Read};
use std::ops::RangeInclusive;
use std::path::Path;
use std::process::{Child, Command, ExitStatus, Output, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use super::{
    CommitId, GitError, Repo, command_failed, describe, failed_naming, output, parse_id,
    spawn_failed, unexpected, utf8,
};

/// Words that mark a commit subject as a fix, matched case-insensitively as whole words.
const FIX_WORDS: [&str; 8] =
    ["fix", "fixes", "fixed", "bug", "bugfix", "hotfix", "revert", "regression"];

const BRANCH_REF_PREFIX: &str = "refs/heads/";

/// The longest pause between checks on whether git has finished.
const LONGEST_POLL: Duration = Duration::from_millis(5);

/// Why the history of some lines could not be read.
#[derive(Debug, thiserror::Error)]
pub enum LineHistoryError {
    /// The path names nothing in the commit asked about.
    #[error("`{path}` does not exist in commit {rev}; ask about a path the commit has")]
    PathNotInCommit {
        /// The path, relative to the top of the worktree.
        path: String,
        /// The commit that was looked in.
        rev: CommitId,
    },
    /// The lines asked about are not in the file: the range starts at line 0, past the end
    /// of the file, or ends before it starts.
    #[error(
        "lines {start} to {end} are not in `{path}` at commit {rev}; lines count from 1, and \
         a range must start within the file and not end before it starts"
    )]
    LinesOutOfRange {
        /// The path, relative to the top of the worktree.
        path: String,
        /// The commit that was looked in.
        rev: CommitId,
        /// The first line asked about.
        start: u32,
        /// The last line asked about.
        end: u32,
    },
    /// Git ran past the time it was given and was stopped.
    #[error(
        "`{command}` was stopped after {:.1} s, the time it was given; the history of these \
         lines is too long to read in that time",
        limit.as_secs_f64()
    )]
    TimedOut {
        /// The command line that was run.
        command: String,
        /// The time it was given.
        limit: Duration,
    },
    /// Any other failure of git.
    #[error(transparent)]
    Git(#[from] GitError),
}

/// An earlier commit that changed some lines.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PastCommit {
    /// The commit.
    pub id: CommitId,
    /// The first paragraph of its message, joined onto one line.
    pub subject: String,
    /// When it was authored, in Unix milliseconds.
    pub author_time_ms: i64,
    /// Whether its subject names a fix, a bug, a revert or a regression.
    pub is_fix: bool,
}

impl Repo {
    /// The commits that changed `lines` of `path` as of `rev`, newest first, at most `limit`
    /// of them. Give the parent of a reviewed commit and the old side's line numbers to get
    /// the history of the lines it changes. A range that ends past the end of the file is
    /// cut short at its end. Git is stopped once it has run for `time_limit`.
    ///
    /// # Errors
    ///
    /// [`LineHistoryError::PathNotInCommit`] when `rev` has no `path`,
    /// [`LineHistoryError::LinesOutOfRange`] when `lines` starts at 0 or past the end of the
    /// file or ends before it starts, [`LineHistoryError::TimedOut`], and otherwise a
    /// [`GitError`], such as [`GitError::UnknownRevision`] when `rev` does not exist.
    pub fn line_history(
        &self,
        rev: &CommitId,
        path: &str,
        lines: RangeInclusive<u32>,
        limit: usize,
        time_limit: Duration,
    ) -> Result<Vec<PastCommit>, LineHistoryError> {
        let (start, end) = lines.into_inner();
        let out_of_range = || LineHistoryError::LinesOutOfRange {
            path: path.to_owned(),
            rev: rev.clone(),
            start,
            end,
        };
        if start == 0 || start > end {
            return Err(out_of_range());
        }
        if limit == 0 {
            return Ok(Vec::new());
        }
        let range = format!("-L{start},{end}:{path}");
        let max_count = format!("--max-count={limit}");
        let mut command = self.git(&[
            "log",
            &range,
            "-s",
            "--no-color",
            "--no-ext-diff",
            "--no-textconv",
            "--no-show-signature",
            "--no-notes",
            "--no-mailmap",
            "--encoding=UTF-8",
            "-z",
            "--format=%H%x00%at%x00%s",
            &max_count,
            rev.as_str(),
            "--",
        ]);
        let output = output_within(&mut command, time_limit)?;
        if output.status.success() {
            return Ok(parse_past_commits(&command, &output.stdout)?);
        }
        let stderr = String::from_utf8_lossy(&output.stderr);
        let fatal = stderr.lines().find(|line| line.starts_with("fatal: "));
        match fatal {
            Some(line) if line.starts_with("fatal: There is no path ") => {
                Err(LineHistoryError::PathNotInCommit { path: path.to_owned(), rev: rev.clone() })
            }
            Some(line) if line.starts_with("fatal: file ") && line.contains(" has only ") => {
                Err(out_of_range())
            }
            _ => Err(failed_naming(&command, &output, &[rev.as_str()]).into()),
        }
    }

    /// The branch checked out in this worktree, when `commit` is on it. `None` while `HEAD`
    /// is detached, while the branch has no commits yet, or when `commit` is not reachable
    /// from it.
    ///
    /// # Errors
    ///
    /// [`GitError::UnknownRevision`] when `commit` does not exist, or another [`GitError`].
    pub fn branch_containing(&self, commit: &CommitId) -> Result<Option<String>, GitError> {
        let mut symbolic_ref = self.git(&["symbolic-ref", "-q", "HEAD"]);
        let found = output(&mut symbolic_ref)?;
        match found.status.code() {
            Some(0) => {}
            Some(1) => return Ok(None),
            _ => return Err(command_failed(&symbolic_ref, &found)),
        }
        let full_name = utf8(&symbolic_ref, found.stdout)?;
        let full_name = full_name.trim_end();
        let Some(branch) = full_name.strip_prefix(BRANCH_REF_PREFIX) else {
            return Ok(None);
        };
        let Some(tip) = self.try_resolve_commit(full_name)? else {
            return Ok(None);
        };

        let mut is_ancestor =
            self.git(&["merge-base", "--is-ancestor", commit.as_str(), tip.as_str()]);
        let answer = output(&mut is_ancestor)?;
        match answer.status.code() {
            Some(0) => Ok(Some(branch.to_owned())),
            Some(1) => Ok(None),
            _ => Err(failed_naming(&is_ancestor, &answer, &[commit.as_str()])),
        }
    }
}

/// Reads `git log -z --format=%H%x00%at%x00%s`: each commit is three fields, each ending
/// with NUL. A patch that git printed against `-s` would follow a NUL, so it fails the
/// checks on the ending or on the next id rather than joining a subject.
fn parse_past_commits(command: &Command, stdout: &[u8]) -> Result<Vec<PastCommit>, GitError> {
    let stdout = String::from_utf8_lossy(stdout);
    let Some(fields) = stdout.strip_suffix('\0') else {
        return if stdout.is_empty() {
            Ok(Vec::new())
        } else {
            Err(unexpected(command, "output does not end with NUL"))
        };
    };
    let fields: Vec<&str> = fields.split('\0').collect();
    let records = fields.chunks_exact(3);
    if !records.remainder().is_empty() {
        return Err(unexpected(command, "expected id, author time and subject for each commit"));
    }
    records
        .map(|record| {
            let [id, author_time, subject] = record else {
                return Err(unexpected(command, "a commit does not have three fields"));
            };
            let author_time_ms = author_time
                .parse::<i64>()
                .ok()
                .and_then(|seconds| seconds.checked_mul(1000))
                .ok_or_else(|| unexpected(command, "author time is not a Unix time in seconds"))?;
            Ok(PastCommit {
                id: parse_id(command, id)?,
                subject: (*subject).to_owned(),
                author_time_ms,
                is_fix: names_a_fix(subject),
            })
        })
        .collect()
}

fn names_a_fix(subject: &str) -> bool {
    subject
        .split(|c: char| !(c.is_alphanumeric() || c == '_'))
        .any(|word| FIX_WORDS.iter().any(|fix| word.eq_ignore_ascii_case(fix)))
}

/// Like [`output`](super::output), but kills git and returns
/// [`LineHistoryError::TimedOut`] once it has run for `limit`. Threads drain both pipes, so
/// git never stalls on a full one.
fn output_within(command: &mut Command, limit: Duration) -> Result<Output, LineHistoryError> {
    command.stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut child = command.spawn().map_err(|source| spawn_failed(command, source))?;
    let (stdout, stderr) = (child.stdout.take(), child.stderr.take());
    let deadline = Instant::now().checked_add(limit);
    let (status, stdout, stderr) = thread::scope(|scope| {
        let stdout = scope.spawn(move || read_all(stdout));
        let stderr = scope.spawn(move || read_all(stderr));
        let status = wait_until(&mut child, deadline);
        let joined = |reader: thread::ScopedJoinHandle<'_, io::Result<Vec<u8>>>| {
            reader.join().unwrap_or_else(|_| {
                Err(io::Error::other("the thread reading git's output panicked"))
            })
        };
        (status, joined(stdout), joined(stderr))
    });
    let read_failed = |source| {
        LineHistoryError::Git(GitError::Io {
            action: "read the output of git in",
            path: command.get_current_dir().unwrap_or(Path::new(".")).to_owned(),
            source,
        })
    };
    let Some(status) = status.map_err(read_failed)? else {
        return Err(LineHistoryError::TimedOut { command: describe(command), limit });
    };
    Ok(Output {
        status,
        stdout: stdout.map_err(read_failed)?,
        stderr: stderr.map_err(read_failed)?,
    })
}

/// Waits for `child` to exit, or kills it at `deadline` and returns `None`. No deadline
/// means waiting as long as it takes.
fn wait_until(child: &mut Child, deadline: Option<Instant>) -> io::Result<Option<ExitStatus>> {
    let Some(deadline) = deadline else {
        return child.wait().map(Some);
    };
    let mut pause = Duration::from_millis(1);
    loop {
        match child.try_wait() {
            Ok(Some(status)) => return Ok(Some(status)),
            Ok(None) => {}
            Err(error) => {
                // The threads reading its pipes would otherwise wait for it forever.
                let _ = child.kill();
                return Err(error);
            }
        }
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            // Killing fails only when git has just exited, which the wait below then reaps.
            let _ = child.kill();
            child.wait()?;
            return Ok(None);
        }
        thread::sleep(pause.min(left));
        pause = (pause * 2).min(LONGEST_POLL);
    }
}

fn read_all(pipe: Option<impl Read>) -> io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    if let Some(mut pipe) = pipe {
        pipe.read_to_end(&mut bytes)?;
    }
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::Path;

    use tempfile::TempDir;

    use super::*;

    const LONG_ENOUGH: Duration = Duration::from_secs(60);

    fn run_git(dir: &Path, args: &[&str], author_time: i64) -> String {
        let date = format!("@{author_time} +0000");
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

    fn git(dir: &Path, args: &[&str]) -> String {
        run_git(dir, args, 1_700_000_000)
    }

    fn new_repo() -> (TempDir, Repo) {
        let dir = TempDir::new().expect("temp dir");
        git(dir.path(), &["init", "-q", "-b", "main"]);
        let repo = Repo::discover(dir.path()).expect("discover");
        (dir, repo)
    }

    fn commit_file(dir: &Path, name: &str, contents: &str, message: &str, time: i64) -> CommitId {
        fs::write(dir.join(name), contents).expect("write file");
        run_git(dir, &["add", "-A"], time);
        run_git(dir, &["commit", "-q", "-m", message], time);
        git(dir, &["rev-parse", "HEAD"]).parse().expect("commit id")
    }

    fn lines(numbered: &[&str]) -> String {
        numbered.join("\n") + "\n"
    }

    /// Three commits change line 2, and one changes only line 5.
    fn repo_with_history() -> (TempDir, Repo, [CommitId; 4]) {
        let (dir, repo) = new_repo();
        let path = dir.path();
        let first = commit_file(path, "a.rs", &lines(&["1", "two", "3", "4", "5"]), "Add a", 100);
        let second =
            commit_file(path, "a.rs", &lines(&["1", "TWO", "3", "4", "5"]), "Fix: shout two", 200);
        let third =
            commit_file(path, "a.rs", &lines(&["1", "TWO", "3", "4", "five"]), "Spell five", 300);
        let fourth =
            commit_file(path, "a.rs", &lines(&["1", "Two", "3", "4", "five"]), "Calm two", 400);
        (dir, repo, [first, second, third, fourth])
    }

    #[test]
    fn line_history_lists_the_commits_on_those_lines_newest_first() {
        let (_dir, repo, [first, second, _third, fourth]) = repo_with_history();

        let history = repo.line_history(&fourth, "a.rs", 2..=2, 10, LONG_ENOUGH).unwrap();

        let expected = [
            (fourth, "Calm two", 400_000, false),
            (second, "Fix: shout two", 200_000, true),
            (first, "Add a", 100_000, false),
        ]
        .map(|(id, subject, author_time_ms, is_fix)| PastCommit {
            id,
            subject: subject.to_owned(),
            author_time_ms,
            is_fix,
        });
        assert_eq!(history, expected);
    }

    #[test]
    fn line_history_reads_as_of_the_given_commit() {
        let (_dir, repo, [first, second, third, _fourth]) = repo_with_history();

        let history = repo.line_history(&third, "a.rs", 2..=2, 10, LONG_ENOUGH).unwrap();

        let ids: Vec<_> = history.into_iter().map(|commit| commit.id).collect();
        assert_eq!(ids, [second, first]);
    }

    #[test]
    fn line_history_stops_at_the_limit() {
        let (_dir, repo, [_first, second, _third, fourth]) = repo_with_history();

        let history = repo.line_history(&fourth, "a.rs", 2..=2, 2, LONG_ENOUGH).unwrap();

        let ids: Vec<_> = history.into_iter().map(|commit| commit.id).collect();
        assert_eq!(ids, [fourth, second]);
    }

    #[test]
    fn line_history_with_a_limit_of_zero_is_empty() {
        let (_dir, repo, [.., fourth]) = repo_with_history();

        assert_eq!(repo.line_history(&fourth, "a.rs", 2..=2, 0, LONG_ENOUGH).unwrap(), []);
    }

    #[test]
    fn line_history_cuts_a_range_that_ends_past_the_file_short() {
        let (_dir, repo, [first, _second, third, _fourth]) = repo_with_history();

        let history = repo.line_history(&third, "a.rs", 5..=99, 10, LONG_ENOUGH).unwrap();

        let ids: Vec<_> = history.into_iter().map(|commit| commit.id).collect();
        assert_eq!(ids, [third, first]);
    }

    #[test]
    fn line_history_of_a_missing_path_is_its_own_error() {
        let (_dir, repo, [.., fourth]) = repo_with_history();

        let error = repo.line_history(&fourth, "missing.rs", 1..=1, 10, LONG_ENOUGH).unwrap_err();

        assert!(
            matches!(&error, LineHistoryError::PathNotInCommit { path, rev } if path == "missing.rs" && *rev == fourth),
            "{error:?}"
        );
    }

    #[test]
    fn line_history_rejects_lines_that_are_not_in_the_file() {
        let (_dir, repo, [.., fourth]) = repo_with_history();

        let ends_before_it_starts = RangeInclusive::new(3, 2);
        for lines in [6..=6, 0..=2, ends_before_it_starts] {
            let error = repo.line_history(&fourth, "a.rs", lines.clone(), 10, LONG_ENOUGH);

            assert!(
                matches!(&error, Err(LineHistoryError::LinesOutOfRange { start, end, .. }) if (*start, *end) == lines.clone().into_inner()),
                "{lines:?}: {error:?}"
            );
        }
    }

    #[test]
    fn line_history_of_a_missing_commit_is_an_unknown_revision() {
        let (_dir, repo, _) = repo_with_history();
        let missing: CommitId = "0123456789abcdef0123456789abcdef01234567".parse().unwrap();

        let error = repo.line_history(&missing, "a.rs", 1..=1, 10, LONG_ENOUGH).unwrap_err();

        assert!(
            matches!(error, LineHistoryError::Git(GitError::UnknownRevision { .. })),
            "{error:?}"
        );
    }

    #[test]
    fn line_history_reads_paths_and_subjects_with_unusual_characters() {
        let (dir, repo) = new_repo();
        let subject = "Revert \"tab\there\" \u{1b}[31m: déjà vu";
        let commit = commit_file(dir.path(), "dir: x.rs", "one\n", subject, 100);

        let history = repo.line_history(&commit, "dir: x.rs", 1..=1, 10, LONG_ENOUGH).unwrap();

        assert_eq!(history.len(), 1);
        assert_eq!(history[0].subject, subject);
        assert!(history[0].is_fix);
    }

    #[test]
    fn line_history_ignores_settings_that_change_log_output() {
        let (dir, repo, [.., fourth]) = repo_with_history();
        for setting in [
            "log.showSignature=true",
            "color.ui=always",
            "diff.external=false",
            "log.decorate=full",
        ] {
            let (key, value) = setting.split_once('=').unwrap();
            git(dir.path(), &["config", key, value]);
        }

        let history = repo.line_history(&fourth, "a.rs", 2..=2, 10, LONG_ENOUGH).unwrap();

        assert_eq!(history.len(), 3);
    }

    #[test]
    fn line_history_that_runs_out_of_time_is_stopped() {
        let (_dir, repo, [.., fourth]) = repo_with_history();

        let error = repo.line_history(&fourth, "a.rs", 2..=2, 10, Duration::ZERO).unwrap_err();

        assert!(
            matches!(error, LineHistoryError::TimedOut { limit: Duration::ZERO, .. }),
            "{error:?}"
        );
    }

    #[test]
    fn a_command_past_its_time_limit_is_killed_promptly() {
        let mut command = Command::new("sleep");
        command.arg("30");
        let started = Instant::now();

        let error = output_within(&mut command, Duration::from_millis(50)).unwrap_err();

        assert!(matches!(error, LineHistoryError::TimedOut { .. }), "{error:?}");
        assert!(started.elapsed() < Duration::from_secs(10), "{:?}", started.elapsed());
    }

    #[test]
    fn a_command_within_its_time_limit_gives_its_output() {
        let mut command = Command::new("sh");
        command.args(["-c", "printf out; printf err >&2; exit 3"]);

        let output = output_within(&mut command, LONG_ENOUGH).unwrap();

        assert_eq!(output.status.code(), Some(3));
        assert_eq!(output.stdout, b"out");
        assert_eq!(output.stderr, b"err");
    }

    #[test]
    fn output_with_a_patch_is_unexpected() {
        let id = "0123456789abcdef0123456789abcdef01234567";
        let record = format!("{id}\x00100\x00Subject\x00");
        let patch = "\ndiff --git a/x b/x\n--- a/x\n+++ b/x\n@@ -1 +1 @@\n-a\n+b\n";

        for stdout in [format!("{record}{patch}"), format!("{record}{patch}{record}")] {
            let error = parse_past_commits(&Command::new("git"), stdout.as_bytes()).unwrap_err();

            assert!(matches!(error, GitError::UnexpectedOutput { .. }), "{error:?}");
        }
    }

    #[test]
    fn empty_output_is_no_commits() {
        assert_eq!(parse_past_commits(&Command::new("git"), b"").unwrap(), []);
    }

    #[test]
    fn fix_words_match_whole_words_in_any_case() {
        for subject in [
            "Fix the parser",
            "fixes #12",
            "FIXED: crash",
            "bug in queue",
            "Bugfix for x",
            "hotfix",
            "Revert \"Add y\"",
            "Regression in z",
            "parser: fix-up",
        ] {
            assert!(names_a_fix(subject), "{subject}");
        }
        for subject in ["Prefix the name", "fixture data", "debug output", "fix_name helper"] {
            assert!(!names_a_fix(subject), "{subject}");
        }
    }

    #[test]
    fn branch_containing_names_the_checked_out_branch_holding_the_commit() {
        let (dir, repo) = new_repo();
        let first = commit_file(dir.path(), "a.rs", "1\n", "First", 100);
        commit_file(dir.path(), "a.rs", "2\n", "Second", 200);

        assert_eq!(repo.branch_containing(&first).unwrap().as_deref(), Some("main"));
    }

    #[test]
    fn branch_containing_is_none_when_the_commit_is_not_on_the_branch() {
        let (dir, repo) = new_repo();
        commit_file(dir.path(), "a.rs", "1\n", "First", 100);
        git(dir.path(), &["checkout", "-q", "-b", "side"]);
        let elsewhere = commit_file(dir.path(), "a.rs", "2\n", "On side", 200);
        git(dir.path(), &["checkout", "-q", "main"]);

        assert_eq!(repo.branch_containing(&elsewhere).unwrap(), None);
    }

    #[test]
    fn branch_containing_is_none_on_a_detached_head() {
        let (dir, repo) = new_repo();
        let first = commit_file(dir.path(), "a.rs", "1\n", "First", 100);
        git(dir.path(), &["checkout", "-q", "--detach"]);

        assert_eq!(repo.branch_containing(&first).unwrap(), None);
    }

    #[test]
    fn branch_containing_is_none_on_an_unborn_branch() {
        let (dir, repo) = new_repo();
        let first = commit_file(dir.path(), "a.rs", "1\n", "First", 100);
        git(dir.path(), &["checkout", "-q", "--orphan", "fresh"]);

        assert_eq!(repo.branch_containing(&first).unwrap(), None);
    }

    #[test]
    fn branch_containing_is_not_fooled_by_a_tag_named_like_the_branch() {
        let (dir, repo) = new_repo();
        let first = commit_file(dir.path(), "a.rs", "1\n", "First", 100);
        git(dir.path(), &["checkout", "-q", "-b", "side"]);
        let elsewhere = commit_file(dir.path(), "a.rs", "2\n", "On side", 200);
        git(dir.path(), &["tag", "main", elsewhere.as_str()]);
        git(dir.path(), &["checkout", "-q", "main"]);

        assert_eq!(repo.branch_containing(&elsewhere).unwrap(), None);
        assert_eq!(repo.branch_containing(&first).unwrap().as_deref(), Some("main"));
    }

    #[test]
    fn branch_containing_a_missing_commit_is_an_unknown_revision() {
        let (dir, repo) = new_repo();
        commit_file(dir.path(), "a.rs", "1\n", "First", 100);
        let missing: CommitId = "0123456789abcdef0123456789abcdef01234567".parse().unwrap();

        let error = repo.branch_containing(&missing).unwrap_err();

        assert!(matches!(error, GitError::UnknownRevision { .. }), "{error:?}");
    }
}
