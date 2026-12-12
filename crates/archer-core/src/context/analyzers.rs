//! Linters and other analyzers, run on the changed files, and their warnings on the changed
//! lines.
//!
//! The code under review is read from git, never from the worktree. Programs are found on a
//! search path given by the caller and run directly, never through a shell, each with a time
//! limit and a cap on the output kept. Everything an analyzer prints is untrusted: it is
//! stored raw, cut to length, and must be escaped to be printed.

mod gitleaks;
mod ruff;
mod semgrep;

use std::collections::HashMap;
use std::ffi::OsStr;
use std::fmt;
use std::fs;
use std::ops::RangeInclusive;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus, Stdio};
use std::time::{Duration, Instant};

use crate::escape;
use crate::git::{Blob, BlobError, BlobId, GitError, Repo, TreeId};
use crate::process::{self, Failure, Limits};

/// The most hints kept from one analyzer.
const MAX_HINTS: usize = 50;
/// The most bytes kept of a hint's rule or message.
const MAX_TEXT_BYTES: usize = 300;
/// Changed files larger than this are not analyzed.
const MAX_FILE_BYTES: u64 = 1 << 20;
const MAX_STDOUT_BYTES: usize = 4 << 20;
const MAX_STDERR_BYTES: usize = 8 << 10;
/// The most bytes of an analyzer's error output kept to say why it failed.
const MAX_STDERR_EXCERPT_BYTES: usize = 500;

/// An analyzer Archer knows how to run.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Analyzer {
    /// The Python linter.
    Ruff,
    /// The secret scanner.
    Gitleaks,
    /// The pattern scanner, with the repository's own rules.
    Semgrep,
    /// The JavaScript and TypeScript linter.
    Eslint,
    /// The TypeScript compiler.
    Tsc,
    /// The Rust linter.
    Clippy,
}

impl Analyzer {
    /// Every analyzer, in the order their results are reported, which is also their order.
    pub const ALL: [Analyzer; 6] = [
        Analyzer::Ruff,
        Analyzer::Gitleaks,
        Analyzer::Semgrep,
        Analyzer::Eslint,
        Analyzer::Tsc,
        Analyzer::Clippy,
    ];

    /// The analyzer's name, in snake case, as the configuration and the output spell it.
    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            Analyzer::Ruff => "ruff",
            Analyzer::Gitleaks => "gitleaks",
            Analyzer::Semgrep => "semgrep",
            Analyzer::Eslint => "eslint",
            Analyzer::Tsc => "tsc",
            Analyzer::Clippy => "clippy",
        }
    }

    /// Whether running it runs code from the repository, so it may run only in a repository
    /// the user trusts: eslint loads its JavaScript configuration, tsc and eslint run from
    /// `node_modules`, and clippy compiles build scripts and macros.
    #[must_use]
    pub fn runs_repository_code(self) -> bool {
        match self {
            Analyzer::Ruff | Analyzer::Gitleaks | Analyzer::Semgrep => false,
            Analyzer::Eslint | Analyzer::Tsc | Analyzer::Clippy => true,
        }
    }

    /// Whether it reads the whole project from the worktree, not only the changed files, so
    /// its warnings are wrong once the worktree no longer matches the code under review.
    fn needs_whole_project(self) -> bool {
        matches!(self, Analyzer::Tsc | Analyzer::Clippy)
    }
}

impl fmt::Display for Analyzer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name())
    }
}

/// A file the change added or modified.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChangedFile {
    /// Relative to the top of the worktree, with `/` between folders.
    pub path: String,
    /// The blob that holds its content after the change.
    pub blob: BlobId,
    /// The lines the change added or modified, numbered from 1 on the new side.
    pub lines: Vec<RangeInclusive<u32>>,
}

/// What to analyze, and how.
#[derive(Debug, Clone, Copy)]
pub struct Request<'a> {
    /// The repository, whose worktree holds the analyzers' own configuration.
    pub repo: &'a Repo,
    /// The tree under review.
    pub tree: &'a TreeId,
    /// The files the change added or modified, as they are in `tree`.
    pub changed: &'a [ChangedFile],
    /// Analyzers the user turned off.
    pub disabled: &'a [Analyzer],
    /// Whether the user trusts this repository to run its code.
    pub trusted: bool,
    /// How long each analyzer may run, over all the files it checks.
    pub time_limit: Duration,
    /// Where to look for the analyzers' programs, in the form of `PATH`. Relative entries
    /// are skipped, so a `.` cannot pick up a program from the repository.
    pub search_path: &'a OsStr,
}

/// The analyzers' warnings on the changed lines, and which analyzers gave none.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Report {
    /// For each analyzer in [`Analyzer::ALL`] order: the most severe first, where the tool
    /// rates them, then by path and line.
    pub hints: Vec<Hint>,
    /// The analyzers that gave more hints than the 50 kept.
    pub cut: Vec<Cut>,
    /// The analyzers that had changed files to check but gave no hints on them, in
    /// [`Analyzer::ALL`] order. An analyzer with nothing to check, such as ruff when no
    /// Python file changed, is in neither list.
    pub unavailable: Vec<Unavailable>,
}

/// One warning an analyzer gave on a line the change added or modified.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Hint {
    /// The analyzer that gave it.
    pub analyzer: Analyzer,
    /// The changed file it is about.
    pub path: String,
    /// The first changed line the warning covers, from 1.
    pub line: u32,
    /// The analyzer's id for the rule: untrusted, at most 300 bytes, so escape it to print.
    pub rule: String,
    /// What the analyzer said: untrusted, at most 300 bytes, so escape it to print. A
    /// secret scanner's message describes the rule, never the secret.
    pub message: String,
}

/// How many of an analyzer's hints were left out, beyond the 50 kept.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Cut {
    /// The analyzer.
    pub analyzer: Analyzer,
    /// How many hints were left out.
    pub hints: usize,
}

/// An analyzer that did not check the changed files, and why.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Unavailable {
    /// The analyzer.
    pub analyzer: Analyzer,
    /// Why it gave no hints.
    pub reason: Reason,
}

impl fmt::Display for Unavailable {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} was left out, because {}", self.analyzer, self.reason)
    }
}

/// Why an analyzer did not check the changed files.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Reason {
    /// Its program is not on the search path.
    NotInstalled,
    /// The user turned it off.
    Disabled,
    /// It runs code from the repository, which the user has not trusted.
    NotTrusted,
    /// It needs the whole project, and the worktree no longer matches the tree under review.
    WorktreeMovedOn,
    /// semgrep only: the repository has no usable `.semgrep.yml`, `.semgrep.yaml` or
    /// `.semgrep/`. A symbolic link there, or anything but regular files and folders, is not
    /// used.
    NoConfig,
    /// It ran past its time limit and was stopped.
    TimedOut {
        /// The limit it was given.
        limit: Duration,
    },
    /// It could not be started, or it exited with a failure.
    Failed {
        /// How it failed, with the start of its error output: untrusted, so escape it to print.
        detail: String,
    },
    /// It printed more than Archer reads, or something Archer cannot parse.
    OutputUnreadable {
        /// What was wrong, possibly quoting the output: untrusted, so escape it to print.
        detail: String,
    },
}

impl fmt::Display for Reason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Reason::NotInstalled => f.write_str("it is not installed, or not on PATH"),
            Reason::Disabled => f.write_str("it is turned off in the configuration"),
            Reason::NotTrusted => f.write_str(
                "it runs code from this repository, which is not trusted; run `archer trust` \
                 to allow it",
            ),
            Reason::WorktreeMovedOn => f.write_str(
                "it reads the whole project, and the files in the worktree no longer match the \
                 code under review",
            ),
            Reason::NoConfig => f.write_str(
                "the repository has no rules of its own for it in .semgrep.yml, .semgrep.yaml \
                 or .semgrep/",
            ),
            Reason::TimedOut { limit } => {
                write!(f, "it ran past its time limit of {:.1} s", limit.as_secs_f64())
            }
            Reason::Failed { detail } => write!(f, "it failed: {}", escape::for_display(detail)),
            Reason::OutputUnreadable { detail } => {
                write!(f, "its output could not be read: {}", escape::for_display(detail))
            }
        }
    }
}

/// Runs every analyzer that has changed files to check and may run, and keeps their warnings
/// on the changed lines. A changed file larger than 1 MiB is not analyzed.
///
/// # Errors
///
/// [`BlobError::NotFound`] when a changed file's blob is missing, or [`BlobError::Git`] when
/// git cannot read blobs or, for an analyzer that needs the whole project, the worktree.
pub fn run(request: &Request<'_>) -> Result<Report, BlobError> {
    let mut report = Report::default();
    let mut worktree = WorktreeState { request, matches_tree: None };
    let mut admitted = Vec::new();
    for analyzer in Analyzer::ALL {
        let Some(checker) = checker(analyzer) else {
            continue;
        };
        let files: Vec<&ChangedFile> =
            request.changed.iter().filter(|file| (checker.reads)(&file.path)).collect();
        if files.is_empty() {
            continue;
        }
        match admit(analyzer, checker.program, request, &mut worktree)? {
            Ok(program) => admitted.push((analyzer, checker, program, files)),
            Err(reason) => report.unavailable.push(Unavailable { analyzer, reason }),
        }
    }
    if admitted.is_empty() {
        return Ok(report);
    }

    let contents =
        read_contents(request, admitted.iter().flat_map(|(.., files)| files.iter().copied()))?;
    for (analyzer, checker, program, files) in admitted {
        let targets: Vec<Target<'_>> = files
            .iter()
            .filter_map(|file| {
                let content = contents.get(file.path.as_str())?;
                Some(Target { path: &file.path, content })
            })
            .collect();
        if targets.is_empty() {
            continue;
        }
        let job = Job::new(&program, request.repo.worktree(), request.time_limit);
        match (checker.check)(&job, &targets) {
            Ok(warnings) => keep(analyzer, warnings, request.changed, &mut report),
            Err(reason) => report.unavailable.push(Unavailable { analyzer, reason }),
        }
    }
    report.unavailable.sort_by_key(|unavailable| unavailable.analyzer);
    Ok(report)
}

/// How Archer runs one analyzer.
#[derive(Clone, Copy)]
struct Checker {
    /// The program to find on the search path.
    program: &'static str,
    /// Whether it checks the file at this path.
    reads: fn(&str) -> bool,
    check: fn(&Job<'_>, &[Target<'_>]) -> Result<Vec<Warning>, Reason>,
}

/// How to run `analyzer`, or `None` for those Archer cannot run yet: eslint, tsc and clippy
/// arrive with `archer trust`.
fn checker(analyzer: Analyzer) -> Option<Checker> {
    match analyzer {
        Analyzer::Ruff => Some(Checker { program: "ruff", reads: ruff::reads, check: ruff::check }),
        Analyzer::Gitleaks => {
            Some(Checker { program: "gitleaks", reads: |_| true, check: gitleaks::check })
        }
        Analyzer::Semgrep => {
            Some(Checker { program: "semgrep", reads: |_| true, check: semgrep::check })
        }
        Analyzer::Eslint | Analyzer::Tsc | Analyzer::Clippy => None,
    }
}

/// Whether the worktree still matches the tree under review, found out at most once and only
/// when an analyzer needs to know, because it costs a snapshot of the worktree.
struct WorktreeState<'a> {
    request: &'a Request<'a>,
    matches_tree: Option<bool>,
}

impl WorktreeState<'_> {
    fn matches_tree(&mut self) -> Result<bool, GitError> {
        if let Some(matches) = self.matches_tree {
            return Ok(matches);
        }
        let matches = self.request.repo.snapshot_worktree()?.tree == *self.request.tree;
        self.matches_tree = Some(matches);
        Ok(matches)
    }
}

/// The program to run for `analyzer`, or why it may not run.
fn admit(
    analyzer: Analyzer,
    program: &str,
    request: &Request<'_>,
    worktree: &mut WorktreeState<'_>,
) -> Result<Result<PathBuf, Reason>, GitError> {
    if request.disabled.contains(&analyzer) {
        return Ok(Err(Reason::Disabled));
    }
    if analyzer.runs_repository_code() && !request.trusted {
        return Ok(Err(Reason::NotTrusted));
    }
    let Some(program) = find_program(program, request.search_path, request.repo) else {
        return Ok(Err(Reason::NotInstalled));
    };
    if analyzer.needs_whole_project() && !worktree.matches_tree()? {
        return Ok(Err(Reason::WorktreeMovedOn));
    }
    Ok(Ok(program))
}

/// The first executable file named `name` in an absolute folder of `search_path` that is
/// outside `repo`'s worktree and git directory. An activated `.venv/bin` or
/// `node_modules/.bin`, or a direnv setting, can put the repository's own folders on `PATH`,
/// and a program there is the repository's code. A folder that cannot be resolved is skipped.
pub(crate) fn find_program(name: &str, search_path: &OsStr, repo: &Repo) -> Option<PathBuf> {
    let repository = [repo.worktree(), repo.common_dir()]
        .map(|folder| fs::canonicalize(folder).unwrap_or_else(|_| folder.to_owned()));
    std::env::split_paths(search_path)
        .filter(|folder| folder.is_absolute())
        .filter_map(|folder| fs::canonicalize(folder).ok())
        .filter(|folder| !repository.iter().any(|inside| folder.starts_with(inside)))
        .map(|folder| folder.join(name))
        .find(|path| {
            fs::metadata(path).is_ok_and(|metadata| {
                metadata.is_file() && metadata.permissions().mode() & 0o111 != 0
            })
        })
}

/// The content of each of `files` from git, by path, leaving out those too large to analyze.
fn read_contents<'a>(
    request: &Request<'_>,
    files: impl Iterator<Item = &'a ChangedFile>,
) -> Result<HashMap<&'a str, Vec<u8>>, BlobError> {
    let mut blobs = request.repo.blobs()?;
    let mut contents = HashMap::new();
    for file in files {
        if contents.contains_key(file.path.as_str()) {
            continue;
        }
        if let Blob::Content(content) = blobs.read(&file.blob, MAX_FILE_BYTES)? {
            contents.insert(file.path.as_str(), content);
        }
    }
    Ok(contents)
}

/// A changed file to check, with its content under review.
struct Target<'a> {
    path: &'a str,
    content: &'a [u8],
}

/// A warning as an analyzer reported it, before it is matched to the changed lines.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Warning {
    /// The changed file, as the request names it.
    path: String,
    /// The first and last line the warning covers.
    start: u32,
    end: u32,
    rule: String,
    message: String,
    severity: Severity,
}

/// How severe the tool rates a warning, least first.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Severity {
    /// The tool does not rate its warnings.
    Unrated,
    Info,
    Warning,
    Error,
    Critical,
}

/// One analyzer's program, the worktree it runs in, and the time it has left.
struct Job<'a> {
    program: &'a Path,
    worktree: &'a Path,
    limit: Duration,
    deadline: Option<Instant>,
}

impl<'a> Job<'a> {
    fn new(program: &'a Path, worktree: &'a Path, limit: Duration) -> Self {
        Self { program, worktree, limit, deadline: Instant::now().checked_add(limit) }
    }

    /// The program, to run in the worktree with no input.
    fn command(&self) -> Command {
        let mut command = Command::new(self.program);
        command.current_dir(self.worktree).stdin(Stdio::null());
        command
    }

    /// Runs `command` within the time the job has left, and returns its output if it
    /// succeeded and printed no more than Archer reads.
    fn stdout(&self, command: &mut Command, input: Option<&[u8]>) -> Result<Vec<u8>, Reason> {
        let left = self
            .deadline
            .map_or(self.limit, |deadline| deadline.saturating_duration_since(Instant::now()));
        if left.is_zero() {
            return Err(Reason::TimedOut { limit: self.limit });
        }
        let limits =
            Limits { time: left, stdout_bytes: MAX_STDOUT_BYTES, stderr_bytes: MAX_STDERR_BYTES };
        let finished = process::run(command, input, limits).map_err(|failure| match failure {
            Failure::TimedOut => Reason::TimedOut { limit: self.limit },
            Failure::Spawn(error) => Reason::Failed { detail: format!("could not start: {error}") },
            Failure::Io(error) => {
                Reason::Failed { detail: format!("could not read its output: {error}") }
            }
        })?;
        if !finished.status.success() {
            return Err(Reason::Failed {
                detail: failure_detail(finished.status, &finished.stderr.bytes),
            });
        }
        if finished.stdout.cut {
            return Err(Reason::OutputUnreadable {
                detail: format!(
                    "it printed more than the {} MiB Archer reads",
                    MAX_STDOUT_BYTES >> 20
                ),
            });
        }
        Ok(finished.stdout.bytes)
    }
}

fn failure_detail(status: ExitStatus, stderr: &[u8]) -> String {
    let stderr = String::from_utf8_lossy(stderr);
    match stderr.trim() {
        "" => format!("{status}, with no error output"),
        stderr => format!("{status}: {}", cut_to(stderr, MAX_STDERR_EXCERPT_BYTES)),
    }
}

/// The error for output that does not parse as the tool's documented JSON. It gives only
/// where parsing stopped, because serde's message can quote the output, which for gitleaks
/// may hold a secret.
fn unparsable(error: &serde_json::Error) -> Reason {
    Reason::OutputUnreadable {
        detail: format!(
            "it is not the JSON Archer expects ({:?} error at line {}, column {})",
            error.classify(),
            error.line(),
            error.column()
        ),
    }
}

/// Matches `warnings` to the changed lines and adds those on them to `report`, the most
/// severe first, then by path and line, at most [`MAX_HINTS`] of them.
fn keep(analyzer: Analyzer, warnings: Vec<Warning>, changed: &[ChangedFile], report: &mut Report) {
    let mut kept: Vec<(Severity, Hint)> = warnings
        .into_iter()
        .filter_map(|warning| {
            let file = changed.iter().find(|file| file.path == warning.path)?;
            let line = first_changed_line(&file.lines, warning.start, warning.end)?;
            let hint = Hint {
                analyzer,
                path: warning.path,
                line,
                rule: cut_to(&warning.rule, MAX_TEXT_BYTES).to_owned(),
                message: cut_to(&warning.message, MAX_TEXT_BYTES).to_owned(),
            };
            Some((warning.severity, hint))
        })
        .collect();
    kept.sort_by(|(a_severity, a), (b_severity, b)| {
        b_severity.cmp(a_severity).then_with(|| (&a.path, a.line).cmp(&(&b.path, b.line)))
    });
    if kept.len() > MAX_HINTS {
        report.cut.push(Cut { analyzer, hints: kept.len() - MAX_HINTS });
        kept.truncate(MAX_HINTS);
    }
    report.hints.extend(kept.into_iter().map(|(_, hint)| hint));
}

/// The first line from `start` to `end` that the change added or modified.
fn first_changed_line(changed: &[RangeInclusive<u32>], start: u32, end: u32) -> Option<u32> {
    let end = end.max(start);
    changed
        .iter()
        .filter_map(|range| {
            let first = start.max(*range.start());
            (first <= end.min(*range.end())).then_some(first)
        })
        .min()
}

/// The longest start of `text` of at most `max_bytes` bytes that ends on a character.
fn cut_to(text: &str, max_bytes: usize) -> &str {
    if text.len() <= max_bytes {
        return text;
    }
    let mut end = max_bytes;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}

#[cfg(test)]
mod tests {
    use std::path::Path;
    use std::process::Command;

    use tempfile::TempDir;

    use super::*;

    const LONG_ENOUGH: Duration = Duration::from_secs(60);

    /// A committed repository, and a folder of fake analyzers that is the whole search path.
    struct Fixture {
        repo_dir: TempDir,
        repo: Repo,
        tree: TreeId,
        bin: TempDir,
    }

    impl Fixture {
        /// Commits `files` and returns them as changed in every line.
        fn new(files: &[(&str, &str)]) -> (Self, Vec<ChangedFile>) {
            let repo_dir = TempDir::new().unwrap();
            let dir = repo_dir.path();
            git(dir, &["init", "-q", "-b", "main"]);
            for (path, content) in files {
                let path = dir.join(path);
                fs::create_dir_all(path.parent().unwrap()).unwrap();
                fs::write(path, content).unwrap();
            }
            git(dir, &["add", "-A"]);
            git(dir, &["commit", "-q", "-m", "Add files"]);
            let changed = files
                .iter()
                .map(|(path, content)| ChangedFile {
                    path: (*path).to_owned(),
                    blob: git(dir, &["rev-parse", &format!("HEAD:{path}")]).parse().unwrap(),
                    lines: vec![1..=u32::try_from(content.lines().count()).unwrap().max(1)],
                })
                .collect();
            let tree = git(dir, &["rev-parse", "HEAD^{tree}"]).parse().unwrap();
            let repo = Repo::discover(dir).unwrap();
            (Self { repo_dir, repo, tree, bin: TempDir::new().unwrap() }, changed)
        }

        fn worktree(&self) -> &Path {
            self.repo_dir.path()
        }

        /// Puts a fake analyzer named `name` in the search path.
        fn install(&self, name: &str, script: &str) {
            write_program(self.bin.path(), name, script);
        }

        fn request<'a>(&'a self, changed: &'a [ChangedFile]) -> Request<'a> {
            Request {
                repo: &self.repo,
                tree: &self.tree,
                changed,
                disabled: &[],
                trusted: false,
                time_limit: LONG_ENOUGH,
                search_path: self.bin.path().as_os_str(),
            }
        }
    }

    /// Writes an executable shell script. A child process writes it, so that no thread of the
    /// tests holds it open for writing when another runs it.
    fn write_program(folder: &Path, name: &str, script: &str) {
        let status = Command::new("sh")
            .args(["-c", r#"printf '%s\n' "$2" > "$1" && chmod 755 "$1""#, "sh"])
            .arg(folder.join(name))
            .arg(format!("#!/bin/sh\n{script}"))
            .status()
            .unwrap();
        assert!(status.success());
    }

    fn git(dir: &Path, args: &[&str]) -> String {
        let output = Command::new("git")
            .args(args)
            .current_dir(dir)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_AUTHOR_NAME", "Ada")
            .env("GIT_AUTHOR_EMAIL", "ada@example.com")
            .env("GIT_COMMITTER_NAME", "Ada")
            .env("GIT_COMMITTER_EMAIL", "ada@example.com")
            .output()
            .unwrap();
        assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
        String::from_utf8(output.stdout).unwrap().trim_end().to_owned()
    }

    /// A ruff diagnostic covering `start` to `end`, as `ruff check --output-format json`
    /// prints it.
    fn ruff_diagnostic(code: &str, start: u32, end: u32) -> String {
        format!(
            r#"{{"cell": null, "code": "{code}", "end_location": {{"column": 1, "row": {end}}}, "filename": "/x/app.py", "fix": null, "location": {{"column": 1, "row": {start}}}, "message": "{code} here", "noqa_row": {start}, "url": null}}"#
        )
    }

    fn ruff_printing(diagnostics: &[String]) -> String {
        format!("cat > /dev/null\ncat <<'EOF'\n[{}]\nEOF", diagnostics.join(","))
    }

    fn unavailable(report: &Report) -> Vec<(Analyzer, &Reason)> {
        report.unavailable.iter().map(|u| (u.analyzer, &u.reason)).collect()
    }

    fn reason(report: &Report, analyzer: Analyzer) -> Option<&Reason> {
        report.unavailable.iter().find(|u| u.analyzer == analyzer).map(|u| &u.reason)
    }

    #[test]
    fn analyzer_names_are_snake_case_and_distinct() {
        let names = Analyzer::ALL.map(Analyzer::name);

        assert_eq!(names, ["ruff", "gitleaks", "semgrep", "eslint", "tsc", "clippy"]);
        assert_eq!(Analyzer::Clippy.to_string(), "clippy");
    }

    #[test]
    fn only_eslint_tsc_and_clippy_run_repository_code() {
        let running: Vec<_> =
            Analyzer::ALL.into_iter().filter(|a| a.runs_repository_code()).collect();

        assert_eq!(running, [Analyzer::Eslint, Analyzer::Tsc, Analyzer::Clippy]);
    }

    #[test]
    fn ruff_gets_the_committed_content_on_stdin_in_the_worktree() {
        let (fixture, changed) = Fixture::new(&[("pkg/app.py", "committed = 1\n")]);
        fs::write(fixture.worktree().join("pkg/app.py"), "edited = 2\n").unwrap();
        fs::write(fixture.worktree().join("ruff-config-here"), "").unwrap();
        fixture.install(
            "ruff",
            &format!(
                r#"[ "$*" = "check --output-format json --no-cache --exit-zero --stdin-filename pkg/app.py -" ] || {{ echo "args: $*" >&2; exit 7; }}
[ -f ruff-config-here ] || {{ echo "not in the worktree" >&2; exit 7; }}
grep -q committed || {{ echo "not the committed content" >&2; exit 7; }}
cat <<'EOF'
[{}]
EOF"#,
                ruff_diagnostic("F401", 1, 1)
            ),
        );

        let report = run(&fixture.request(&changed)).unwrap();

        assert_eq!(reason(&report, Analyzer::Ruff), None);
        assert_eq!(
            report.hints,
            [Hint {
                analyzer: Analyzer::Ruff,
                path: "pkg/app.py".to_owned(),
                line: 1,
                rule: "F401".to_owned(),
                message: "F401 here".to_owned(),
            }]
        );
    }

    #[test]
    fn hints_are_kept_only_on_changed_lines() {
        let (fixture, mut changed) = Fixture::new(&[("app.py", "1\n2\n3\n4\n5\n6\n7\n")]);
        changed[0].lines = vec![3..=3, 5..=6];
        fixture.install(
            "ruff",
            &ruff_printing(&[
                ruff_diagnostic("A1", 1, 1),
                ruff_diagnostic("A3", 3, 3),
                ruff_diagnostic("A4", 4, 4),
                ruff_diagnostic("A2", 2, 7),
                ruff_diagnostic("A7", 7, 7),
            ]),
        );

        let report = run(&fixture.request(&changed)).unwrap();

        let kept: Vec<_> = report.hints.iter().map(|h| (h.rule.as_str(), h.line)).collect();
        assert_eq!(kept, [("A3", 3), ("A2", 3)]);
        assert_eq!(report.cut, []);
    }

    #[test]
    fn hints_past_fifty_are_cut_and_counted() {
        let content = (1..=60).map(|n| n.to_string()).collect::<Vec<_>>().join("\n");
        let (fixture, changed) = Fixture::new(&[("app.py", &content)]);
        let diagnostics: Vec<_> = (1..=60).rev().map(|n| ruff_diagnostic("E1", n, n)).collect();
        fixture.install("ruff", &ruff_printing(&diagnostics));

        let report = run(&fixture.request(&changed)).unwrap();

        let lines: Vec<_> = report.hints.iter().map(|h| h.line).collect();
        assert_eq!(lines, (1..=50).collect::<Vec<_>>());
        assert_eq!(report.cut, [Cut { analyzer: Analyzer::Ruff, hints: 10 }]);
    }

    #[test]
    fn long_messages_are_cut_on_a_character_boundary() {
        let (fixture, changed) = Fixture::new(&[("app.py", "x\n")]);
        let message = "é".repeat(400);
        fixture.install(
            "ruff",
            &format!(
                r#"cat > /dev/null
cat <<'EOF'
[{{"code": "E1", "message": "{message}", "location": {{"row": 1}}, "end_location": {{"row": 1}}}}]
EOF"#
            ),
        );

        let report = run(&fixture.request(&changed)).unwrap();

        assert_eq!(report.hints[0].message, "é".repeat(150));
    }

    #[test]
    fn an_analyzer_with_nothing_to_check_is_not_mentioned() {
        let (fixture, changed) = Fixture::new(&[("src/main.rs", "fn main() {}\n")]);
        fixture.install("ruff", "exit 1");

        let report = run(&fixture.request(&changed)).unwrap();

        assert_eq!(reason(&report, Analyzer::Ruff), None);
        assert_eq!(report.hints, []);
    }

    #[test]
    fn a_missing_analyzer_is_not_installed() {
        let (fixture, changed) = Fixture::new(&[("app.py", "x\n")]);

        let report = run(&fixture.request(&changed)).unwrap();

        assert_eq!(
            unavailable(&report),
            [
                (Analyzer::Ruff, &Reason::NotInstalled),
                (Analyzer::Gitleaks, &Reason::NotInstalled),
                (Analyzer::Semgrep, &Reason::NotInstalled),
            ]
        );
        assert_eq!(report.hints, []);
    }

    #[test]
    fn a_disabled_analyzer_is_not_run() {
        let (fixture, changed) = Fixture::new(&[("app.py", "x\n")]);
        fixture.install("ruff", "echo ran > \"$0.ran\"; exit 1");
        let request = Request { disabled: &[Analyzer::Ruff], ..fixture.request(&changed) };

        let report = run(&request).unwrap();

        assert_eq!(reason(&report, Analyzer::Ruff), Some(&Reason::Disabled));
        assert!(!fixture.bin.path().join("ruff.ran").exists());
    }

    #[test]
    fn an_analyzer_that_runs_repository_code_needs_trust() {
        let (fixture, changed) = Fixture::new(&[("app.ts", "x\n")]);
        fixture.install("eslint", "exit 0");
        let request = fixture.request(&changed);
        let mut worktree = WorktreeState { request: &request, matches_tree: None };

        let admitted = admit(Analyzer::Eslint, "eslint", &request, &mut worktree).unwrap();

        assert_eq!(admitted, Err(Reason::NotTrusted));
        let trusted = Request { trusted: true, ..request };
        let admitted = admit(Analyzer::Eslint, "eslint", &trusted, &mut worktree).unwrap();
        assert_eq!(admitted, Ok(fs::canonicalize(fixture.bin.path()).unwrap().join("eslint")));
    }

    #[test]
    fn an_analyzer_that_reads_the_whole_project_needs_the_worktree_to_match() {
        let (fixture, changed) = Fixture::new(&[("app.ts", "x\n")]);
        fixture.install("tsc", "exit 0");
        let request = Request { trusted: true, ..fixture.request(&changed) };

        let mut worktree = WorktreeState { request: &request, matches_tree: None };
        let admitted = admit(Analyzer::Tsc, "tsc", &request, &mut worktree).unwrap();
        assert_eq!(admitted, Ok(fs::canonicalize(fixture.bin.path()).unwrap().join("tsc")));

        fs::write(fixture.worktree().join("app.ts"), "moved on\n").unwrap();
        let mut worktree = WorktreeState { request: &request, matches_tree: None };
        let admitted = admit(Analyzer::Tsc, "tsc", &request, &mut worktree).unwrap();
        assert_eq!(admitted, Err(Reason::WorktreeMovedOn));
    }

    #[test]
    fn an_analyzer_past_its_time_limit_is_stopped() {
        let (fixture, changed) = Fixture::new(&[("app.py", "x\n")]);
        fixture.install("ruff", "exec sleep 30");
        let limit = Duration::from_millis(200);
        let request = Request { time_limit: limit, ..fixture.request(&changed) };
        let started = Instant::now();

        let report = run(&request).unwrap();

        assert_eq!(reason(&report, Analyzer::Ruff), Some(&Reason::TimedOut { limit }));
        assert!(started.elapsed() < Duration::from_secs(10), "{:?}", started.elapsed());
    }

    #[test]
    fn a_failing_analyzer_reports_its_error_output_escaped() {
        let (fixture, changed) = Fixture::new(&[("app.py", "x\n")]);
        fixture.install("ruff", r"printf '\033[31mbad config\n' >&2; exit 2");

        let report = run(&fixture.request(&changed)).unwrap();

        let order: Vec<_> = report.unavailable.iter().map(|u| u.analyzer).collect();
        assert_eq!(order, [Analyzer::Ruff, Analyzer::Gitleaks, Analyzer::Semgrep]);
        let failure = &report.unavailable[0];
        let Reason::Failed { detail } = &failure.reason else {
            panic!("{failure:?}");
        };
        assert!(detail.contains("\u{1b}[31mbad config"), "{detail}");
        let shown = failure.to_string();
        assert!(shown.starts_with("ruff was left out, because it failed: "), "{shown}");
        assert!(shown.contains(r"\u{001B}[31mbad config") && !shown.contains('\u{1b}'), "{shown}");
    }

    #[test]
    fn output_that_is_not_json_is_unreadable() {
        let (fixture, changed) = Fixture::new(&[("app.py", "x\n")]);
        fixture.install("ruff", "cat > /dev/null; echo 'All checks passed!'");

        let report = run(&fixture.request(&changed)).unwrap();

        let reason = reason(&report, Analyzer::Ruff);
        assert!(matches!(reason, Some(Reason::OutputUnreadable { .. })), "{reason:?}");
    }

    #[test]
    fn output_past_the_cap_is_unreadable_and_not_parsed() {
        let (fixture, changed) = Fixture::new(&[("app.py", "x\n")]);
        fixture.install(
            "ruff",
            "cat > /dev/null; printf '['; head -c 5000000 /dev/zero | tr '\\0' ' '; printf ']'",
        );

        let report = run(&fixture.request(&changed)).unwrap();

        let Some(Reason::OutputUnreadable { detail }) = reason(&report, Analyzer::Ruff) else {
            panic!("{:?}", report.unavailable);
        };
        assert!(detail.contains("more than the 4 MiB"), "{detail}");
    }

    #[test]
    fn gitleaks_is_asked_to_redact_and_its_secret_never_reaches_a_hint() {
        let secret = "hunter2hunter2hunter2";
        let (fixture, changed) =
            Fixture::new(&[("settings.env", &format!("NAME=x\nTOKEN={secret}\n"))]);
        fixture.install(
            "gitleaks",
            &format!(
                r#"case " $* " in *" --redact=100 "*) ;; *) echo "not redacted" >&2; exit 9;; esac
cat > /dev/null
cat <<'EOF'
[{{"RuleID": "generic-api-key", "Description": "Detected a Generic API Key", "StartLine": 2, "EndLine": 2, "StartColumn": 1, "EndColumn": 27, "Match": "TOKEN={secret}", "Secret": "{secret}", "File": "", "Entropy": 4.1, "Tags": [], "Fingerprint": ":generic-api-key:2"}}]
EOF"#
            ),
        );

        let report = run(&fixture.request(&changed)).unwrap();

        assert_eq!(
            report.hints,
            [Hint {
                analyzer: Analyzer::Gitleaks,
                path: "settings.env".to_owned(),
                line: 2,
                rule: "generic-api-key".to_owned(),
                message: "Detected a Generic API Key".to_owned(),
            }]
        );
        assert!(!format!("{report:?}").contains(secret));
    }

    #[test]
    fn semgrep_without_the_repositorys_own_rules_does_not_run() {
        let (fixture, changed) = Fixture::new(&[("app.py", "x\n")]);
        fixture.install("semgrep", "echo ran > \"$0.ran\"; exit 1");
        let elsewhere = TempDir::new().unwrap();
        fs::write(elsewhere.path().join("rules.yml"), "rules: []\n").unwrap();
        std::os::unix::fs::symlink(
            elsewhere.path().join("rules.yml"),
            fixture.worktree().join(".semgrep.yml"),
        )
        .unwrap();

        let report = run(&fixture.request(&changed)).unwrap();

        assert_eq!(reason(&report, Analyzer::Semgrep), Some(&Reason::NoConfig));
        assert!(!fixture.bin.path().join("semgrep.ran").exists());
    }

    #[test]
    fn semgrep_scans_copies_of_the_committed_files_with_the_repositorys_rules_offline() {
        let (fixture, changed) =
            Fixture::new(&[("lib/app.py", "committed\nline 2\n"), (".semgrep.yml", "rules: []\n")]);
        fs::write(fixture.worktree().join("lib/app.py"), "edited\n").unwrap();
        let config = fixture.repo.worktree().join(".semgrep.yml");
        fixture.install(
            "semgrep",
            &format!(
                r#"[ "$*" = "scan --json --metrics=off --disable-version-check --config {config} ./lib/app.py ./.semgrep.yml" ] || {{ echo "args: $*" >&2; exit 7; }}
[ "$SEMGREP_SEND_METRICS" = off ] || {{ echo "metrics on" >&2; exit 7; }}
grep -q committed ./lib/app.py || {{ echo "not the committed content" >&2; exit 7; }}
cat <<'EOF'
{{"results": [
  {{"check_id": "low", "path": "lib/app.py", "start": {{"line": 1}}, "end": {{"line": 1}}, "extra": {{"message": "minor", "severity": "INFO"}}}},
  {{"check_id": "high", "path": "lib/app.py", "start": {{"line": 2}}, "end": {{"line": 2}}, "extra": {{"message": "major", "severity": "ERROR"}}}}
], "errors": []}}
EOF"#,
                config = config.display()
            ),
        );

        let report = run(&fixture.request(&changed)).unwrap();

        assert_eq!(
            unavailable(&report),
            [(Analyzer::Ruff, &Reason::NotInstalled), (Analyzer::Gitleaks, &Reason::NotInstalled),]
        );
        let kept: Vec<_> = report.hints.iter().map(|h| (h.rule.as_str(), h.line)).collect();
        assert_eq!(kept, [("high", 2), ("low", 1)]);
    }

    #[test]
    fn relative_search_path_entries_are_skipped() {
        let (fixture, _) = Fixture::new(&[("app.py", "x\n")]);
        let bin = TempDir::new().unwrap();
        let program = bin.path().join("ruff");
        fs::write(&program, "#!/bin/sh\n").unwrap();
        fs::set_permissions(&program, fs::Permissions::from_mode(0o755)).unwrap();
        let here = std::env::current_dir().unwrap();
        let climb: PathBuf = here.components().skip(1).map(|_| "..").collect();
        let relative = climb.join(bin.path().strip_prefix("/").unwrap());
        assert!(relative.join("ruff").is_file(), "the relative entry would find it");

        let search_path = std::env::join_paths([relative.as_path(), Path::new(".")]).unwrap();

        assert_eq!(find_program("ruff", &search_path, &fixture.repo), None);
        let search_path = std::env::join_paths([relative.as_path(), bin.path()]).unwrap();
        let found = find_program("ruff", &search_path, &fixture.repo);
        assert_eq!(found, Some(fs::canonicalize(&program).unwrap()));
    }

    #[test]
    fn a_program_inside_the_repository_is_never_run() {
        let (fixture, changed) = Fixture::new(&[("app.py", "x\n")]);
        let venv = fixture.worktree().join(".venv/bin");
        fs::create_dir_all(&venv).unwrap();
        write_program(&venv, "ruff", "echo ran > \"$0.ran\"; exit 1");
        let hooks = fixture.repo.common_dir().join("hooks");
        write_program(&hooks, "ruff", "echo ran > \"$0.ran\"; exit 1");
        let inside = std::env::join_paths([&venv, &hooks]).unwrap();

        let report = run(&Request { search_path: &inside, ..fixture.request(&changed) }).unwrap();

        assert_eq!(reason(&report, Analyzer::Ruff), Some(&Reason::NotInstalled));

        fixture.install("ruff", &ruff_printing(&[ruff_diagnostic("F401", 1, 1)]));
        let inside_first =
            std::env::join_paths([venv.as_path(), hooks.as_path(), fixture.bin.path()]).unwrap();

        let report =
            run(&Request { search_path: &inside_first, ..fixture.request(&changed) }).unwrap();

        assert_eq!(reason(&report, Analyzer::Ruff), None);
        assert_eq!(report.hints.len(), 1);
        assert!(!venv.join("ruff.ran").exists());
        assert!(!hooks.join("ruff.ran").exists());
    }

    #[test]
    fn a_file_that_is_not_executable_is_not_a_program() {
        let bin = TempDir::new().unwrap();
        fs::write(bin.path().join("ruff"), "#!/bin/sh\n").unwrap();

        let (fixture, _) = Fixture::new(&[("app.py", "x\n")]);

        assert_eq!(find_program("ruff", bin.path().as_os_str(), &fixture.repo), None);
    }

    #[test]
    fn the_first_changed_line_a_warning_covers_is_its_line() {
        let changed = [2..=3, 8..=9];

        assert_eq!(first_changed_line(&changed, 1, 1), None);
        assert_eq!(first_changed_line(&changed, 1, 10), Some(2));
        assert_eq!(first_changed_line(&changed, 3, 8), Some(3));
        assert_eq!(first_changed_line(&changed, 4, 7), None);
        assert_eq!(first_changed_line(&changed, 9, 2), Some(9));
    }

    #[test]
    fn cut_to_keeps_whole_characters() {
        assert_eq!(cut_to("abc", 5), "abc");
        assert_eq!(cut_to("aé", 2), "a");
        assert_eq!(cut_to("aé", 3), "aé");
    }
}
