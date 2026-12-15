//! Instruction files, the files coding agents read for a project's rules, and the rules a
//! model extracts from them.
//!
//! Files are found in the tree under review, never the worktree, plus the user's own
//! `~/.claude/CLAUDE.md`. [`rules`] extracts each file's rules, cached by the file's
//! content, and [`applicable`] picks those that cover a change.

mod extract;
mod frontmatter;

use std::fmt;
use std::fs::{self, File};
use std::io::{self, Read};
use std::path::{Path, PathBuf};

use crate::escape;
use crate::git::{Blob, BlobError, BlobReader, GitError, Repo, TreeFile, TreeFiles};
use crate::glob::Glob;
use crate::model::{Backend, ModelError};
use crate::review::{Budget, Deadline};
use crate::store::{Store, StoreError};
use frontmatter::Frontmatter;

pub(crate) use extract::PROMPT_VERSION;

pub(super) const MAX_FILE_BYTES: u64 = 64 * 1024;
pub(super) const MAX_FILES: usize = 100;

/// Where instruction files are found in a tree, and what each covers.
///
/// - A `CLAUDE.md`, `AGENTS.md` or `GEMINI.md` covers its own folder, or everything when it
///   is at the root, as it does for the agents.
/// - A Cursor rule (`.mdc`) covers the globs in its `globs:` frontmatter, or everything with
///   `alwaysApply: true`. With neither, Cursor applies it only on request, so it is left out.
/// - A Copilot `.instructions.md` covers the globs in its `applyTo:` frontmatter, and is left
///   out likewise without them.
/// - Every other file describes the whole project, wherever it lives, and covers everything.
///   So do the user's own `~/.claude/CLAUDE.md` and the caller's extra files.
///
/// Frontmatter globs are `.gitignore` patterns relative to the root, and a comma-separated
/// value or a `{a,b}` group gives several. Only the keys above are read; any other
/// frontmatter is ignored, because these are other tools' files. Names are compared exactly,
/// case and all.
const LOCATIONS: &[(Place, Covers)] = &[
    (Place::Named("CLAUDE.md"), Covers::OwnFolder),
    (Place::Named("AGENTS.md"), Covers::OwnFolder),
    (Place::Named("GEMINI.md"), Covers::OwnFolder),
    (Place::Path(".github/copilot-instructions.md"), Covers::Everything),
    (
        Place::Under { folder: ".github/instructions", prefix: "", suffix: ".instructions.md" },
        Covers::CopilotApplyTo,
    ),
    (Place::Under { folder: ".cursor/rules", prefix: "", suffix: ".mdc" }, Covers::CursorRule),
    (Place::Path(".cursorrules"), Covers::Everything),
    (Place::Path("CONTRIBUTING.md"), Covers::Everything),
    (Place::Path(".github/CONTRIBUTING.md"), Covers::Everything),
    (Place::Path("docs/CONTRIBUTING.md"), Covers::Everything),
    (Place::Path("README.md"), Covers::Everything),
    (Place::Path("ARCHITECTURE.md"), Covers::Everything),
    (Place::Under { folder: "docs", prefix: "architecture", suffix: ".md" }, Covers::Everything),
    (Place::Under { folder: "docs/adr", prefix: "", suffix: ".md" }, Covers::Everything),
    (Place::Under { folder: "docs/decisions", prefix: "", suffix: ".md" }, Covers::Everything),
];

#[derive(Debug, Clone, Copy)]
enum Place {
    /// A file with this name in any folder.
    Named(&'static str),
    /// Exactly this path.
    Path(&'static str),
    /// A file at any depth under `folder` whose name starts with `prefix` and ends with
    /// `suffix`, with something before the suffix.
    Under { folder: &'static str, prefix: &'static str, suffix: &'static str },
}

impl Place {
    fn holds(self, path: &str) -> bool {
        let name = file_name(path);
        match self {
            Place::Named(expected) => name == expected,
            Place::Path(expected) => path == expected,
            Place::Under { folder, prefix, suffix } => {
                path.strip_prefix(folder).is_some_and(|rest| rest.starts_with('/'))
                    && name.len() > suffix.len()
                    && name.len() >= prefix.len() + suffix.len()
                    && name.starts_with(prefix)
                    && name.ends_with(suffix)
            }
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Covers {
    OwnFolder,
    Everything,
    CursorRule,
    CopilotApplyTo,
}

/// The instruction files found for a tree, and those left out.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Discovery {
    /// The user's own file first, then the tree's: those at the root, then the rest, each
    /// group by path.
    pub(crate) files: Vec<InstructionFile>,
    /// The files that were found but left out, and why.
    pub(crate) skipped: Vec<Skipped>,
}

/// One instruction file and the part of the repository it covers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct InstructionFile {
    /// Where the file is.
    pub(crate) location: Location,
    /// The files its rules can cover.
    scope: Scope,
    text: String,
}

/// Where an instruction file is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Location {
    /// A file in the tree under review, by its repository-relative path.
    Repository(String),
    /// The user's own file, outside any repository.
    Home(PathBuf),
}

impl fmt::Display for Location {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Location::Repository(path) => f.write_str(&escape::for_display(path)),
            Location::Home(path) => f.write_str(&escape::for_display(&path.to_string_lossy())),
        }
    }
}

/// The files an instruction file's rules can cover.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Scope {
    /// Every file.
    Everything,
    /// The files under this repository-relative folder, which is never the root.
    Folder(String),
    /// The files that match any of these globs.
    Matching(Vec<Glob>),
}

impl Scope {
    fn covers(&self, path: &str) -> bool {
        match self {
            Scope::Everything => true,
            Scope::Folder(folder) => {
                path.strip_prefix(folder.as_str()).is_some_and(|rest| rest.starts_with('/'))
            }
            Scope::Matching(globs) => globs.iter().any(|glob| glob.matches(path)),
        }
    }

    /// The folder a rule's paths are relative to; empty for the root.
    fn folder(&self) -> &str {
        match self {
            Scope::Folder(folder) => folder,
            Scope::Everything | Scope::Matching(_) => "",
        }
    }
}

/// An instruction file that was found but left out.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Skipped {
    /// Where the file is.
    pub(crate) location: Location,
    /// Why it was left out.
    pub(crate) reason: SkipReason,
}

/// Why an instruction file was left out.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum SkipReason {
    /// It is larger than the 64 KiB read from one file.
    TooLarge {
        /// Its size in bytes.
        size: u64,
    },
    /// It is not UTF-8 text.
    NotUtf8,
    /// It could not be read.
    Unreadable {
        /// Why, with nothing from the file in it.
        detail: String,
    },
    /// Its tool applies it only when asked to, because its frontmatter names no files.
    OnRequestOnly,
    /// Its frontmatter names files with a pattern that is not a valid glob.
    InvalidScope {
        /// What is wrong, with the pattern escaped.
        detail: String,
    },
    /// The tree has more than 100 instruction files, and this one came after the first 100.
    OverLimit,
}

/// [`discover_listed`] on the files of `tree`, any revision that names a tree.
#[cfg(test)]
fn discover(
    repo: &Repo,
    tree: &str,
    extra: &[Glob],
    home: Option<&Path>,
) -> Result<Discovery, GitError> {
    discover_listed(repo, &repo.files(tree)?, extra, home)
}

/// Finds the instruction files of a tree among its `listing`, and reads each.
///
/// `extra` adds files of the tree that match any of its globs, and `home` is the user's own
/// `CLAUDE.md`, which may be a symbolic link. A missing home file is not an error.
///
/// # Errors
///
/// A [`GitError`] when git cannot read the tree's blobs. A file that cannot be used is left
/// out and listed in [`Discovery::skipped`] instead.
pub(crate) fn discover_listed(
    repo: &Repo,
    listing: &TreeFiles,
    extra: &[Glob],
    home: Option<&Path>,
) -> Result<Discovery, GitError> {
    let mut discovery = Discovery::default();
    if let Some(path) = home {
        let location = Location::Home(path.to_owned());
        match read_home(path) {
            Ok(Some(text)) => {
                discovery.files.push(InstructionFile { location, scope: Scope::Everything, text });
            }
            Ok(None) => {}
            Err(reason) => discovery.skipped.push(Skipped { location, reason }),
        }
    }

    let mut found: Vec<(&TreeFile, Covers)> = listing
        .files
        .iter()
        .filter_map(|file| covers(&file.path, extra).map(|covers| (file, covers)))
        .collect();
    found.sort_by(|(a, _), (b, _)| {
        (a.path.contains('/'), &a.path).cmp(&(b.path.contains('/'), &b.path))
    });
    let over = found.split_off(found.len().min(MAX_FILES));

    if !found.is_empty() {
        let mut blobs = repo.blobs()?;
        for (file, covers) in found {
            let location = Location::Repository(file.path.clone());
            let read = read_blob(&mut blobs, file)?
                .and_then(|text| Ok((scope(covers, &file.path, &text)?, text)));
            match read {
                Ok((scope, text)) => {
                    discovery.files.push(InstructionFile { location, scope, text });
                }
                Err(reason) => discovery.skipped.push(Skipped { location, reason }),
            }
        }
    }
    discovery.skipped.extend(over.into_iter().map(|(file, _)| Skipped {
        location: Location::Repository(file.path.clone()),
        reason: SkipReason::OverLimit,
    }));
    Ok(discovery)
}

/// What the file at `path` covers, if it is an instruction file. A built-in location wins
/// over an extra glob.
fn covers(path: &str, extra: &[Glob]) -> Option<Covers> {
    LOCATIONS
        .iter()
        .find(|(place, _)| place.holds(path))
        .map(|(_, covers)| *covers)
        .or_else(|| extra.iter().any(|glob| glob.matches(path)).then_some(Covers::Everything))
}

fn scope(covers: Covers, path: &str, text: &str) -> Result<Scope, SkipReason> {
    match covers {
        Covers::Everything => Ok(Scope::Everything),
        Covers::OwnFolder => Ok(match folder_of(path) {
            "" => Scope::Everything,
            folder => Scope::Folder(folder.to_owned()),
        }),
        Covers::CursorRule => {
            let frontmatter = Frontmatter::parse(text);
            if frontmatter.flag("alwaysApply") {
                Ok(Scope::Everything)
            } else {
                matching(&frontmatter.patterns("globs"))
            }
        }
        Covers::CopilotApplyTo => matching(&Frontmatter::parse(text).patterns("applyTo")),
    }
}

fn matching(patterns: &[String]) -> Result<Scope, SkipReason> {
    if patterns.is_empty() {
        return Err(SkipReason::OnRequestOnly);
    }
    patterns
        .iter()
        .map(|pattern| Glob::new(pattern))
        .collect::<Result<_, _>>()
        .map(Scope::Matching)
        .map_err(|error| SkipReason::InvalidScope { detail: error.to_string() })
}

fn read_blob(
    blobs: &mut BlobReader,
    file: &TreeFile,
) -> Result<Result<String, SkipReason>, GitError> {
    match blobs.read(&file.oid, MAX_FILE_BYTES) {
        Ok(Blob::Content(bytes)) => Ok(String::from_utf8(bytes).map_err(|_| SkipReason::NotUtf8)),
        Ok(Blob::TooLarge { size }) => Ok(Err(SkipReason::TooLarge { size })),
        Err(BlobError::NotFound { .. }) => Ok(Err(SkipReason::Unreadable {
            detail: "its content is missing from the repository".to_owned(),
        })),
        Err(BlobError::Git(error)) => Err(error),
    }
}

/// The user's own file, or `None` when there is none. It is the user's, so a symbolic link
/// is followed, but it must lead to a regular file: opening a pipe would wait forever.
fn read_home(path: &Path) -> Result<Option<String>, SkipReason> {
    let unreadable = |error: io::Error| SkipReason::Unreadable { detail: error.to_string() };
    let not_regular = || SkipReason::Unreadable { detail: "is not a regular file".to_owned() };
    match fs::metadata(path) {
        Ok(metadata) if metadata.is_file() => {}
        Ok(_) => return Err(not_regular()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(unreadable(error)),
    }
    let file = File::open(path).map_err(unreadable)?;
    let metadata = file.metadata().map_err(unreadable)?;
    if !metadata.is_file() {
        return Err(not_regular());
    }
    let mut bytes = Vec::new();
    file.take(MAX_FILE_BYTES + 1).read_to_end(&mut bytes).map_err(unreadable)?;
    if bytes.len() as u64 > MAX_FILE_BYTES {
        return Err(SkipReason::TooLarge { size: metadata.len().max(bytes.len() as u64) });
    }
    String::from_utf8(bytes).map(Some).map_err(|_| SkipReason::NotUtf8)
}

fn file_name(path: &str) -> &str {
    path.rsplit_once('/').map_or(path, |(_, name)| name)
}

fn folder_of(path: &str) -> &str {
    path.rsplit_once('/').map_or("", |(folder, _)| folder)
}

/// The rules extracted from one instruction file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct FileRules {
    /// Where the file is.
    location: Location,
    /// The files its rules can cover.
    scope: Scope,
    /// Its rules, in the order the file states them.
    rules: Vec<Rule>,
    /// Whether they came from the cache or from the model.
    extraction: Extraction,
}

/// One rule an instruction file states.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Rule {
    /// The rule in one sentence, as the model wrote it: untrusted, so escape it to print it.
    pub(crate) text: String,
    /// The first line of the file that states it, from 1.
    pub(crate) line_start: u32,
    /// The last line of the file that states it.
    pub(crate) line_end: u32,
    /// Whether a diff can show the rule being broken.
    checkable: bool,
    /// The files the rule is limited to, relative to the root; empty for the file's whole
    /// scope.
    paths: Vec<Glob>,
}

impl Rule {
    fn covers(&self, scope: &Scope, path: &str) -> bool {
        scope.covers(path) && (self.paths.is_empty() || self.paths.iter().any(|g| g.matches(path)))
    }
}

/// Where a file's rules came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Extraction {
    /// The cache, from an earlier extraction of the same content by the same model and prompt.
    Cached,
    /// The model, now.
    Model {
        /// Model calls made, including retries.
        calls: u32,
        /// Rules the model gave that were invalid, or beyond the 50 kept, and were left out.
        dropped: usize,
    },
}

/// Why a file's rules could not be extracted.
#[derive(Debug, thiserror::Error)]
pub(crate) enum RulesError {
    /// The model could not be asked.
    #[error(transparent)]
    Model(#[from] ModelError),
    /// The model's answer broke the output schema, on the first try and on the retry.
    #[error(
        "the model's list of the rules in {file} did not follow the output schema, twice: \
         {detail}; if this keeps happening, the model may be too small to follow it, so try a \
         larger one"
    )]
    InvalidOutput {
        /// The instruction file, escaped.
        file: String,
        /// What was wrong with each answer, with control characters escaped.
        detail: String,
    },
    /// The cache could not be read or written.
    #[error(transparent)]
    Store(#[from] StoreError),
    /// The review's time budget ran out before the model had answered for every piece, so
    /// nothing was cached and a later review asks again.
    #[error("the review's time budget ran out before the rules were read")]
    OutOfTime,
}

/// The rules in `file`, from the cache when this model and prompt version have read the same
/// content before, and otherwise from the model, one call per piece of about 12 KiB, which
/// are then cached. With a `deadline`, no call starts with too little time left before it,
/// and none outlives it.
///
/// # Errors
///
/// [`RulesError::Model`] if a model call fails, [`RulesError::InvalidOutput`] if the answer
/// for a piece and its retry are both invalid, [`RulesError::OutOfTime`] if `deadline` came
/// first, or [`RulesError::Store`] if the cache fails.
pub(crate) fn rules(
    store: &mut Store,
    backend: &dyn Backend,
    file: &InstructionFile,
    budget: &Budget,
    deadline: Option<&Deadline<'_>>,
) -> Result<FileRules, RulesError> {
    let extracted = extract::rules(
        store,
        backend,
        &file.location,
        &file.text,
        budget,
        PROMPT_VERSION,
        deadline,
    )?;
    let folder = file.scope.folder();
    let rules = extracted
        .rules
        .into_iter()
        .filter_map(|rule| {
            // Never fails: each path is a valid glob, and an escaped folder adds no syntax.
            let paths = rule
                .paths
                .iter()
                .map(|pattern| Glob::new(&joined(folder, pattern)))
                .collect::<Result<_, _>>()
                .ok()?;
            Some(Rule {
                text: rule.text,
                line_start: rule.line_start,
                line_end: rule.line_end,
                checkable: rule.checkable,
                paths,
            })
        })
        .collect();
    Ok(FileRules {
        location: file.location.clone(),
        scope: file.scope.clone(),
        rules,
        extraction: extracted.extraction,
    })
}

/// `pattern`, written in `folder`, rewritten relative to the root, as git reads a pattern
/// in `folder/.gitignore`: one with a `/` before its end is anchored to the folder, and one
/// without matches at any depth below it.
fn joined(folder: &str, pattern: &str) -> String {
    if folder.is_empty() {
        return pattern.to_owned();
    }
    let folder = glob_literal(folder);
    let body = pattern.trim_end_matches(' ');
    let body = body.strip_suffix('/').unwrap_or(body);
    if body.contains('/') {
        format!("{folder}/{}", pattern.strip_prefix('/').unwrap_or(pattern))
    } else {
        format!("{folder}/**/{pattern}")
    }
}

/// `path` as a glob that matches only itself.
fn glob_literal(path: &str) -> String {
    let mut literal = String::with_capacity(path.len());
    for c in path.chars() {
        if matches!(c, '\\' | '*' | '?' | '[') {
            literal.push('\\');
        }
        literal.push(c);
    }
    literal
}

/// A rule that covers a changed file, and the file that states it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Applicable<'a> {
    /// The instruction file, for citing the rule.
    pub(crate) location: &'a Location,
    /// The rule.
    pub(crate) rule: &'a Rule,
}

/// The checkable rules that cover any of the `changed` paths, in the order of `files` and
/// then of each file's rules.
#[must_use]
pub(crate) fn applicable<'a>(files: &'a [FileRules], changed: &[&str]) -> Vec<Applicable<'a>> {
    files
        .iter()
        .flat_map(|file| {
            file.rules
                .iter()
                .filter(|rule| {
                    rule.checkable && changed.iter().any(|path| rule.covers(&file.scope, path))
                })
                .map(|rule| Applicable { location: &file.location, rule })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use std::ffi::OsStr;
    use std::os::unix::fs::symlink;
    use std::process::Command;

    use tempfile::TempDir;

    use super::*;

    fn run_git<S: AsRef<OsStr>>(dir: &Path, args: &[S]) {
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
            .unwrap();
        assert!(output.status.success(), "git failed: {}", String::from_utf8_lossy(&output.stderr));
    }

    fn write(dir: &Path, path: &str, contents: impl AsRef<[u8]>) {
        let path = dir.join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, contents).unwrap();
    }

    /// A repository with one commit holding `files`.
    fn repo_with(files: &[(&str, &str)]) -> (TempDir, Repo) {
        let dir = TempDir::new().unwrap();
        run_git(dir.path(), &["init", "-q", "-b", "main"]);
        for (path, contents) in files {
            write(dir.path(), path, contents);
        }
        run_git(dir.path(), &["add", "-A"]);
        run_git(dir.path(), &["commit", "-q", "--allow-empty", "-m", "Commit"]);
        let repo = Repo::discover(dir.path()).unwrap();
        (dir, repo)
    }

    fn discover_head(repo: &Repo) -> Discovery {
        discover(repo, "HEAD", &[], None).unwrap()
    }

    fn repository(path: &str) -> Location {
        Location::Repository(path.to_owned())
    }

    fn paths(discovery: &Discovery) -> Vec<String> {
        discovery.files.iter().map(|file| file.location.to_string()).collect()
    }

    fn scope_of(discovery: &Discovery, path: &str) -> Scope {
        let file = discovery.files.iter().find(|file| file.location == repository(path));
        file.unwrap_or_else(|| panic!("{path} not found in {discovery:?}")).scope.clone()
    }

    fn globs(patterns: &[&str]) -> Scope {
        Scope::Matching(patterns.iter().map(|pattern| Glob::new(pattern).unwrap()).collect())
    }

    #[test]
    fn finds_every_kind_of_instruction_file_and_no_decoys() {
        let always = "---\nalwaysApply: true\n---\nUse tabs.\n";
        let apply_to = "---\napplyTo: \"**/*.ts\"\n---\nUse strict mode.\n";
        let wanted = [
            "AGENTS.md",
            "ARCHITECTURE.md",
            "CLAUDE.md",
            "CONTRIBUTING.md",
            "GEMINI.md",
            "README.md",
            ".cursorrules",
            ".cursor/rules/style.mdc",
            ".cursor/rules/web/react.mdc",
            ".github/CONTRIBUTING.md",
            ".github/copilot-instructions.md",
            ".github/instructions/api/ts.instructions.md",
            ".github/instructions/go.instructions.md",
            "crates/core/AGENTS.md",
            "crates/core/CLAUDE.md",
            "docs/CONTRIBUTING.md",
            "docs/adr/0001-sqlite.md",
            "docs/adr/old/0000-start.md",
            "docs/architecture.md",
            "docs/decisions/queue.md",
            "docs/design/architecture-v2.md",
            "web/GEMINI.md",
        ];
        let decoys = [
            "src/CLAUDE.md.bak",
            "src/claude.md",
            "src/README.md",
            "src/CONTRIBUTING.md",
            "src/ARCHITECTURE.md",
            "docs/guide.md",
            "docs/adr.md",
            "docs/adr/notes.txt",
            "docs/my-architecture.md",
            "lib/docs/architecture.md",
            ".cursor/rules/.mdc",
            ".cursor/rules/style.md",
            ".cursor/style.mdc",
            ".github/instructions/.instructions.md",
            ".github/instructions/go.md",
            ".github/copilot-instructions.txt",
            "sub/.cursorrules",
            "notes/CLAUDE.md/inside.txt",
        ];
        let files: Vec<(&str, &str)> = wanted
            .iter()
            .chain(&decoys)
            .map(|path| {
                let text = if path.starts_with(".cursor/rules/") {
                    always
                } else if path.starts_with(".github/instructions/") {
                    apply_to
                } else {
                    "Be careful.\n"
                };
                (*path, text)
            })
            .collect();
        let (_dir, repo) = repo_with(&files);

        let discovery = discover_head(&repo);

        let mut expected: Vec<&str> = wanted.to_vec();
        expected.sort_by_key(|path| (path.contains('/'), *path));
        assert_eq!(paths(&discovery), expected);
        assert_eq!(discovery.skipped, []);
    }

    #[test]
    fn agent_files_cover_their_folder_and_other_files_cover_everything() {
        let (_dir, repo) = repo_with(&[
            ("CLAUDE.md", "Root.\n"),
            ("crates/core/CLAUDE.md", "Core.\n"),
            ("docs/CONTRIBUTING.md", "Contribute.\n"),
            ("docs/adr/0001.md", "Decided.\n"),
            (".github/copilot-instructions.md", "Copilot.\n"),
        ]);

        let discovery = discover_head(&repo);

        assert_eq!(scope_of(&discovery, "CLAUDE.md"), Scope::Everything);
        assert_eq!(
            scope_of(&discovery, "crates/core/CLAUDE.md"),
            Scope::Folder("crates/core".into())
        );
        assert_eq!(scope_of(&discovery, "docs/CONTRIBUTING.md"), Scope::Everything);
        assert_eq!(scope_of(&discovery, "docs/adr/0001.md"), Scope::Everything);
        assert_eq!(scope_of(&discovery, ".github/copilot-instructions.md"), Scope::Everything);
    }

    #[test]
    fn cursor_rules_cover_their_globs_or_everything_and_are_left_out_with_neither() {
        let (_dir, repo) = repo_with(&[
            (
                ".cursor/rules/always.mdc",
                "---\ndescription: x\nalwaysApply: true\nglobs: *.ts\n---\nA.\n",
            ),
            (
                ".cursor/rules/globs.mdc",
                "---\nglobs: src/**/*.ts, *.tsx\nalwaysApply: false\n---\nB.\n",
            ),
            (".cursor/rules/braces.mdc", "---\nglobs: \"web/**/*.{ts,tsx}\"\n---\nC.\n"),
            (".cursor/rules/list.mdc", "---\nglobs:\n  - \"*.py\"\n  - tests/**\n---\nD.\n"),
            (".cursor/rules/flow.mdc", "---\nglobs: [\"*.go\", 'cmd/**']\n---\nE.\n"),
            (".cursor/rules/manual.mdc", "---\ndescription: Only when asked\n---\nF.\n"),
            (".cursor/rules/empty.mdc", "---\nglobs:\nalwaysApply: false\n---\nG.\n"),
            (".cursor/rules/bare.mdc", "No frontmatter at all.\n"),
        ]);

        let discovery = discover_head(&repo);

        assert_eq!(scope_of(&discovery, ".cursor/rules/always.mdc"), Scope::Everything);
        assert_eq!(
            scope_of(&discovery, ".cursor/rules/globs.mdc"),
            globs(&["src/**/*.ts", "*.tsx"])
        );
        assert_eq!(
            scope_of(&discovery, ".cursor/rules/braces.mdc"),
            globs(&["web/**/*.ts", "web/**/*.tsx"])
        );
        assert_eq!(scope_of(&discovery, ".cursor/rules/list.mdc"), globs(&["*.py", "tests/**"]));
        assert_eq!(scope_of(&discovery, ".cursor/rules/flow.mdc"), globs(&["*.go", "cmd/**"]));
        let on_request =
            |path: &str| Skipped { location: repository(path), reason: SkipReason::OnRequestOnly };
        assert_eq!(
            discovery.skipped,
            [
                on_request(".cursor/rules/bare.mdc"),
                on_request(".cursor/rules/empty.mdc"),
                on_request(".cursor/rules/manual.mdc"),
            ]
        );
    }

    #[test]
    fn copilot_instructions_cover_their_apply_to_globs_and_are_left_out_without_them() {
        let (_dir, repo) = repo_with(&[
            (
                ".github/instructions/ts.instructions.md",
                "---\napplyTo: \"**/*.ts,**/*.tsx\"\n---\nA.\n",
            ),
            (".github/instructions/all.instructions.md", "---\napplyTo: '**'\n---\nB.\n"),
            (".github/instructions/none.instructions.md", "---\ndescription: x\n---\nC.\n"),
        ]);

        let discovery = discover_head(&repo);

        assert_eq!(
            scope_of(&discovery, ".github/instructions/ts.instructions.md"),
            globs(&["**/*.ts", "**/*.tsx"])
        );
        let all = scope_of(&discovery, ".github/instructions/all.instructions.md");
        assert!(all.covers("a.rs") && all.covers("deep/down/b.py"), "{all:?}");
        assert_eq!(
            discovery.skipped,
            [Skipped {
                location: repository(".github/instructions/none.instructions.md"),
                reason: SkipReason::OnRequestOnly,
            }]
        );
    }

    #[test]
    fn a_frontmatter_glob_that_is_invalid_leaves_the_file_out_with_the_pattern_escaped() {
        let (_dir, repo) =
            repo_with(&[(".cursor/rules/bad.mdc", "---\nglobs: \"src/[a\u{1b}\"\n---\nA.\n")]);

        let discovery = discover_head(&repo);

        assert!(discovery.files.is_empty());
        let [Skipped { reason: SkipReason::InvalidScope { detail }, .. }] =
            discovery.skipped.as_slice()
        else {
            panic!("{discovery:?}")
        };
        assert!(detail.contains("never closed") && !detail.contains('\u{1b}'), "{detail}");
    }

    #[test]
    fn extra_globs_add_files_that_cover_everything() {
        let (_dir, repo) = repo_with(&[
            ("team/style.md", "Style.\n"),
            ("team/other.txt", "Other.\n"),
            ("crates/CLAUDE.md", "Crates.\n"),
        ]);

        let extra = [Glob::new("team/*.md").unwrap(), Glob::new("CLAUDE.md").unwrap()];
        let discovery = discover(&repo, "HEAD", &extra, None).unwrap();

        assert_eq!(paths(&discovery), ["crates/CLAUDE.md", "team/style.md"]);
        assert_eq!(scope_of(&discovery, "team/style.md"), Scope::Everything);
        assert_eq!(scope_of(&discovery, "crates/CLAUDE.md"), Scope::Folder("crates".into()));
    }

    #[test]
    fn reads_the_tree_under_review_and_not_the_worktree() {
        let (dir, repo) = repo_with(&[("CLAUDE.md", "Committed.\n")]);
        write(dir.path(), "CLAUDE.md", "Changed in the worktree.\n");
        write(dir.path(), "AGENTS.md", "Never committed.\n");

        let discovery = discover_head(&repo);

        assert_eq!(paths(&discovery), ["CLAUDE.md"]);
        assert_eq!(discovery.files[0].text, "Committed.\n");
    }

    #[test]
    fn the_home_file_comes_first_covers_everything_and_may_be_a_symlink() {
        let (_dir, repo) = repo_with(&[("CLAUDE.md", "Repository.\n")]);
        let home = TempDir::new().unwrap();
        write(home.path(), "dotfiles/CLAUDE.md", "Mine.\n");
        fs::create_dir_all(home.path().join(".claude")).unwrap();
        let path = home.path().join(".claude/CLAUDE.md");
        symlink(home.path().join("dotfiles/CLAUDE.md"), &path).unwrap();

        let discovery = discover(&repo, "HEAD", &[], Some(&path)).unwrap();

        let first = &discovery.files[0];
        assert_eq!(
            (&first.location, &first.scope, first.text.as_str()),
            (&Location::Home(path.clone()), &Scope::Everything, "Mine.\n")
        );
        assert_eq!(discovery.files.len(), 2);
    }

    #[test]
    fn a_missing_home_file_is_no_file_and_no_problem() {
        let (_dir, repo) = repo_with(&[]);
        let home = TempDir::new().unwrap();

        let discovery = discover(&repo, "HEAD", &[], Some(&home.path().join("CLAUDE.md"))).unwrap();

        assert_eq!(discovery, Discovery::default());
    }

    #[test]
    fn a_home_file_that_is_not_a_regular_file_too_large_or_not_utf8_is_left_out() {
        let (_dir, repo) = repo_with(&[]);
        let home = TempDir::new().unwrap();
        fs::create_dir(home.path().join("folder")).unwrap();
        write(home.path(), "large.md", vec![b'a'; 64 * 1024 + 1]);
        write(home.path(), "binary.md", [0xff, 0xfe]);
        write(home.path(), "limit.md", vec![b'a'; 64 * 1024]);

        let reason = |name: &str| {
            let discovery = discover(&repo, "HEAD", &[], Some(&home.path().join(name))).unwrap();
            discovery.skipped.into_iter().map(|skipped| skipped.reason).collect::<Vec<_>>()
        };

        assert!(matches!(reason("folder").as_slice(), [SkipReason::Unreadable { .. }]));
        assert_eq!(reason("large.md"), [SkipReason::TooLarge { size: 64 * 1024 + 1 }]);
        assert_eq!(reason("binary.md"), [SkipReason::NotUtf8]);
        assert_eq!(reason("limit.md"), []);
    }

    #[test]
    fn a_tree_file_over_64_kib_or_not_utf8_is_left_out() {
        let large = "a".repeat(64 * 1024 + 1);
        let limit = "b".repeat(64 * 1024);
        let (dir, repo) = repo_with(&[("CLAUDE.md", &large), ("AGENTS.md", &limit)]);
        write(dir.path(), "GEMINI.md", [0xff, 0xfe]);
        run_git(dir.path(), &["add", "-A"]);
        run_git(dir.path(), &["commit", "-q", "-m", "Binary"]);

        let discovery = discover_head(&repo);

        assert_eq!(paths(&discovery), ["AGENTS.md"]);
        assert_eq!(
            discovery.skipped,
            [
                Skipped {
                    location: repository("CLAUDE.md"),
                    reason: SkipReason::TooLarge { size: 64 * 1024 + 1 }
                },
                Skipped { location: repository("GEMINI.md"), reason: SkipReason::NotUtf8 },
            ]
        );
    }

    #[test]
    fn at_most_100_files_are_read_root_files_first_and_the_rest_are_listed() {
        let nested: Vec<String> = (0..101).map(|i| format!("a/{i:03}/CLAUDE.md")).collect();
        let mut files: Vec<(&str, &str)> =
            nested.iter().map(|path| (path.as_str(), "Rule.\n")).collect();
        files.push(("README.md", "Read me.\n"));
        files.push(("z/CLAUDE.md", "Last.\n"));
        let (_dir, repo) = repo_with(&files);

        let discovery = discover_head(&repo);

        let read = paths(&discovery);
        assert_eq!(read.len(), 100);
        assert_eq!((read[0].as_str(), read[1].as_str()), ("README.md", "a/000/CLAUDE.md"));
        assert_eq!(read[99], "a/098/CLAUDE.md");
        assert_eq!(
            discovery.skipped,
            ["a/099/CLAUDE.md", "a/100/CLAUDE.md", "z/CLAUDE.md"]
                .map(|path| Skipped { location: repository(path), reason: SkipReason::OverLimit })
        );
    }

    #[test]
    fn an_empty_tree_has_no_instruction_files() {
        let (_dir, repo) = repo_with(&[]);

        assert_eq!(discover_head(&repo), Discovery::default());
    }

    #[test]
    fn a_location_is_displayed_escaped() {
        assert_eq!(repository("a\u{1b}[2J/CLAUDE.md").to_string(), "a\\u{001B}[2J/CLAUDE.md");
    }

    #[test]
    fn a_pattern_in_a_nested_folder_is_joined_as_git_reads_a_nested_gitignore() {
        let cases = [
            ("crates/core", "*.rs", "crates/core/**/*.rs"),
            ("crates/core", "tests/", "crates/core/**/tests/"),
            ("crates/core", "src/*.rs", "crates/core/src/*.rs"),
            ("crates/core", "/src/*.rs", "crates/core/src/*.rs"),
            ("crates/core", "/lib.rs", "crates/core/lib.rs"),
            ("crates/core", "/src/", "crates/core/src/"),
            ("crates/core", "**/*.rs", "crates/core/**/*.rs"),
            ("crates/core", "src/**", "crates/core/src/**"),
            ("app/[id]*?", "*.tsx", "app/\\[id]\\*\\?/**/*.tsx"),
            ("crates/core", "src/", "crates/core/**/src/"),
            ("a\\b", "x", "a\\\\b/**/x"),
            ("", "*.rs", "*.rs"),
            ("", "/src/*.rs", "/src/*.rs"),
            ("", "src/", "src/"),
        ];
        for (folder, pattern, expected) in cases {
            assert_eq!(joined(folder, pattern), expected, "{pattern} in {folder:?}");
        }
    }

    #[test]
    fn a_joined_pattern_matches_exactly_what_it_matched_in_its_folder() {
        let matches = |folder: &str, pattern: &str, path: &str| {
            Glob::new(&joined(folder, pattern)).unwrap().matches(path)
        };

        assert!(matches("crates/core", "*.rs", "crates/core/lib.rs"));
        assert!(matches("crates/core", "*.rs", "crates/core/src/deep/lib.rs"));
        assert!(!matches("crates/core", "*.rs", "crates/cli/main.rs"));
        assert!(!matches("crates/core", "*.rs", "lib.rs"));
        assert!(matches("crates/core", "/src/*.rs", "crates/core/src/lib.rs"));
        assert!(!matches("crates/core", "/src/*.rs", "crates/core/x/src/lib.rs"));
        assert!(!matches("crates/core", "/src/*.rs", "src/lib.rs"));
        assert!(matches("crates/core", "tests/", "crates/core/a/tests/it.rs"));
        assert!(!matches("crates/core", "tests/", "crates/core/tests"));
        assert!(matches("app/[id]", "*.tsx", "app/[id]/page.tsx"));
        assert!(!matches("app/[id]", "*.tsx", "app/i/page.tsx"));
        assert!(matches("", "*.rs", "deep/lib.rs"));
        assert!(matches("", "/src/*.rs", "src/lib.rs"));
        assert!(!matches("", "/src/*.rs", "a/src/lib.rs"));
    }

    fn rule(text: &str, paths: &[&str], checkable: bool) -> Rule {
        Rule {
            text: text.to_owned(),
            line_start: 1,
            line_end: 1,
            checkable,
            paths: paths.iter().map(|pattern| Glob::new(pattern).unwrap()).collect(),
        }
    }

    fn file_rules(path: &str, scope: Scope, rules: Vec<Rule>) -> FileRules {
        FileRules { location: repository(path), scope, rules, extraction: Extraction::Cached }
    }

    /// The applicable rules, each as `<file>: <rule>`.
    fn picked(files: &[FileRules], changed: &[&str]) -> Vec<String> {
        applicable(files, changed)
            .into_iter()
            .map(|found| format!("{}: {}", found.location, found.rule.text))
            .collect()
    }

    #[test]
    fn applicable_picks_checkable_rules_whose_scope_and_paths_cover_a_changed_file() {
        let files = [
            file_rules(
                "CLAUDE.md",
                Scope::Everything,
                vec![
                    rule("everywhere", &[], true),
                    rule("not checkable", &[], false),
                    rule("python only", &["*.py"], true),
                ],
            ),
            file_rules(
                "crates/core/CLAUDE.md",
                Scope::Folder("crates/core".into()),
                vec![rule("core", &[], true), rule("core sql", &["crates/core/**/*.sql"], true)],
            ),
            file_rules(".cursor/rules/ts.mdc", globs(&["*.ts"]), vec![rule("ts", &[], true)]),
            file_rules(
                ".cursor/rules/web.mdc",
                globs(&["web/**"]),
                vec![rule("web tests", &["*.test.ts"], true)],
            ),
        ];

        assert_eq!(picked(&files, &["README.md"]), ["CLAUDE.md: everywhere"]);
        assert_eq!(
            picked(&files, &["crates/core/src/lib.rs"]),
            ["CLAUDE.md: everywhere", "crates/core/CLAUDE.md: core"]
        );
        assert_eq!(picked(&files, &["crates/core2/lib.rs"]), ["CLAUDE.md: everywhere"]);
        assert_eq!(
            picked(&files, &["web/a.test.ts"]),
            [
                "CLAUDE.md: everywhere",
                ".cursor/rules/ts.mdc: ts",
                ".cursor/rules/web.mdc: web tests"
            ]
        );
        assert_eq!(
            picked(&files, &["lib/a.test.ts"]),
            ["CLAUDE.md: everywhere", ".cursor/rules/ts.mdc: ts"]
        );
        assert_eq!(picked(&files, &[]), Vec::<String>::new());
        assert_eq!(picked(&files, &["crates/core/db/q.sql", "tools/x.py"]).len(), 4);
    }
}
