//! Finding where whole words appear in a tree, with `git grep`.

use std::fmt::Write as _;
use std::ops::ControlFlow;
use std::path::Path;
use std::time::Duration;

use super::{GitError, Repo, shorten, spawn_failed};
use crate::process::{self, Failure, Sink};

const MAX_STDERR_BYTES: usize = 8 << 10;
/// Longer than any path git prints; a record still incomplete past this is not git's.
const MAX_RECORD_BYTES: usize = 64 << 10;
/// How many of the words searched for an error message names.
const WORDS_NAMED_IN_ERRORS: usize = 3;

/// What `git grep` says when its tree argument names nothing: a revision it cannot resolve,
/// or an object id the repository does not have.
const UNKNOWN_TREE_COMPLAINTS: [&str; 2] = ["unable to resolve revision", "unable to parse object"];

/// A line of a file in the tree.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct TreeLine {
    /// Relative to the root of the tree, with `/` between folders. It comes from the
    /// repository: escape it before printing.
    pub(crate) path: String,
    /// 1-based.
    pub(crate) line: u32,
}

/// Where one word was found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct WordMatches<'w> {
    /// The word, one of those searched for.
    pub(crate) word: &'w str,
    /// The lines that hold it, in git's order: by path, then line.
    pub(crate) lines: Vec<TreeLine>,
    /// Whether there may be more lines than `lines`: the word passed its share, or git was
    /// stopped at the time limit.
    pub(crate) cut: bool,
}

/// What [`Repo::grep_words`] found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct WordSearch<'w> {
    /// One entry per word searched for, in the order given.
    pub(crate) words: Vec<WordMatches<'w>>,
    /// Whether git was stopped at the time limit, so that every word may have more lines.
    pub(crate) stopped: bool,
}

impl Repo {
    /// Where each of `words` appears as a whole word in the text files of `tree`, a revision
    /// that names a tree, keeping at most `max_lines_per_word` lines for each word, so that a
    /// common word cannot crowd out the others. Words are matched literally and
    /// case-sensitively; a word is whole when no letter, digit or `_` touches it. Empty words,
    /// and words holding a line break, are not searched for.
    ///
    /// Git is stopped once it has run for `time_limit`, and what it found until then is kept.
    ///
    /// # Errors
    ///
    /// A [`GitError`], such as [`GitError::UnknownRevision`] when `tree` names no tree.
    pub(crate) fn grep_words<'w>(
        &self,
        tree: &str,
        words: &[&'w str],
        max_lines_per_word: usize,
        time_limit: Duration,
    ) -> Result<WordSearch<'w>, GitError> {
        let words: Vec<&'w str> = words
            .iter()
            .copied()
            .filter(|word| !word.is_empty() && !word.contains(['\n', '\r']))
            .collect();
        if words.is_empty() {
            return Ok(WordSearch { words: Vec::new(), stopped: false });
        }
        let mut args = vec![
            "grep",
            "--word-regexp",
            "--fixed-strings",
            "--only-matching",
            "--line-number",
            "--null",
            "-I",
            "--no-color",
            "--no-column",
            "--no-textconv",
            "--no-recurse-submodules",
        ];
        for word in &words {
            args.extend(["-e", word]);
        }
        args.extend(["--end-of-options", tree, "--"]);
        let mut command = self.git(&args)?;
        let sink = Matches::new(tree, &words, max_lines_per_word);
        let streamed = match process::stream(&mut command, None, time_limit, sink, MAX_STDERR_BYTES)
        {
            Ok(streamed) => streamed,
            Err(Failure::Spawn(source)) => return Err(spawn_failed(&command, source)),
            // Something git left behind held its output open, so nothing it printed is known.
            Err(Failure::TimedOut) => {
                let words = words
                    .into_iter()
                    .map(|word| WordMatches { word, lines: Vec::new(), cut: true })
                    .collect();
                return Ok(WordSearch { words, stopped: true });
            }
            Err(Failure::Io(source)) => {
                return Err(GitError::Io {
                    action: "read the output of git grep in",
                    path: command.get_current_dir().unwrap_or(Path::new(".")).to_owned(),
                    source,
                });
            }
        };
        let described = described(&words, tree);
        let Some(status) = streamed.status else {
            return Ok(streamed.stdout.into_search(&words, true));
        };
        // 1 means no match.
        if !matches!(status.code(), Some(0 | 1)) {
            let stderr = String::from_utf8_lossy(&streamed.stderr.bytes);
            if UNKNOWN_TREE_COMPLAINTS.iter().any(|complaint| stderr.contains(complaint)) {
                return Err(GitError::UnknownRevision { rev: tree.to_owned() });
            }
            return Err(GitError::CommandFailed {
                command: described,
                status,
                stderr: shorten(stderr.trim()),
            });
        }
        if let Some(detail) = streamed.stdout.malformed(true) {
            return Err(GitError::UnexpectedOutput {
                command: described,
                detail: detail.to_owned(),
            });
        }
        Ok(streamed.stdout.into_search(&words, false))
    }
}

/// The command line, naming only the first few words, so that an error stays short.
fn described(words: &[&str], tree: &str) -> String {
    let mut text = "git grep --word-regexp --fixed-strings --only-matching".to_owned();
    for word in words.iter().take(WORDS_NAMED_IN_ERRORS) {
        text.push_str(" -e ");
        text.push_str(word);
    }
    if words.len() > WORDS_NAMED_IN_ERRORS {
        let _ = write!(text, " (and {} more words)", words.len() - WORDS_NAMED_IN_ERRORS);
    }
    text.push(' ');
    text.push_str(tree);
    text
}

/// Reads `<tree>:<path> NUL <line> NUL <word> LF` records as git prints them, keeping at
/// most a share of lines for each word. A path may hold a line break but never a NUL, so
/// the fields are read in turn rather than by line.
struct Matches {
    prefix: Vec<u8>,
    words: Vec<String>,
    max_per_word: usize,
    found: Vec<Vec<TreeLine>>,
    cut: Vec<bool>,
    pending: Vec<u8>,
    malformed: Option<&'static str>,
}

impl Matches {
    fn new(tree: &str, words: &[&str], max_per_word: usize) -> Self {
        Matches {
            prefix: format!("{tree}:").into_bytes(),
            words: words.iter().map(|word| (*word).to_owned()).collect(),
            max_per_word,
            found: vec![Vec::new(); words.len()],
            cut: vec![false; words.len()],
            pending: Vec::new(),
            malformed: None,
        }
    }

    /// What was wrong with the output, if anything. A last record without its end counts
    /// only when git finished, since a stopped git may be cut off in the middle of one.
    fn malformed(&self, finished: bool) -> Option<&'static str> {
        self.malformed.or_else(|| {
            (finished && !self.pending.is_empty())
                .then_some("a match is not a path, a line number and a word")
        })
    }

    fn into_search<'w>(self, words: &[&'w str], stopped: bool) -> WordSearch<'w> {
        let words = words
            .iter()
            .zip(self.found)
            .zip(self.cut)
            .map(|((word, lines), cut)| WordMatches { word, lines, cut: cut || stopped })
            .collect();
        WordSearch { words, stopped }
    }

    fn record(&mut self, record: Record<'_>) -> Result<(), &'static str> {
        let Record { path, line, word } = record;
        let path = path
            .strip_prefix(self.prefix.as_slice())
            .ok_or("a match does not start with the tree searched")?;
        let line = std::str::from_utf8(line)
            .ok()
            .and_then(|line| line.parse::<u32>().ok())
            .ok_or("a match's line number is not a number")?;
        let at = self
            .words
            .iter()
            .position(|candidate| candidate.as_bytes() == word)
            .ok_or("a match is not one of the words searched for")?;
        let Ok(path) = std::str::from_utf8(path) else { return Ok(()) };
        let lines = &mut self.found[at];
        if lines.last().is_some_and(|last| last.line == line && last.path == path) {
            return Ok(());
        }
        if lines.len() == self.max_per_word {
            self.cut[at] = true;
            return Ok(());
        }
        lines.push(TreeLine { path: path.to_owned(), line });
        Ok(())
    }
}

impl Sink for Matches {
    fn take(&mut self, bytes: &[u8]) -> ControlFlow<()> {
        if self.malformed.is_some() {
            return ControlFlow::Continue(());
        }
        let mut pending = std::mem::take(&mut self.pending);
        pending.extend_from_slice(bytes);
        let mut rest = pending.as_slice();
        while let Some((record, after)) = Record::split(rest) {
            rest = after;
            if let Err(detail) = self.record(record) {
                self.malformed = Some(detail);
                return ControlFlow::Continue(());
            }
        }
        if rest.len() > MAX_RECORD_BYTES {
            self.malformed = Some("a match is longer than any path");
            return ControlFlow::Continue(());
        }
        self.pending = rest.to_vec();
        ControlFlow::Continue(())
    }
}

/// One match as git prints it, its fields not yet read.
#[derive(Clone, Copy)]
struct Record<'b> {
    path: &'b [u8],
    line: &'b [u8],
    word: &'b [u8],
}

impl<'b> Record<'b> {
    /// The first whole record in `bytes`, and the bytes after it.
    fn split(bytes: &'b [u8]) -> Option<(Self, &'b [u8])> {
        let (path, rest) = split_once(bytes, 0)?;
        let (line, rest) = split_once(rest, 0)?;
        let (word, rest) = split_once(rest, b'\n')?;
        Some((Record { path, line, word }, rest))
    }
}

fn split_once(bytes: &[u8], end: u8) -> Option<(&[u8], &[u8])> {
    let at = bytes.iter().position(|byte| *byte == end)?;
    Some((&bytes[..at], &bytes[at + 1..]))
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::process::Command;

    use tempfile::TempDir;

    use super::*;

    const LONG_ENOUGH: Duration = Duration::from_secs(60);
    const PLENTY: usize = 100;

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

    fn commit(dir: &Path, files: &[(&str, &[u8])]) -> String {
        for (path, contents) in files {
            let path = dir.join(path);
            fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
            fs::write(path, contents).expect("write file");
        }
        run_git(dir, &["add", "-A"]);
        run_git(dir, &["commit", "-q", "-m", "Commit"]);
        run_git(dir, &["rev-parse", "HEAD"])
    }

    fn new_repo() -> (TempDir, Repo) {
        let dir = TempDir::new().expect("temp dir");
        run_git(dir.path(), &["init", "-q", "-b", "main"]);
        let repo = Repo::discover(dir.path()).expect("discover");
        (dir, repo)
    }

    fn at(path: &str, line: u32) -> TreeLine {
        TreeLine { path: path.to_owned(), line }
    }

    fn found(word: &str, lines: Vec<TreeLine>, cut: bool) -> WordMatches<'_> {
        WordMatches { word, lines, cut }
    }

    #[test]
    fn whole_words_are_found_in_the_tree_not_the_worktree() {
        let (dir, repo) = new_repo();
        let first = commit(
            dir.path(),
            &[
                ("shop.rb", b"def refund(order)\n  pay(order) + refund_all\nend\n"),
                ("use.rb", b"Shop.refund(pay(1)) + refund(2)\n"),
                ("image.bin", b"refund\0pay\n"),
            ],
        );
        fs::write(dir.path().join("use.rb"), "refund(3)\n").expect("edit the worktree");

        let search = repo.grep_words(&first, &["refund", "pay"], PLENTY, LONG_ENOUGH).unwrap();

        assert_eq!(
            search,
            WordSearch {
                words: vec![
                    found("refund", vec![at("shop.rb", 1), at("use.rb", 1)], false),
                    found("pay", vec![at("shop.rb", 2), at("use.rb", 1)], false),
                ],
                stopped: false,
            }
        );
    }

    #[test]
    fn a_common_word_is_cut_to_its_share_without_crowding_out_the_others() {
        let (dir, repo) = new_repo();
        let tree = commit(
            dir.path(),
            &[("a.rb", b"new\nnew\nnew\nnew\n"), ("b.rb", b"new\n"), ("z.rb", b"rare\n")],
        );

        let search = repo.grep_words(&tree, &["new", "rare"], 2, LONG_ENOUGH).unwrap();

        assert_eq!(
            search.words,
            [
                found("new", vec![at("a.rb", 1), at("a.rb", 2)], true),
                found("rare", vec![at("z.rb", 1)], false)
            ]
        );
    }

    #[test]
    fn words_are_literal_and_may_look_like_options() {
        let (dir, repo) = new_repo();
        let tree = commit(dir.path(), &[("a.txt", b"a.b axb\n--all -e\n")]);

        let dotted = repo.grep_words(&tree, &["a.b"], PLENTY, LONG_ENOUGH).unwrap();
        let dashed = repo.grep_words(&tree, &["--all"], PLENTY, LONG_ENOUGH).unwrap();

        assert_eq!(dotted.words, [found("a.b", vec![at("a.txt", 1)], false)]);
        assert_eq!(dashed.words, [found("--all", vec![at("a.txt", 2)], false)]);
    }

    #[test]
    fn no_match_and_no_words_find_nothing() {
        let (dir, repo) = new_repo();
        let tree = commit(dir.path(), &[("a.txt", b"hello\n")]);

        let none = repo.grep_words(&tree, &["absent"], PLENTY, LONG_ENOUGH).unwrap();
        let unsearchable =
            repo.grep_words(&tree, &["", "two\nlines"], PLENTY, LONG_ENOUGH).unwrap();

        assert_eq!(none.words, [found("absent", Vec::new(), false)]);
        assert_eq!(unsearchable, WordSearch { words: Vec::new(), stopped: false });
    }

    #[test]
    fn an_unknown_tree_is_an_unknown_revision() {
        let (dir, repo) = new_repo();
        commit(dir.path(), &[("a.txt", b"hello\n")]);
        let missing = "0123456789012345678901234567890123456789";

        let error = repo.grep_words(missing, &["hello"], PLENTY, LONG_ENOUGH).unwrap_err();

        assert!(matches!(&error, GitError::UnknownRevision { rev } if rev == missing), "{error:?}");
    }

    #[test]
    fn git_stopped_at_its_time_limit_leaves_every_word_cut() {
        let (dir, repo) = new_repo();
        let tree = commit(dir.path(), &[("a.txt", b"hello\n")]);

        let search = repo.grep_words(&tree, &["hello"], PLENTY, Duration::ZERO).unwrap();

        assert!(search.stopped);
        assert!(search.words.iter().all(|word| word.cut), "{search:?}");
    }

    #[test]
    fn records_split_across_reads_are_joined_and_a_partial_one_is_kept_back() {
        let mut matches = Matches::new("T", &["pay", "refund"], PLENTY);

        assert!(matches.take(b"T:a.rb\x001\x00pa").is_continue());
        assert!(matches.take(b"y\nT:odd\nname.rb\x003\x00refund\nT:b.rb\x002\x00re").is_continue());

        assert_eq!(matches.malformed(false), None);
        assert_eq!(
            matches.malformed(true),
            Some("a match is not a path, a line number and a word")
        );
        let search = matches.into_search(&["pay", "refund"], true);
        assert_eq!(
            search.words,
            [
                found("pay", vec![at("a.rb", 1)], true),
                found("refund", vec![at("odd\nname.rb", 3)], true)
            ]
        );
    }

    #[test]
    fn an_error_names_only_the_first_few_words() {
        let words = ["a", "b", "c", "d", "e"];

        assert_eq!(
            described(&words, "T"),
            "git grep --word-regexp --fixed-strings --only-matching -e a -e b -e c (and 2 more words) T"
        );
    }
}
