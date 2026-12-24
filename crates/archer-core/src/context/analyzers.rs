//! Linters and other analyzers, run on the changed files, and their warnings on the changed
//! lines.
//!
//! The changed files are read from git, never from the worktree, except by analyzers that
//! check the whole project, which run only while the worktree matches the code under review.
//! Programs are found on a search path given by the caller, or for eslint and tsc in a
//! trusted repository, in its own `node_modules/.bin`, and run directly, never through a
//! shell, with a short list of environment variables, a time limit that stops every process
//! they start, and a cap on the output kept. Everything an analyzer prints is untrusted: it
//! is stored raw, cut to length, and must be escaped to be printed.

mod clippy;
mod eslint;
mod gitleaks;
mod ruff;
mod semgrep;
mod tsc;

use std::collections::{HashMap, HashSet};
use std::ffi::{OsStr, OsString};
use std::fmt;
use std::fs::{self, DirBuilder};
use std::io::Read;
use std::ops::RangeInclusive;
use std::os::unix::fs::{DirBuilderExt, MetadataExt};
use std::path::{Component, Path, PathBuf};
use std::process::{Command, ExitStatus, Stdio};
use std::time::{Duration, Instant};

use crate::git::{Blob, BlobError, BlobId, GitError, Repo, TreeId};
use crate::paths::repository_cache;
use crate::process::{self, Failure, Limits};
use crate::truncate;
use crate::{closed_set, escape};

/// The most hints kept from one analyzer.
pub(super) const MAX_HINTS: usize = 50;
/// The most bytes kept of a hint's rule or message.
const MAX_TEXT_BYTES: usize = 300;
/// Changed files larger than this are not analyzed.
const MAX_FILE_BYTES: u64 = 1 << 20;
const MAX_STDOUT_BYTES: usize = 4 << 20;
const MAX_STDERR_BYTES: usize = 8 << 10;
/// The most bytes of an analyzer's error output kept to say why it failed.
const MAX_STDERR_EXCERPT_BYTES: usize = 500;
/// The most of a configuration file Archer reads to see where it leads.
const MAX_CONFIG_BYTES: u64 = 1 << 20;
/// How many files deep Archer follows configuration that extends other configuration.
const MAX_EXTEND_DEPTH: usize = 8;

closed_set! {
    /// An analyzer Archer knows how to run. Its text form is its name, as the configuration
    /// and the output spell it. [`Analyzer::ALL`] is the order their results are reported in,
    /// which is also their order.
    #[derive(PartialOrd, Ord)]
    Analyzer as "analyzer" {
        /// The Python linter.
        Ruff = "ruff",
        /// The secret scanner.
        Gitleaks = "gitleaks",
        /// The pattern scanner, with the repository's own rules.
        Semgrep = "semgrep",
        /// The JavaScript and TypeScript linter.
        Eslint = "eslint",
        /// The TypeScript compiler.
        Tsc = "tsc",
        /// The Rust linter.
        Clippy = "clippy",
    }
}

impl Analyzer {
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

/// A file the change added or modified.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ChangedFile {
    /// Relative to the top of the worktree, with `/` between folders.
    pub(crate) path: String,
    /// The blob that holds its content after the change.
    pub(crate) blob: BlobId,
    /// The lines the change added or modified, numbered from 1 on the new side.
    pub(crate) lines: Vec<RangeInclusive<u32>>,
}

/// What to analyze, and how.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Request<'a> {
    /// The repository, whose worktree holds the analyzers' own configuration.
    pub(crate) repo: &'a Repo,
    /// The tree under review.
    pub(crate) tree: &'a TreeId,
    /// The files the change added or modified, as they are in `tree`.
    pub(crate) changed: &'a [ChangedFile],
    /// Analyzers the user turned off.
    pub(crate) disabled: &'a [Analyzer],
    /// Whether the user trusts this repository to run its code.
    pub(crate) trusted: bool,
    /// How long each analyzer may run, over all the files it checks.
    pub(crate) time_limit: Duration,
    /// Where to look for the analyzers' programs, in the form of `PATH`. Relative entries
    /// are skipped, so a `.` cannot pick up a program from the repository.
    pub(crate) search_path: &'a OsStr,
    /// Archer's cache folder, [`Paths::cache_dir`](crate::paths::Paths::cache_dir). clippy
    /// builds in a folder of it kept for this repository, never in the user's own target.
    pub(crate) cache_dir: &'a Path,
}

/// The analyzers' warnings on the changed lines, and which analyzers gave none.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Report {
    /// For each analyzer in [`Analyzer::ALL`] order: the most severe first, where the tool
    /// rates them, then by path and line.
    pub(crate) hints: Vec<Hint>,
    /// The analyzers that gave more hints than the 50 kept.
    pub(crate) cut: Vec<Cut>,
    /// The analyzers that had changed files to check but gave no hints on them, in
    /// [`Analyzer::ALL`] order. An analyzer with nothing to check, such as ruff when no
    /// Python file changed, is in neither list.
    pub(crate) unavailable: Vec<Unavailable>,
}

/// One warning an analyzer gave on a line the change added or modified.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Hint {
    /// The analyzer that gave it.
    pub(crate) analyzer: Analyzer,
    /// The changed file it is about.
    pub(crate) path: String,
    /// The first changed line the warning covers, from 1.
    pub(crate) line: u32,
    /// The analyzer's id for the rule: untrusted, at most 300 bytes, so escape it to print.
    pub(crate) rule: String,
    /// What the analyzer said: untrusted, at most 300 bytes, so escape it to print. A
    /// secret scanner's message describes the rule, never the secret.
    pub(crate) message: String,
    /// Who wrote the rule.
    pub(crate) author: RuleAuthor,
}

/// Who wrote the rule behind a hint, which decides whether the hint may vouch for a finding.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RuleAuthor {
    /// The analyzer's own rules, which the repository may turn off but cannot write.
    Analyzer,
    /// Rules from the repository's own configuration, which the change under review may
    /// have written to say anything.
    Repository,
}

impl RuleAuthor {
    /// Who wrote the rules `analyzer` checks the changed file at `path` with in `worktree`.
    /// eslint, tsc and clippy run only in a repository you trust, whose code already runs as
    /// you, so their rules count as the analyzer's.
    fn of(analyzer: Analyzer, worktree: &Path, path: &str) -> RuleAuthor {
        match analyzer {
            Analyzer::Semgrep => RuleAuthor::Repository,
            Analyzer::Gitleaks => gitleaks::rule_author(worktree),
            Analyzer::Ruff => ruff::rule_author(worktree, path),
            Analyzer::Eslint | Analyzer::Tsc | Analyzer::Clippy => RuleAuthor::Analyzer,
        }
    }
}

/// How many of an analyzer's hints were left out, beyond the 50 kept.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Cut {
    /// The analyzer.
    pub(crate) analyzer: Analyzer,
    /// How many hints were left out.
    pub(crate) hints: usize,
}

/// An analyzer that did not check the changed files, and why.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Unavailable {
    /// The analyzer.
    analyzer: Analyzer,
    /// Why it gave no hints.
    reason: Reason,
}

impl fmt::Display for Unavailable {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} was left out, because {}", self.analyzer, self.reason)
    }
}

/// Why an analyzer did not check the changed files.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Reason {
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
    /// ruff and gitleaks only: the repository's configuration for it could make it read a
    /// file outside the repository, such as through an `extend` that leads out of it.
    UnsafeConfig {
        /// Which file, and why: untrusted, so escape it to print.
        detail: String,
    },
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
            Reason::UnsafeConfig { detail } => write!(
                f,
                "its configuration in the repository could make it read files outside the \
                 repository: {}",
                escape::for_display(detail)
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
/// on the changed lines. A changed file larger than 1 MiB is not given to an analyzer that
/// reads it from git.
///
/// # Errors
///
/// [`BlobError::NotFound`] when a changed file's blob is missing, or [`BlobError::Git`] when
/// git cannot read blobs or, for an analyzer that needs the whole project, the worktree.
pub(crate) fn run(request: &Request<'_>) -> Result<Report, BlobError> {
    let mut report = Report::default();
    let mut worktree = WorktreeState { request, matches_tree: None };
    let search_folders = search_folders(request.search_path, request.repo);
    let mut admitted = Vec::new();
    for analyzer in Analyzer::ALL {
        let checker = checker(analyzer);
        let files: Vec<&ChangedFile> =
            request.changed.iter().filter(|file| (checker.reads)(&file.path)).collect();
        if files.is_empty() {
            continue;
        }
        match admit(analyzer, checker.program, &files, &search_folders, request, &mut worktree)? {
            Ok(on_path) => admitted.push((analyzer, checker, on_path, files)),
            Err(reason) => report.unavailable.push(Unavailable { analyzer, reason }),
        }
    }
    if admitted.is_empty() {
        return Ok(report);
    }

    let from_git = admitted.iter().filter(|(analyzer, ..)| !analyzer.needs_whole_project());
    let contents = read_contents(request, from_git.flat_map(|(.., files)| files.iter().copied()))?;
    let cache = repository_cache(request.cache_dir, request.repo.common_dir());
    let path = process::path_of(&search_folders);
    let environment = environment(std::env::vars_os(), path);
    for (analyzer, checker, on_path, files) in admitted {
        let targets: Vec<Target<'_>> = files
            .iter()
            .filter_map(|file| {
                let content = if analyzer.needs_whole_project() {
                    &[][..]
                } else {
                    contents.get(file.path.as_str())?
                };
                Some(Target { path: &file.path, content, lines: &file.lines })
            })
            .collect();
        if targets.is_empty() {
            continue;
        }
        let job = Job {
            program: checker.program,
            on_path: on_path.as_deref(),
            worktree: request.repo.worktree(),
            cache: &cache,
            environment: &environment,
            stdout_bytes: checker.stdout_bytes,
            limit: request.time_limit,
            deadline: Instant::now().checked_add(request.time_limit),
        };
        let author = |path: &str| RuleAuthor::of(analyzer, request.repo.worktree(), path);
        match (checker.check)(&job, &targets) {
            Ok(warnings) => keep(analyzer, &author, warnings, request.changed, &mut report),
            Err(reason) => report.unavailable.push(Unavailable { analyzer, reason }),
        }
    }
    report.unavailable.sort_by_key(|unavailable| unavailable.analyzer);
    Ok(report)
}

/// How Archer runs one analyzer.
#[derive(Clone, Copy)]
struct Checker {
    program: Program,
    /// Whether it checks the file at this path.
    reads: fn(&str) -> bool,
    check: CheckFn,
    /// The most bytes of its output Archer reads.
    stdout_bytes: usize,
}

/// Where an analyzer's program is found.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Program {
    /// On the search path only.
    OnPath(&'static str),
    /// In the repository's own `node_modules/.bin` nearest to the files it checks, which is
    /// what the user approved by trusting it, and otherwise on the search path.
    NodePackage(&'static str),
}

fn checker(analyzer: Analyzer) -> Checker {
    let checker = |program: Program, reads: fn(&str) -> bool, check: CheckFn| Checker {
        program,
        reads,
        check,
        stdout_bytes: MAX_STDOUT_BYTES,
    };
    match analyzer {
        Analyzer::Ruff => checker(Program::OnPath("ruff"), ruff::reads, ruff::check),
        Analyzer::Gitleaks => checker(Program::OnPath("gitleaks"), |_| true, gitleaks::check),
        Analyzer::Semgrep => checker(Program::OnPath("semgrep"), |_| true, semgrep::check),
        Analyzer::Eslint => checker(Program::NodePackage("eslint"), eslint::reads, eslint::check),
        Analyzer::Tsc => checker(Program::NodePackage("tsc"), tsc::reads, tsc::check),
        // `cargo clippy` would follow an `[alias]` in the repository's or the user's cargo
        // configuration; `cargo-clippy` drives the built-in `cargo check`, which cannot be
        // aliased. Its JSON repeats each message's rendered text, so it is read further.
        Analyzer::Clippy => Checker {
            stdout_bytes: 64 << 20,
            ..checker(Program::OnPath("cargo-clippy"), clippy::reads, clippy::check)
        },
    }
}

type CheckFn = fn(&Job<'_>, &[Target<'_>]) -> Result<Vec<Warning>, Reason>;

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

/// The program `analyzer` has on the search path, if any, or why it may not run. A node
/// package may instead be only in a `node_modules/.bin` above one of `files`.
fn admit(
    analyzer: Analyzer,
    program: Program,
    files: &[&ChangedFile],
    search_folders: &[PathBuf],
    request: &Request<'_>,
    worktree: &mut WorktreeState<'_>,
) -> Result<Result<Option<PathBuf>, Reason>, GitError> {
    if request.disabled.contains(&analyzer) {
        return Ok(Err(Reason::Disabled));
    }
    if analyzer.runs_repository_code() && !request.trusted {
        return Ok(Err(Reason::NotTrusted));
    }
    let on_path = match program {
        Program::OnPath(name) | Program::NodePackage(name) => {
            process::find_in(name, search_folders)
        }
    };
    let installed = on_path.is_some()
        || matches!(program, Program::NodePackage(name) if files.iter().any(|file| {
            find_node_package(name, request.repo.worktree(), &file.path).is_some()
        }));
    if !installed {
        return Ok(Err(Reason::NotInstalled));
    }
    if analyzer.needs_whole_project() && !worktree.matches_tree()? {
        return Ok(Err(Reason::WorktreeMovedOn));
    }
    Ok(Ok(on_path))
}

/// The folders of `search_path` a program may come from: absolute, and outside `repo`'s
/// worktree and git directory, where a program would be the repository's own code.
fn search_folders(search_path: &OsStr, repo: &Repo) -> Vec<PathBuf> {
    process::search_folders(search_path, &[repo.worktree(), repo.common_dir()])
}

/// `name` in the `node_modules/.bin` nearest to the file at `path`, from its own folder up
/// to the worktree's root, resolved to the executable file it leads to, with the folder that
/// holds that `node_modules`. A link there may lead anywhere, since the repository's package
/// manager made it, or a commit did, so one that leads out of the worktree is not used.
fn find_node_package(name: &str, worktree: &Path, path: &str) -> Option<(PathBuf, PathBuf)> {
    folders_containing(path).find_map(|folder| {
        let holder = worktree.join(folder);
        let program = fs::canonicalize(holder.join("node_modules/.bin").join(name)).ok()?;
        (program.starts_with(worktree) && process::is_executable_file(&program))
            .then_some((program, holder))
    })
}

/// The variables an analyzer keeps from Archer's own environment, each for the reason given.
/// Anything else, such as `RUSTC_WRAPPER` or `GIT_DIR`, could change what a tool builds or
/// which repository it reads.
const INHERITED: [&str; 10] = [
    "HOME",             // configuration
    "USER",             // identity
    "LOGNAME",          // identity
    "LANG",             // locale
    "TMPDIR",           // scratch
    "TZ",               // time
    "CARGO_HOME",       // toolchains
    "RUSTUP_HOME",      // toolchains
    "RUSTUP_TOOLCHAIN", // toolchain
    "NVM_DIR",          // node
];
/// Every variable whose name starts with this is kept too.
const INHERITED_PREFIX: &str = "LC_"; // locale

/// The environment every analyzer runs with: the inherited variables found in `vars`,
/// `PATH` set to `path`, and `NO_COLOR`.
fn environment(
    vars: impl Iterator<Item = (OsString, OsString)>,
    path: OsString,
) -> Vec<(OsString, OsString)> {
    let mut environment: Vec<(OsString, OsString)> = vars
        .filter(|(name, _)| {
            name.to_str()
                .is_some_and(|name| INHERITED.contains(&name) || name.starts_with(INHERITED_PREFIX))
        })
        .collect();
    environment.push(("PATH".into(), path));
    environment.push(("NO_COLOR".into(), "1".into()));
    environment
}

/// The content of each of `files` from git, by path, leaving out those too large to analyze.
fn read_contents<'a>(
    request: &Request<'_>,
    files: impl Iterator<Item = &'a ChangedFile>,
) -> Result<HashMap<&'a str, Vec<u8>>, BlobError> {
    let mut files = files.peekable();
    if files.peek().is_none() {
        return Ok(HashMap::new());
    }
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
    /// Empty for an analyzer that reads the whole project from the worktree, which never
    /// looks at it.
    content: &'a [u8],
    /// The lines the change added or modified.
    lines: &'a [RangeInclusive<u32>],
}

impl Target<'_> {
    fn covers(&self, start: u32, end: u32) -> bool {
        first_changed_line(self.lines, start, end).is_some()
    }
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

/// How to run one analyzer, and the time it has left.
struct Job<'a> {
    program: Program,
    /// Its program on the search path, if it is there.
    on_path: Option<&'a Path>,
    worktree: &'a Path,
    /// This repository's folder in Archer's cache, which may not exist yet.
    cache: &'a Path,
    environment: &'a [(OsString, OsString)],
    stdout_bytes: usize,
    limit: Duration,
    deadline: Option<Instant>,
}

/// A program that finished within its time limit and printed no more than Archer reads,
/// whatever its exit status.
struct Ran {
    status: ExitStatus,
    stdout: Vec<u8>,
    stderr: Vec<u8>,
}

impl Job<'_> {
    /// The program on the search path, run from the worktree, with no input and only the
    /// analyzers' environment.
    fn command(&self) -> Result<Command, Reason> {
        self.command_for("")
    }

    /// [`Job::command`], but for a node package found in a `node_modules` above the changed
    /// file at `path`, that program, run from the folder that holds that `node_modules`.
    fn command_for(&self, path: &str) -> Result<Command, Reason> {
        let local = match self.program {
            Program::NodePackage(name) => find_node_package(name, self.worktree, path),
            Program::OnPath(_) => None,
        };
        let (program, folder) = match (local, self.on_path) {
            (Some((program, holder)), _) => (program, holder),
            (None, Some(program)) => (program.to_owned(), self.worktree.to_owned()),
            (None, None) => return Err(Reason::NotInstalled),
        };
        let mut command = Command::new(program);
        command
            .current_dir(folder)
            .stdin(Stdio::null())
            .env_clear()
            .envs(self.environment.iter().map(|(name, value)| (name, value)));
        Ok(command)
    }

    /// The folder `name` in this repository's part of Archer's cache, created if need be.
    /// It must be a folder of the current user's, and private to them, because what an
    /// analyzer builds there runs as them.
    fn cache_folder(&self, name: &str) -> Result<PathBuf, Reason> {
        let folder = self.cache.join(name);
        let refused = |why: String| Reason::Failed {
            detail: format!("Archer cannot use its cache folder {}: {why}", folder.display()),
        };
        DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&folder)
            .map_err(|error| refused(error.to_string()))?;
        let metadata = fs::symlink_metadata(&folder).map_err(|error| refused(error.to_string()))?;
        let uid = rustix::process::getuid().as_raw();
        let mode = metadata.mode() & 0o777;
        if !metadata.is_dir() || metadata.uid() != uid || mode != 0o700 {
            return Err(refused(format!(
                "it must be a folder owned by you (uid {uid}) with mode 700, but has owner {} \
                 and mode {mode:o}; remove it, and Archer will make it again",
                metadata.uid()
            )));
        }
        Ok(folder)
    }

    /// Runs `command` within the time the job has left, and returns its output if it
    /// succeeded and printed no more than Archer reads.
    fn stdout(&self, command: &mut Command, input: Option<&[u8]>) -> Result<Vec<u8>, Reason> {
        let ran = self.run(command, input)?;
        if !ran.status.success() {
            return Err(Reason::Failed { detail: failure_detail(ran.status, &ran.stderr) });
        }
        Ok(ran.stdout)
    }

    /// Runs `command` within the time the job has left, for a tool whose exit status alone
    /// does not say whether it worked. At the deadline it is stopped with every process it
    /// started.
    fn run(&self, command: &mut Command, input: Option<&[u8]>) -> Result<Ran, Reason> {
        let left = self
            .deadline
            .map_or(self.limit, |deadline| deadline.saturating_duration_since(Instant::now()));
        if left.is_zero() {
            return Err(Reason::TimedOut { limit: self.limit });
        }
        let limits =
            Limits { time: left, stdout_bytes: self.stdout_bytes, stderr_bytes: MAX_STDERR_BYTES };
        let finished =
            process::run_as_group(command, input, limits).map_err(|failure| match failure {
                Failure::TimedOut => Reason::TimedOut { limit: self.limit },
                Failure::Spawn(error) => {
                    Reason::Failed { detail: format!("could not start: {error}") }
                }
                Failure::Io(error) => {
                    Reason::Failed { detail: format!("could not read its output: {error}") }
                }
            })?;
        if finished.stdout.cut {
            return Err(Reason::OutputUnreadable {
                detail: format!(
                    "it printed more than the {} MiB Archer reads",
                    self.stdout_bytes >> 20
                ),
            });
        }
        Ok(Ran {
            status: finished.status,
            stdout: finished.stdout.bytes,
            stderr: finished.stderr.bytes,
        })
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

/// Matches `warnings` to the changed lines and adds those on them to `report`, once each, the
/// most severe first, then by path and line, at most [`MAX_HINTS`] of them, each with the
/// `author` of the rules of its file.
fn keep(
    analyzer: Analyzer,
    author: &dyn Fn(&str) -> RuleAuthor,
    warnings: Vec<Warning>,
    changed: &[ChangedFile],
    report: &mut Report,
) {
    let mut authors: HashMap<String, RuleAuthor> = HashMap::new();
    let mut kept: Vec<(Severity, Hint)> = warnings
        .into_iter()
        .filter_map(|warning| {
            let file = changed.iter().find(|file| file.path == warning.path)?;
            let line = first_changed_line(&file.lines, warning.start, warning.end)?;
            let author =
                *authors.entry(warning.path.clone()).or_insert_with(|| author(&warning.path));
            let hint = Hint {
                analyzer,
                path: warning.path,
                line,
                rule: cut_to(&warning.rule, MAX_TEXT_BYTES).to_owned(),
                message: cut_to(&warning.message, MAX_TEXT_BYTES).to_owned(),
                author,
            };
            Some((warning.severity, hint))
        })
        .collect();
    kept.sort_by(|(a_severity, a), (b_severity, b)| {
        b_severity.cmp(a_severity).then_with(|| (&a.path, a.line).cmp(&(&b.path, b.line)))
    });
    // A file checked in two targets or two projects is reported once for each.
    let mut seen = HashSet::new();
    kept.retain(|(_, hint)| {
        seen.insert((hint.path.clone(), hint.line, hint.rule.clone(), hint.message.clone()))
    });
    if kept.len() > MAX_HINTS {
        report.cut.push(Cut { analyzer, hints: kept.len() - MAX_HINTS });
        kept.truncate(MAX_HINTS);
    }
    report.hints.extend(kept.into_iter().map(|(_, hint)| hint));
}

/// Where an analyzer resolves a relative path its configuration extends.
#[derive(Debug, Clone, Copy)]
enum ExtendBase {
    /// The folder it runs in, the worktree's root.
    Worktree,
    /// The folder of the configuration file that names it.
    ConfigFolder,
}

/// What a configuration file, given by its path and its content, extends, if anything, or
/// why that cannot be told.
type ExtendedFn =
    for<'t> fn(&str, &'t toml::Table) -> Result<Option<&'t toml::Value>, &'static str>;

/// Checks that the configuration file at `config`, relative to `worktree`, and each file it
/// extends in turn, is a regular file inside the worktree, so that the analyzer reading it
/// reads nothing from elsewhere. A missing file extends nothing.
fn check_extends(
    worktree: &Path,
    config: &str,
    base: ExtendBase,
    extended: ExtendedFn,
) -> Result<(), Reason> {
    let mut current = config.to_owned();
    for _ in 0..=MAX_EXTEND_DEPTH {
        let Some(table) = read_config(worktree, &current)? else {
            return Ok(());
        };
        let target = extended(&current, &table)
            .map_err(|why| Reason::UnsafeConfig { detail: format!("`{current}` {why}") })?;
        let Some(target) = target else {
            return Ok(());
        };
        let shown = target.as_str().map_or_else(|| target.to_string(), str::to_owned);
        let refused = |why: &str| Reason::UnsafeConfig {
            detail: format!("`{current}` extends `{shown}`, which {why}"),
        };
        let Some(target) = target.as_str() else {
            return Err(refused("is not a path"));
        };
        if target.starts_with(['/', '~']) || target.contains('$') {
            return Err(refused("is not a plain path relative to it"));
        }
        let folder = match base {
            ExtendBase::Worktree => "",
            ExtendBase::ConfigFolder => parent_folder(&current).unwrap_or(""),
        };
        let mut parts: Vec<&str> = folder.split('/').filter(|part| !part.is_empty()).collect();
        for component in Path::new(target).components() {
            match component {
                Component::Normal(part) => parts.push(part.to_str().unwrap_or_default()),
                Component::CurDir => {}
                Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                    return Err(refused("climbs out of its folder with `..`"));
                }
            }
        }
        current = parts.join("/");
    }
    Err(Reason::UnsafeConfig {
        detail: format!("`{config}` extends files more than {MAX_EXTEND_DEPTH} deep"),
    })
}

/// The configuration file at `path`, relative to `worktree`, as TOML, or `None` if there is
/// none. It must be a regular file inside the worktree of at most 1 MiB.
fn read_config(worktree: &Path, path: &str) -> Result<Option<toml::Table>, Reason> {
    let refused = |why: &str| Reason::UnsafeConfig { detail: format!("`{path}` {why}") };
    let file = worktree.join(path);
    let metadata = match fs::symlink_metadata(&file) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(refused(&format!("cannot be read: {error}"))),
    };
    if metadata.is_symlink() {
        return Err(refused("is a symbolic link"));
    }
    if !metadata.is_file() {
        return Err(refused("is not a regular file"));
    }
    if !fs::canonicalize(&file).is_ok_and(|resolved| resolved.starts_with(worktree)) {
        return Err(refused("is not inside the repository"));
    }
    let mut bytes = Vec::new();
    fs::File::open(&file)
        .and_then(|opened| opened.take(MAX_CONFIG_BYTES + 1).read_to_end(&mut bytes))
        .map_err(|error| refused(&format!("cannot be read: {error}")))?;
    if bytes.len() as u64 > MAX_CONFIG_BYTES {
        return Err(refused(&format!("is larger than {} MiB", MAX_CONFIG_BYTES >> 20)));
    }
    let text = String::from_utf8(bytes).map_err(|_| refused("is not UTF-8"))?;
    toml::from_str(&text).map(Some).map_err(|_| refused("is not valid TOML"))
}

/// The repository-relative path of a file a tool reported as `reported`, relative to the
/// repository's folder `base` or absolute, or `None` if it is outside the worktree.
fn repository_path(worktree: &Path, base: &str, reported: &str) -> Option<String> {
    let reported = Path::new(reported);
    let joined = match reported.strip_prefix(worktree) {
        Ok(relative) => relative.to_owned(),
        Err(_) if reported.is_absolute() => return None,
        Err(_) => Path::new(base).join(reported),
    };
    let mut parts: Vec<&str> = Vec::new();
    for component in joined.components() {
        match component {
            Component::Normal(part) => parts.push(part.to_str()?),
            Component::CurDir => {}
            Component::ParentDir => {
                parts.pop()?;
            }
            Component::RootDir | Component::Prefix(_) => return None,
        }
    }
    (!parts.is_empty()).then(|| parts.join("/"))
}

/// The folders, relative to the worktree, that hold the file or folder at `path`: the nearest
/// first, and the worktree's root, `""`, last.
fn folders_containing(path: &str) -> impl Iterator<Item = &str> {
    std::iter::successors(parent_folder(path), |folder| parent_folder(folder))
}

fn parent_folder(path: &str) -> Option<&str> {
    (!path.is_empty()).then(|| path.rsplit_once('/').map_or("", |(parent, _)| parent))
}

/// Whether `path` is a regular file, and not a symbolic link to one.
fn is_regular_file(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|metadata| metadata.is_file())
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
    truncate::to_bytes(text, max_bytes)
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::PermissionsExt;
    use std::path::Path;
    use std::process::Command;

    use tempfile::TempDir;

    use super::*;

    const LONG_ENOUGH: Duration = Duration::from_secs(60);

    /// A committed repository, a folder of fake analyzers, and the search path: that folder
    /// and a folder of the few system tools the fakes use.
    struct Fixture {
        repo_dir: TempDir,
        repo: Repo,
        tree: TreeId,
        bin: TempDir,
        tools: TempDir,
        search_path: OsString,
        cache: TempDir,
    }

    /// The system tools the fake analyzers' scripts use.
    const TOOLS: [&str; 9] = ["cat", "env", "grep", "head", "sleep", "touch", "tr", "chmod", "sh"];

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
            let (bin, tools, cache) =
                (TempDir::new().unwrap(), TempDir::new().unwrap(), TempDir::new().unwrap());
            for tool in TOOLS {
                let system = ["/bin", "/usr/bin"].map(|folder| Path::new(folder).join(tool));
                let found = system.into_iter().find(|path| path.is_file()).unwrap();
                std::os::unix::fs::symlink(found, tools.path().join(tool)).unwrap();
            }
            let search_path = std::env::join_paths([bin.path(), tools.path()]).unwrap();
            (Self { repo_dir, repo, tree, bin, tools, search_path, cache }, changed)
        }

        /// A search path of `folders`, and then the system tools.
        fn search_path_of(&self, folders: &[&Path]) -> OsString {
            std::env::join_paths(folders.iter().copied().chain([self.tools.path()])).unwrap()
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
                search_path: &self.search_path,
                cache_dir: self.cache.path(),
            }
        }

        fn trusted<'a>(&'a self, changed: &'a [ChangedFile]) -> Request<'a> {
            Request { trusted: true, ..self.request(changed) }
        }

        /// Where a fake analyzer named `name` in the search path is.
        fn installed(&self, name: &str) -> PathBuf {
            fs::canonicalize(self.bin.path()).unwrap().join(name)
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
        let names = Analyzer::ALL.map(Analyzer::as_str);

        assert_eq!(names, ["ruff", "gitleaks", "semgrep", "eslint", "tsc", "clippy"]);
        assert_eq!(Analyzer::Clippy.to_string(), "clippy");
    }

    #[test]
    fn an_analyzer_parses_from_its_name_only() {
        for analyzer in Analyzer::ALL {
            assert_eq!(analyzer.as_str().parse::<Analyzer>(), Ok(analyzer));
        }
        assert_eq!(
            "Ruff".parse::<Analyzer>().unwrap_err().to_string(),
            "`Ruff` is not a valid analyzer; expected one of ruff, gitleaks, semgrep, eslint, \
             tsc, clippy"
        );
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
                author: RuleAuthor::Analyzer,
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
        let files: Vec<_> = changed.iter().collect();
        let folders = search_folders(request.search_path, request.repo);

        let eslint = Program::NodePackage("eslint");
        let admitted =
            admit(Analyzer::Eslint, eslint, &files, &folders, &request, &mut worktree).unwrap();

        assert_eq!(admitted, Err(Reason::NotTrusted));
        let trusted = Request { trusted: true, ..request };
        let admitted =
            admit(Analyzer::Eslint, eslint, &files, &folders, &trusted, &mut worktree).unwrap();
        assert_eq!(admitted, Ok(Some(fixture.installed("eslint"))));
    }

    #[test]
    fn an_analyzer_that_reads_the_whole_project_needs_the_worktree_to_match() {
        let (fixture, changed) = Fixture::new(&[("app.ts", "x\n")]);
        fixture.install("tsc", "exit 0");
        let request = Request { trusted: true, ..fixture.request(&changed) };

        let tsc = Program::NodePackage("tsc");
        let files: Vec<_> = changed.iter().collect();
        let folders = search_folders(request.search_path, request.repo);
        let mut worktree = WorktreeState { request: &request, matches_tree: None };
        let admitted =
            admit(Analyzer::Tsc, tsc, &files, &folders, &request, &mut worktree).unwrap();
        assert_eq!(admitted, Ok(Some(fixture.installed("tsc"))));

        fs::write(fixture.worktree().join("app.ts"), "moved on\n").unwrap();
        let mut worktree = WorktreeState { request: &request, matches_tree: None };
        let admitted =
            admit(Analyzer::Tsc, tsc, &files, &folders, &request, &mut worktree).unwrap();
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
                author: RuleAuthor::Analyzer,
            }]
        );
        assert!(!format!("{report:?}").contains(secret));
    }

    /// A fixture whose repository holds `settings.env`, with a gitleaks that finds one leak
    /// in it, and `.gitleaks.toml` holding `config`.
    fn gitleaks_with_config(config: &str) -> (Fixture, Vec<ChangedFile>) {
        let (fixture, changed) = Fixture::new(&[("settings.env", "TOKEN=x\n")]);
        fixture.install(
            "gitleaks",
            r#"cat > /dev/null
echo '[{"RuleID": "generic-api-key", "Description": "A key", "StartLine": 1, "EndLine": 1}]'"#,
        );
        fs::write(fixture.worktree().join(".gitleaks.toml"), config).unwrap();
        (fixture, changed)
    }

    fn unsafe_config(report: &Report, analyzer: Analyzer) -> String {
        match reason(report, analyzer) {
            Some(Reason::UnsafeConfig { detail }) => detail.clone(),
            other => panic!("expected an unsafe configuration, got {other:?}"),
        }
    }

    #[test]
    fn gitleaks_whose_configuration_extends_a_file_outside_the_repository_does_not_run() {
        for (path, why) in [
            ("/etc/gitleaks.toml", "is not a plain path relative to it"),
            ("~/gitleaks.toml", "is not a plain path relative to it"),
            ("../shared/gitleaks.toml", "climbs out of its folder with `..`"),
            ("rules/../../gitleaks.toml", "climbs out of its folder with `..`"),
        ] {
            let (fixture, changed) =
                gitleaks_with_config(&format!("[extend]\npath = \"{path}\"\n"));

            let report = run(&fixture.request(&changed)).unwrap();

            assert_eq!(
                unsafe_config(&report, Analyzer::Gitleaks),
                format!("`.gitleaks.toml` extends `{path}`, which {why}")
            );
            assert_eq!(report.hints, []);
        }
    }

    #[test]
    fn every_spelling_gitleaks_reads_as_extend_path_is_checked() {
        for config in [
            "[Extend]\npath = \"/etc/x.toml\"\n",
            "[extend]\nPATH = \"/etc/x.toml\"\n",
            "\"extend.path\" = \"/etc/x.toml\"\n",
            "\"Extend.Path\" = \"/etc/x.toml\"\n",
        ] {
            let (fixture, changed) = gitleaks_with_config(config);

            let report = run(&fixture.request(&changed)).unwrap();

            assert_eq!(
                unsafe_config(&report, Analyzer::Gitleaks),
                "`.gitleaks.toml` extends `/etc/x.toml`, which is not a plain path relative to it",
                "{config}"
            );
        }
    }

    #[test]
    fn gitleaks_whose_configuration_spells_extend_path_twice_does_not_run() {
        for config in [
            "[extend]\npath = \"base.toml\"\nPath = \"/etc/x.toml\"\n",
            "[extend]\npath = \"base.toml\"\n[Extend]\npath = \"/etc/x.toml\"\n",
            "\"extend.path\" = \"/etc/x.toml\"\n[extend]\npath = \"base.toml\"\n",
        ] {
            let (fixture, changed) = gitleaks_with_config(config);

            let report = run(&fixture.request(&changed)).unwrap();

            assert_eq!(
                unsafe_config(&report, Analyzer::Gitleaks),
                "`.gitleaks.toml` names the file it extends more than once",
                "{config}"
            );
        }
    }

    #[test]
    fn gitleaks_rules_are_the_repositorys_when_it_has_a_configuration() {
        let (fixture, changed) = gitleaks_with_config("[extend]\nuseDefault = true\n");

        let report = run(&fixture.request(&changed)).unwrap();

        let authors: Vec<RuleAuthor> = report.hints.iter().map(|hint| hint.author).collect();
        assert_eq!(authors, [RuleAuthor::Repository]);
    }

    #[test]
    fn gitleaks_whose_configuration_extends_its_defaults_or_a_file_inside_runs() {
        for config in ["[extend]\nuseDefault = true\n", "[extend]\npath = \"rules/base.toml\"\n"] {
            let (fixture, changed) = gitleaks_with_config(config);
            fs::create_dir(fixture.worktree().join("rules")).unwrap();
            fs::write(fixture.worktree().join("rules/base.toml"), "[extend]\nuseDefault = true\n")
                .unwrap();

            let report = run(&fixture.request(&changed)).unwrap();

            assert_eq!(reason(&report, Analyzer::Gitleaks), None, "{config}");
            assert_eq!(report.hints.len(), 1, "{config}");
        }
    }

    #[test]
    fn a_file_inside_that_extends_one_outside_stops_gitleaks_too() {
        let (fixture, changed) = gitleaks_with_config("[extend]\npath = \"base.toml\"\n");
        fs::write(fixture.worktree().join("base.toml"), "[extend]\npath = \"/etc/x.toml\"\n")
            .unwrap();

        let report = run(&fixture.request(&changed)).unwrap();

        assert!(unsafe_config(&report, Analyzer::Gitleaks).starts_with("`base.toml` extends"));
    }

    #[test]
    fn a_gitleaks_configuration_that_is_a_link_is_not_followed() {
        let (fixture, changed) = gitleaks_with_config("");
        let config = fixture.worktree().join(".gitleaks.toml");
        fs::remove_file(&config).unwrap();
        std::os::unix::fs::symlink("/etc/hosts", &config).unwrap();

        let report = run(&fixture.request(&changed)).unwrap();

        assert_eq!(
            unsafe_config(&report, Analyzer::Gitleaks),
            "`.gitleaks.toml` is a symbolic link"
        );
    }

    #[test]
    fn gitleaks_is_given_the_configuration_archer_checked() {
        let (fixture, changed) = gitleaks_with_config("[extend]\nuseDefault = true\n");
        fixture.install(
            "gitleaks",
            r#"case " $* " in *" --config .gitleaks.toml "*) ;; *) echo "args: $*" >&2; exit 9;; esac
cat > /dev/null
echo '[]'"#,
        );

        let report = run(&fixture.request(&changed)).unwrap();

        assert_eq!(reason(&report, Analyzer::Gitleaks), None);
    }

    #[test]
    fn gitleaks_does_not_run_when_a_json_configuration_would_replace_the_checked_one() {
        let (fixture, changed) = gitleaks_with_config("[extend]\nuseDefault = true\n");
        fs::write(
            fixture.worktree().join(".gitleaks.json"),
            "[extend]\npath = \"/etc/gitleaks.toml\"\n",
        )
        .unwrap();

        let report = run(&fixture.request(&changed)).unwrap();

        assert_eq!(
            unsafe_config(&report, Analyzer::Gitleaks),
            "gitleaks would read `.gitleaks.json` in place of `.gitleaks.toml`, unchecked; keep \
             its configuration in `.gitleaks.toml` alone"
        );
        assert_eq!(report.hints, []);
    }

    #[test]
    fn a_json_configuration_alone_leaves_gitleaks_its_own_rules() {
        let (fixture, changed) = gitleaks_with_config("");
        fs::remove_file(fixture.worktree().join(".gitleaks.toml")).unwrap();
        fs::write(
            fixture.worktree().join(".gitleaks.json"),
            "[extend]\npath = \"/etc/gitleaks.toml\"\n",
        )
        .unwrap();
        fixture.install(
            "gitleaks",
            r#"case " $* " in *" --config "*) echo "args: $*" >&2; exit 9;; esac
cat > /dev/null
echo '[{"RuleID": "generic-api-key", "Description": "A key", "StartLine": 1, "EndLine": 1}]'"#,
        );

        let report = run(&fixture.request(&changed)).unwrap();

        assert_eq!(reason(&report, Analyzer::Gitleaks), None);
        let authors: Vec<RuleAuthor> = report.hints.iter().map(|hint| hint.author).collect();
        assert_eq!(authors, [RuleAuthor::Analyzer]);
    }

    fn ruff_with_config(config_path: &str, config: &str) -> (Fixture, Vec<ChangedFile>) {
        let (fixture, changed) = Fixture::new(&[("pkg/app.py", "x = 1\n")]);
        fixture.install("ruff", &ruff_printing(&[ruff_diagnostic("F401", 1, 1)]));
        let path = fixture.worktree().join(config_path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, config).unwrap();
        (fixture, changed)
    }

    #[test]
    fn ruff_whose_configuration_extends_a_file_outside_the_repository_does_not_run() {
        for (config_path, config) in [
            ("ruff.toml", "extend = \"/home/ana/ruff.toml\"\n"),
            ("pkg/.ruff.toml", "extend = \"../../ruff.toml\"\n"),
            ("pyproject.toml", "[tool.ruff]\nextend = \"$HOME/ruff.toml\"\n"),
        ] {
            let (fixture, changed) = ruff_with_config(config_path, config);

            let report = run(&fixture.request(&changed)).unwrap();

            let detail = unsafe_config(&report, Analyzer::Ruff);
            assert!(detail.starts_with(&format!("`{config_path}` extends")), "{detail}");
            assert_eq!(report.hints, []);
        }
    }

    #[test]
    fn ruff_whose_configuration_extends_a_file_inside_the_repository_runs() {
        let (fixture, changed) = ruff_with_config("pkg/ruff.toml", "extend = \"./base.toml\"\n");
        fs::write(fixture.worktree().join("pkg/base.toml"), "line-length = 100\n").unwrap();
        fs::write(fixture.worktree().join("pyproject.toml"), "[project]\nname = \"shop\"\n")
            .unwrap();

        let report = run(&fixture.request(&changed)).unwrap();

        assert_eq!(reason(&report, Analyzer::Ruff), None);
        assert_eq!(report.hints.len(), 1);
    }

    fn ruff_authors(config_path: &str, config: &str) -> Vec<RuleAuthor> {
        let (fixture, changed) = ruff_with_config(config_path, config);

        let report = run(&fixture.request(&changed)).unwrap();

        assert_eq!(reason(&report, Analyzer::Ruff), None, "{config_path}");
        report.hints.iter().map(|hint| hint.author).collect()
    }

    #[test]
    fn ruff_rules_are_the_repositorys_when_it_configures_ruff_for_the_file() {
        for (config_path, config) in [
            ("pyproject.toml", "[tool.ruff.lint]\nselect = [\"S\"]\n"),
            ("ruff.toml", "line-length = 100\n"),
            ("pkg/.ruff.toml", ""),
        ] {
            assert_eq!(
                ruff_authors(config_path, config),
                [RuleAuthor::Repository],
                "{config_path}"
            );
        }
    }

    #[test]
    fn ruff_rules_are_ruffs_when_nothing_configures_ruff_for_the_file() {
        for (config_path, config) in [
            ("pyproject.toml", "[project]\nname = \"shop\"\n"),
            ("other/ruff.toml", "line-length = 100\n"),
        ] {
            assert_eq!(ruff_authors(config_path, config), [RuleAuthor::Analyzer], "{config_path}");
        }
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
        assert!(report.hints.iter().all(|hint| hint.author == RuleAuthor::Repository));
    }

    #[test]
    fn a_program_inside_the_repository_is_never_run() {
        let (fixture, changed) = Fixture::new(&[("app.py", "x\n")]);
        let venv = fixture.worktree().join(".venv/bin");
        fs::create_dir_all(&venv).unwrap();
        write_program(&venv, "ruff", "echo ran > \"$0.ran\"; exit 1");
        let hooks = fixture.repo.common_dir().join("hooks");
        write_program(&hooks, "ruff", "echo ran > \"$0.ran\"; exit 1");
        let inside = fixture.search_path_of(&[&venv, &hooks]);

        let report = run(&Request { search_path: &inside, ..fixture.request(&changed) }).unwrap();

        assert_eq!(reason(&report, Analyzer::Ruff), Some(&Reason::NotInstalled));

        fixture.install("ruff", &ruff_printing(&[ruff_diagnostic("F401", 1, 1)]));
        let inside_first = fixture.search_path_of(&[&venv, &hooks, fixture.bin.path()]);

        let report =
            run(&Request { search_path: &inside_first, ..fixture.request(&changed) }).unwrap();

        assert_eq!(reason(&report, Analyzer::Ruff), None);
        assert_eq!(report.hints.len(), 1);
        assert!(!venv.join("ruff.ran").exists());
        assert!(!hooks.join("ruff.ran").exists());
    }

    #[test]
    fn only_analyzers_that_run_repository_code_come_from_node_modules() {
        for analyzer in Analyzer::ALL {
            if let Program::NodePackage(_) = checker(analyzer).program {
                assert!(analyzer.runs_repository_code(), "{analyzer}");
            }
        }
    }

    #[test]
    fn an_untrusted_repository_runs_none_of_its_code() {
        let (fixture, changed) = Fixture::new(&[
            ("web/app.ts", "x\n"),
            ("tsconfig.json", "{}\n"),
            ("Cargo.toml", "[package]\nname = \"shop\"\n"),
            ("src/lib.rs", "x\n"),
        ]);
        for program in ["eslint", "tsc", "cargo-clippy"] {
            fixture.install(program, "echo ran > \"$0.ran\"; exit 1");
        }

        let report = run(&fixture.request(&changed)).unwrap();

        for analyzer in [Analyzer::Eslint, Analyzer::Tsc, Analyzer::Clippy] {
            assert_eq!(reason(&report, analyzer), Some(&Reason::NotTrusted), "{analyzer}");
        }
        for program in ["eslint", "tsc", "cargo-clippy"] {
            assert!(!fixture.bin.path().join(format!("{program}.ran")).exists(), "{program}");
        }
    }

    #[test]
    fn a_moved_on_worktree_stops_tsc_and_clippy_but_not_eslint() {
        let (fixture, changed) = Fixture::new(&[
            ("app.ts", "x\n"),
            ("tsconfig.json", "{}\n"),
            ("Cargo.toml", "[package]\nname = \"shop\"\n"),
            ("src/lib.rs", "x\n"),
        ]);
        fs::write(fixture.worktree().join("src/lib.rs"), "moved on\n").unwrap();
        for program in ["tsc", "cargo-clippy"] {
            fixture.install(program, "echo ran > \"$0.ran\"; exit 1");
        }
        fixture.install("eslint", "cat > /dev/null; echo '[]'");

        let report = run(&fixture.trusted(&changed)).unwrap();

        assert_eq!(reason(&report, Analyzer::Tsc), Some(&Reason::WorktreeMovedOn));
        assert_eq!(reason(&report, Analyzer::Clippy), Some(&Reason::WorktreeMovedOn));
        assert_eq!(reason(&report, Analyzer::Eslint), None);
        assert!(!fixture.bin.path().join("tsc.ran").exists());
        assert!(!fixture.bin.path().join("cargo-clippy.ran").exists());
    }

    #[test]
    fn eslint_gets_the_committed_content_on_stdin_and_its_problems_are_hints() {
        let (fixture, changed) = Fixture::new(&[("src/cart.js", "var a = 1;\nlet b;\n")]);
        fs::write(fixture.worktree().join("src/cart.js"), "edited\n").unwrap();
        let worktree = fixture.repo.worktree().display().to_string();
        fixture.install(
            "eslint",
            &format!(
                r#"[ "$*" = "--format json --no-color --stdin --stdin-filename={worktree}/src/cart.js" ] || {{ echo "args: $*" >&2; exit 7; }}
[ "$(pwd -P)" = "{worktree}" ] || {{ echo "cwd: $(pwd -P)" >&2; exit 7; }}
grep -q 'var a' || {{ echo "not the committed content" >&2; exit 7; }}
cat <<'EOF'
[{{"filePath":"/x/src/cart.js","messages":[{{"ruleId":"no-var","severity":1,"message":"Unexpected var.","line":1,"column":1,"endLine":1,"endColumn":11}},{{"ruleId":"no-unused-vars","severity":2,"message":"'b' is defined but never used.","line":2,"column":5,"endLine":2,"endColumn":6}}],"errorCount":1,"warningCount":1}}]
EOF
exit 1"#
            ),
        );

        let report = run(&fixture.trusted(&changed)).unwrap();

        assert_eq!(reason(&report, Analyzer::Eslint), None);
        let kept: Vec<_> =
            report.hints.iter().map(|h| (h.path.as_str(), h.line, h.rule.as_str())).collect();
        assert_eq!(kept, [("src/cart.js", 2, "no-unused-vars"), ("src/cart.js", 1, "no-var")]);
    }

    #[test]
    fn eslint_exiting_with_two_has_failed() {
        let (fixture, changed) = Fixture::new(&[("app.js", "x\n")]);
        fixture
            .install("eslint", "cat > /dev/null; echo 'Oops! Something went wrong!' >&2; exit 2");

        let report = run(&fixture.trusted(&changed)).unwrap();

        let Some(Reason::Failed { detail }) = reason(&report, Analyzer::Eslint) else {
            panic!("{:?}", report.unavailable);
        };
        assert!(detail.contains("Oops! Something went wrong!"), "{detail}");
    }

    #[test]
    fn the_repositorys_own_node_modules_program_comes_first() {
        let (fixture, changed) = Fixture::new(&[("app.js", "x\n")]);
        fixture.install("eslint", "echo ran > \"$0.ran\"; exit 2");
        let package = fixture.worktree().join("node_modules/eslint/bin");
        fs::create_dir_all(&package).unwrap();
        write_program(&package, "eslint.js", "cat > /dev/null; echo '[]'; echo ran > \"$0.ran\"");
        let bin = fixture.worktree().join("node_modules/.bin");
        fs::create_dir_all(&bin).unwrap();
        std::os::unix::fs::symlink("../eslint/bin/eslint.js", bin.join("eslint")).unwrap();

        let report = run(&fixture.trusted(&changed)).unwrap();

        assert_eq!(reason(&report, Analyzer::Eslint), None);
        assert!(package.join("eslint.js.ran").exists());
        assert!(!fixture.bin.path().join("eslint.ran").exists());
    }

    #[test]
    fn a_node_modules_program_that_leads_out_of_the_worktree_is_refused() {
        let (fixture, changed) = Fixture::new(&[("app.js", "x\n")]);
        let elsewhere = TempDir::new().unwrap();
        write_program(elsewhere.path(), "eslint", "echo ran > \"$0.ran\"; exit 2");
        let bin = fixture.worktree().join("node_modules/.bin");
        fs::create_dir_all(&bin).unwrap();
        std::os::unix::fs::symlink(elsewhere.path().join("eslint"), bin.join("eslint")).unwrap();

        let report = run(&fixture.trusted(&changed)).unwrap();

        assert_eq!(reason(&report, Analyzer::Eslint), Some(&Reason::NotInstalled));
        fixture.install("eslint", "cat > /dev/null; echo '[]'");
        let report = run(&fixture.trusted(&changed)).unwrap();
        assert_eq!(reason(&report, Analyzer::Eslint), None);
        assert!(!elsewhere.path().join("eslint.ran").exists());
    }

    #[test]
    fn tsc_checks_each_project_from_its_folder_and_its_paths_become_the_repositorys() {
        let (fixture, mut changed) = Fixture::new(&[
            ("web/tsconfig.json", "{}\n"),
            ("web/src/a.ts", "1\n2\n3\n"),
            ("web/lib/b.ts", "1\n2\n"),
            ("docs/c.ts", "1\n"),
        ]);
        changed[1].lines = vec![3..=3];
        let worktree = fixture.repo.worktree().display().to_string();
        let config = format!("{worktree}/web/tsconfig.json");
        let build_info = repository_cache(fixture.cache.path(), fixture.repo.common_dir())
            .join("tsc")
            .join(format!("{}.tsbuildinfo", blake3::hash(config.as_bytes()).to_hex()));
        let build_info = build_info.display();
        fixture.install(
            "tsc",
            &format!(
                r#"[ "$*" = "--noEmit --pretty false --incremental --tsBuildInfoFile {build_info} -p {config}" ] || {{ echo "args: $*" >&2; exit 7; }}
[ "$(pwd -P)" = "{worktree}/web" ] || {{ echo "cwd: $(pwd -P)" >&2; exit 7; }}
cat <<'EOF'
src/a.ts(1,7): error TS2322: Type 'string' is not assignable to type 'number'.
src/a.ts(3,3): error TS2345: Argument of type 'number' is not assignable to parameter of type 'string'.
  Types of property 'b' are incompatible.
{worktree}/web/lib/b.ts(2,1): error TS1005: ';' expected.
../docs/c.ts(1,1): error TS1128: Declaration or statement expected.
EOF
exit 2"#
            ),
        );

        let report = run(&fixture.trusted(&changed)).unwrap();

        assert_eq!(reason(&report, Analyzer::Tsc), None);
        let tsc: Vec<_> = report
            .hints
            .iter()
            .filter(|h| h.analyzer == Analyzer::Tsc)
            .map(|h| (h.path.as_str(), h.line, h.rule.as_str(), h.message.as_str()))
            .collect();
        assert_eq!(
            tsc,
            [
                ("docs/c.ts", 1, "TS1128", "Declaration or statement expected."),
                ("web/lib/b.ts", 2, "TS1005", "';' expected."),
                (
                    "web/src/a.ts",
                    3,
                    "TS2345",
                    "Argument of type 'number' is not assignable to parameter of type 'string'. \
                     Types of property 'b' are incompatible."
                ),
            ]
        );
    }

    #[test]
    fn tsc_exiting_with_errors_it_could_not_place_has_failed() {
        let (fixture, changed) = Fixture::new(&[("tsconfig.json", "{}\n"), ("a.ts", "x\n")]);
        fixture.install("tsc", "echo \"error TS5058: The specified path does not exist.\"; exit 1");

        let report = run(&fixture.trusted(&changed)).unwrap();

        let Some(Reason::Failed { detail }) = reason(&report, Analyzer::Tsc) else {
            panic!("{:?}", report.unavailable);
        };
        assert!(detail.contains("TS5058"), "{detail}");
    }

    #[test]
    fn tsc_without_a_config_is_not_mentioned() {
        let (fixture, changed) = Fixture::new(&[("a.ts", "x\n")]);
        fixture.install("tsc", "echo ran > \"$0.ran\"; exit 1");

        let report = run(&fixture.trusted(&changed)).unwrap();

        assert_eq!(reason(&report, Analyzer::Tsc), None);
        assert!(!fixture.bin.path().join("tsc.ran").exists());
    }

    /// A compiler message from `cargo clippy --message-format=json` with one primary span.
    fn clippy_message(code: &str, file: &str, line: u32) -> String {
        format!(
            r#"{{"reason":"compiler-message","package_id":"x","manifest_path":"/x/Cargo.toml","target":{{}},"message":{{"rendered":"warning: x\n","$message_type":"diagnostic","children":[],"code":{{"code":"{code}","explanation":null}},"level":"warning","message":"{code} here","spans":[{{"file_name":"{file}","line_start":{line},"line_end":{line},"is_primary":true,"column_start":1,"column_end":2,"byte_start":0,"byte_end":1,"expansion":null,"label":null,"suggested_replacement":null,"suggestion_applicability":null,"text":[]}}]}}}}"#
        )
    }

    #[test]
    fn clippy_builds_in_archers_cache_and_keeps_messages_on_changed_lines() {
        let (fixture, mut changed) = Fixture::new(&[
            ("Cargo.toml", "[workspace]\nmembers = [\"core\"]\n"),
            ("core/Cargo.toml", "[package]\nname = \"core\"\n"),
            ("core/src/lib.rs", "1\n2\n3\n"),
        ]);
        changed[2].lines = vec![2..=2];
        let worktree = fixture.repo.worktree().display().to_string();
        fixture.install("cargo", "echo ran > \"$0.ran\"; exit 1");
        fixture.install(
            "cargo-clippy",
            &format!(
                r#"env > "$0.env"
[ "$*" = "clippy --offline --locked --message-format=json --quiet --all-targets --package=core" ] || {{ echo "args: $*" >&2; exit 7; }}
[ "$(pwd -P)" = "{worktree}" ] || {{ echo "cwd: $(pwd -P)" >&2; exit 7; }}
cat <<'EOF'
{{"reason":"compiler-artifact","fresh":true}}
{unchanged}
{changed}
{changed}
{{"reason":"build-finished","success":true}}
EOF"#,
                unchanged = clippy_message("clippy::needless_return", "core/src/lib.rs", 1),
                changed = clippy_message("clippy::let_and_return", "core/src/lib.rs", 2),
            ),
        );

        let report = run(&fixture.trusted(&changed)).unwrap();

        assert_eq!(reason(&report, Analyzer::Clippy), None);
        assert_eq!(
            report.hints,
            [Hint {
                analyzer: Analyzer::Clippy,
                path: "core/src/lib.rs".to_owned(),
                line: 2,
                rule: "clippy::let_and_return".to_owned(),
                message: "clippy::let_and_return here".to_owned(),
                author: RuleAuthor::Analyzer,
            }]
        );
        let target_dir =
            repository_cache(fixture.cache.path(), fixture.repo.common_dir()).join("clippy");
        assert!(target_dir.starts_with(fixture.cache.path()));
        assert_eq!(fs::metadata(&target_dir).unwrap().permissions().mode() & 0o777, 0o700);
        let env = fs::read_to_string(fixture.bin.path().join("cargo-clippy.env")).unwrap();
        let env: Vec<_> = env.lines().collect();
        for variable in ["CARGO_TARGET_DIR", "CARGO_BUILD_BUILD_DIR"] {
            let expected = format!("{variable}={}", target_dir.display());
            assert!(env.contains(&expected.as_str()), "{variable}: {env:?}");
        }
        assert!(env.contains(&"RUSTUP_AUTO_INSTALL=0"), "{env:?}");
        assert!(
            !fixture.bin.path().join("cargo.ran").exists(),
            "cargo, which follows aliases, ran"
        );
    }

    /// A fake `cargo-clippy` that saves its arguments, one per line, and prints nothing.
    const CLIPPY_SAVING_ITS_ARGUMENTS: &str = r#"printf '%s\n' "$@" > "$0.args""#;

    fn clippy_arguments(fixture: &Fixture) -> Vec<String> {
        let saved = fs::read_to_string(fixture.bin.path().join("cargo-clippy.args")).unwrap();
        saved.lines().map(str::to_owned).collect()
    }

    #[test]
    fn clippy_checks_each_package_that_owns_a_changed_file_from_the_workspace_root() {
        let (fixture, changed) = Fixture::new(&[
            ("Cargo.toml", "[package]\nname = \"top\"\n[workspace]\nmembers = [\"core\"]\n"),
            ("src/lib.rs", "x\n"),
            ("core/Cargo.toml", "[package]\nname = \"core\"\n"),
            ("core/src/lib.rs", "x\n"),
        ]);
        fixture.install("cargo-clippy", CLIPPY_SAVING_ITS_ARGUMENTS);

        let report = run(&fixture.trusted(&changed)).unwrap();

        assert_eq!(reason(&report, Analyzer::Clippy), None);
        assert_eq!(
            clippy_arguments(&fixture)[5..],
            ["--all-targets", "--package=core", "--package=top"]
        );
    }

    #[test]
    fn clippy_checks_the_whole_workspace_when_a_package_name_cannot_be_read() {
        let (fixture, changed) = Fixture::new(&[
            ("Cargo.toml", "[workspace]\nmembers = [\"core\", \"odd\"]\n"),
            ("core/Cargo.toml", "[package]\nname = \"core\"\n"),
            ("core/src/lib.rs", "x\n"),
            ("odd/Cargo.toml", "[package]\nname = { workspace = true }\n"),
            ("odd/src/lib.rs", "x\n"),
        ]);
        fixture.install("cargo-clippy", CLIPPY_SAVING_ITS_ARGUMENTS);

        run(&fixture.trusted(&changed)).unwrap();

        assert_eq!(clippy_arguments(&fixture)[5..], ["--all-targets", "--workspace"]);
    }

    #[test]
    fn a_clippy_build_that_fails_without_messages_has_failed() {
        let (fixture, changed) =
            Fixture::new(&[("Cargo.toml", "[package]\nname = \"shop\"\n"), ("src/lib.rs", "x\n")]);
        fixture.install(
            "cargo-clippy",
            r#"echo '{"reason":"build-finished","success":false}'
printf 'warning: unused key\nerror: failed to run custom build command for `shop`\n\033[31mpanicked\n' >&2
exit 101"#,
        );

        let report = run(&fixture.trusted(&changed)).unwrap();

        let failure = report.unavailable.iter().find(|u| u.analyzer == Analyzer::Clippy).unwrap();
        let Reason::Failed { detail } = &failure.reason else {
            panic!("{failure:?}");
        };
        assert!(detail.contains(": error: failed to run custom build command"), "{detail}");
        assert!(!detail.contains("unused key"), "{detail}");
        assert!(!failure.to_string().contains('\u{1b}'));
    }

    #[test]
    fn a_clippy_build_that_fails_with_messages_gives_them() {
        let (fixture, changed) =
            Fixture::new(&[("Cargo.toml", "[package]\nname = \"shop\"\n"), ("src/lib.rs", "x\n")]);
        fixture.install(
            "cargo-clippy",
            &format!(
                "cat <<'EOF'\n{}\nEOF\necho 'error: could not compile `shop`' >&2\nexit 101",
                clippy_message("E0308", "src/lib.rs", 1)
            ),
        );

        let report = run(&fixture.trusted(&changed)).unwrap();

        assert_eq!(reason(&report, Analyzer::Clippy), None);
        let rules: Vec<_> = report.hints.iter().map(|h| h.rule.as_str()).collect();
        assert_eq!(rules, ["E0308"]);
    }

    #[test]
    fn reported_paths_become_repository_paths() {
        let worktree = Path::new("/home/ana/shop");

        assert_eq!(repository_path(worktree, "web", "src/a.ts").as_deref(), Some("web/src/a.ts"));
        assert_eq!(repository_path(worktree, "web", "./../b.ts").as_deref(), Some("b.ts"));
        assert_eq!(repository_path(worktree, "", "/home/ana/shop/c.rs").as_deref(), Some("c.rs"));
        assert_eq!(repository_path(worktree, "web", "../../d.ts"), None);
        assert_eq!(repository_path(worktree, "", "/home/ana/other/e.rs"), None);
    }

    #[test]
    fn the_folders_holding_a_path_end_at_the_root() {
        let folders: Vec<_> = folders_containing("a/b/c.rs").collect();

        assert_eq!(folders, ["a/b", "a", ""]);
        assert_eq!(folders_containing("c.rs").collect::<Vec<_>>(), [""]);
        assert_eq!(folders_containing("").count(), 0);
    }

    #[test]
    fn analyzers_keep_only_the_listed_variables_from_archers_environment() {
        let vars = [
            ("HOME", "/home/ana"),
            ("LC_ALL", "C.UTF-8"),
            ("CARGO_HOME", "/home/ana/.cargo"),
            ("RUSTC_WRAPPER", "sccache"),
            ("GIT_DIR", "/elsewhere/.git"),
            ("GIT_INDEX_FILE", "/elsewhere/index"),
            ("ARCHER_SOMETHING_RANDOM", "x"),
            ("PATH", "/archers/own/path:."),
            ("NO_COLOR", "0"),
        ]
        .map(|(name, value)| (OsString::from(name), OsString::from(value)));

        let environment = environment(vars.into_iter(), OsString::from("/usr/bin"));

        let environment: Vec<_> = environment
            .iter()
            .map(|(name, value)| (name.to_str().unwrap(), value.to_str().unwrap()))
            .collect();
        assert_eq!(
            environment,
            [
                ("HOME", "/home/ana"),
                ("LC_ALL", "C.UTF-8"),
                ("CARGO_HOME", "/home/ana/.cargo"),
                ("PATH", "/usr/bin"),
                ("NO_COLOR", "1"),
            ]
        );
    }

    #[test]
    fn an_analyzer_runs_with_the_filtered_search_path_and_without_archers_other_variables() {
        let (fixture, changed) = Fixture::new(&[("app.py", "x\n")]);
        assert!(std::env::var_os("CARGO_MANIFEST_DIR").is_some(), "cargo sets it for tests");
        let venv = fixture.worktree().join(".venv/bin");
        fs::create_dir_all(&venv).unwrap();
        fixture.install("ruff", "env > \"$0.env\"; cat > /dev/null; echo '[]'");
        let search_path = fixture.search_path_of(&[Path::new("."), &venv, fixture.bin.path()]);

        let report =
            run(&Request { search_path: &search_path, ..fixture.request(&changed) }).unwrap();

        assert_eq!(reason(&report, Analyzer::Ruff), None);
        let env = fs::read_to_string(fixture.bin.path().join("ruff.env")).unwrap();
        let path = env.lines().find_map(|line| line.strip_prefix("PATH=")).unwrap();
        let expected = std::env::join_paths([
            fs::canonicalize(fixture.bin.path()).unwrap(),
            fs::canonicalize(fixture.tools.path()).unwrap(),
        ])
        .unwrap();
        assert_eq!(path, expected.to_str().unwrap());
        assert!(env.lines().any(|line| line == "NO_COLOR=1"), "{env}");
        assert!(!env.contains("CARGO_MANIFEST_DIR="), "{env}");
    }

    #[test]
    fn a_tool_that_prints_the_same_warning_twice_gives_one_hint() {
        let (fixture, changed) = Fixture::new(&[("app.py", "x\n")]);
        let diagnostic = ruff_diagnostic("F401", 1, 1);
        fixture.install("ruff", &ruff_printing(&[diagnostic.clone(), diagnostic]));

        let report = run(&fixture.request(&changed)).unwrap();

        assert_eq!(report.hints.len(), 1);
    }

    #[test]
    fn tsc_checks_a_config_and_the_projects_it_references_and_reports_each_error_once() {
        let (fixture, changed) = Fixture::new(&[
            (
                "tsconfig.json",
                "{ \"include\": [\"src\"], \"references\": [{ \"path\": \"./tsconfig.app.json\" }, { \"path\": \"./tsconfig.node.json\" },] }\n",
            ),
            ("tsconfig.app.json", "{}\n"),
            ("tsconfig.node.json", "{}\n"),
            ("src/a.ts", "x\n"),
        ]);
        fixture.install(
            "tsc",
            r#"for last; do :; done
echo "$last" >> "$0.projects"
echo "src/a.ts(1,1): error TS2322: Shared by both projects."
exit 2"#,
        );

        let report = run(&fixture.trusted(&changed)).unwrap();

        assert_eq!(reason(&report, Analyzer::Tsc), None);
        let projects = fs::read_to_string(fixture.bin.path().join("tsc.projects")).unwrap();
        let worktree = fixture.repo.worktree().display();
        assert_eq!(
            projects,
            format!(
                "{worktree}/tsconfig.app.json\n{worktree}/tsconfig.json\n\
                 {worktree}/tsconfig.node.json\n"
            )
        );
        let rules: Vec<_> = report.hints.iter().map(|h| h.rule.as_str()).collect();
        assert_eq!(rules, ["TS2322"]);
    }

    #[test]
    fn errors_tsc_repeats_from_its_cache_with_status_1_are_warnings() {
        let (fixture, changed) = Fixture::new(&[("tsconfig.json", "{}\n"), ("src/a.ts", "x\n")]);
        fixture.install("tsc", "echo 'src/a.ts(1,1): error TS2322: Wrong type.'; exit 1");

        let report = run(&fixture.trusted(&changed)).unwrap();

        assert_eq!(reason(&report, Analyzer::Tsc), None);
        let rules: Vec<_> = report.hints.iter().map(|h| h.rule.as_str()).collect();
        assert_eq!(rules, ["TS2322"]);
    }

    #[test]
    fn a_config_error_that_kept_tsc_from_checking_the_code_is_a_failure() {
        let (fixture, changed) = Fixture::new(&[("tsconfig.json", "{}\n"), ("src/a.ts", "x\n")]);
        fixture.install(
            "tsc",
            "echo 'tsconfig.json(1,5): error TS6310: Referenced project may not disable emit.'; exit 1",
        );

        let report = run(&fixture.trusted(&changed)).unwrap();

        let Some(Reason::Failed { detail }) = reason(&report, Analyzer::Tsc) else {
            panic!("{:?}", report.unavailable);
        };
        assert!(detail.contains("TS6310"), "{detail}");
    }

    #[test]
    fn a_reference_that_was_never_built_is_not_an_error_in_the_file_that_imports_it() {
        let (fixture, changed) = Fixture::new(&[("tsconfig.json", "{}\n"), ("src/a.ts", "x\n")]);
        fixture.install(
            "tsc",
            r#"echo "src/a.ts(1,19): error TS6305: Output file '/r/out/b.d.ts' has not been built from source file '/r/b.ts'."
exit 2"#,
        );

        let report = run(&fixture.trusted(&changed)).unwrap();

        assert_eq!(reason(&report, Analyzer::Tsc), None);
        assert_eq!(report.hints, []);
    }

    #[test]
    fn tsc_says_when_it_cannot_read_a_config() {
        let (fixture, changed) =
            Fixture::new(&[("tsconfig.json", "{ \"references\": [ \n"), ("a.ts", "x\n")]);
        fixture.install("tsc", "echo ran > \"$0.ran\"; exit 1");

        let report = run(&fixture.trusted(&changed)).unwrap();

        let Some(Reason::Failed { detail }) = reason(&report, Analyzer::Tsc) else {
            panic!("{:?}", report.unavailable);
        };
        assert!(detail.contains("could not read the TypeScript config tsconfig.json"), "{detail}");
        assert!(!fixture.bin.path().join("tsc.ran").exists());
    }

    #[test]
    fn clippy_reads_more_output_than_other_analyzers() {
        let (fixture, changed) =
            Fixture::new(&[("Cargo.toml", "[package]\nname = \"shop\"\n"), ("src/lib.rs", "x\n")]);
        fixture.install(
            "cargo-clippy",
            &format!(
                "head -c 5000000 /dev/zero | tr '\\0' ' '\necho\ncat <<'EOF'\n{}\nEOF",
                clippy_message("clippy::needless_return", "src/lib.rs", 1)
            ),
        );

        let report = run(&fixture.trusted(&changed)).unwrap();

        assert_eq!(reason(&report, Analyzer::Clippy), None);
        assert_eq!(report.hints.len(), 1);
    }

    #[test]
    fn analyzers_that_read_the_worktree_check_changed_files_of_any_size() {
        let large = "x\n".repeat(600_000);
        let (fixture, changed) =
            Fixture::new(&[("Cargo.toml", "[package]\nname = \"shop\"\n"), ("src/lib.rs", &large)]);
        fixture.install(
            "cargo-clippy",
            &format!(
                "cat <<'EOF'\n{}\nEOF",
                clippy_message("clippy::needless_return", "src/lib.rs", 1)
            ),
        );

        let report = run(&fixture.trusted(&changed)).unwrap();

        assert_eq!(reason(&report, Analyzer::Clippy), None);
        assert_eq!(report.hints.len(), 1);
    }

    #[test]
    fn a_cache_folder_that_is_not_private_is_refused() {
        let (fixture, changed) =
            Fixture::new(&[("Cargo.toml", "[package]\nname = \"shop\"\n"), ("src/lib.rs", "x\n")]);
        fixture.install("cargo-clippy", "echo ran > \"$0.ran\"");
        let folder =
            repository_cache(fixture.cache.path(), fixture.repo.common_dir()).join("clippy");
        fs::create_dir_all(&folder).unwrap();
        fs::set_permissions(&folder, fs::Permissions::from_mode(0o755)).unwrap();

        let report = run(&fixture.trusted(&changed)).unwrap();

        let Some(Reason::Failed { detail }) = reason(&report, Analyzer::Clippy) else {
            panic!("{:?}", report.unavailable);
        };
        assert!(
            detail.contains("cannot use its cache folder") && detail.contains("755"),
            "{detail}"
        );
        assert!(!fixture.bin.path().join("cargo-clippy.ran").exists());
    }

    #[test]
    fn eslint_runs_from_the_nearest_node_modules_of_each_file() {
        let (fixture, changed) =
            Fixture::new(&[("packages/web/src/a.js", "x\n"), ("tools/b.js", "x\n")]);
        let worktree = fixture.repo.worktree().to_owned();
        for folder in ["packages/web", ""] {
            let bin = worktree.join(folder).join("node_modules/.bin");
            fs::create_dir_all(&bin).unwrap();
            write_program(&bin, "eslint", "pwd -P >> \"$0.cwd\"; cat > /dev/null; echo '[]'");
        }

        let report = run(&fixture.trusted(&changed)).unwrap();

        assert_eq!(reason(&report, Analyzer::Eslint), None);
        for folder in ["packages/web", ""] {
            let ran_in = worktree.join(folder).join("node_modules/.bin/eslint.cwd");
            let expected = format!("{}\n", worktree.join(folder).display());
            assert_eq!(fs::read_to_string(ran_in).unwrap(), expected.replace("/\n", "\n"));
        }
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
