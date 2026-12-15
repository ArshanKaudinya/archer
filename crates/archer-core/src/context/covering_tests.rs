//! The `tests` items: for each changed file, the test files that cover it, and whether the
//! change touched them. `docs/context.md` describes the source.
//!
//! Everything is read from the code index of the tree after the change. Paths, names and
//! imports come from the repository, so each is escaped as it goes into an item.

use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fmt;
use std::ops::RangeInclusive;

use super::item::{Item, Source};
use super::test_paths::{self, Family, TestRole};
use crate::diff::{FileDiff, LineKind, escape_for_prompt, escape_path};
use crate::escape;
use crate::index::{Definition, DefinitionKind, IndexError, IndexedTree};
use crate::store::Store;

/// Changed files looked at; the rest are reported as left out.
const MAX_FILES: usize = 50;
/// Changed symbols of one file whose references are looked up.
pub(super) const MAX_NAMES_PER_FILE: usize = 20;
/// Uses of a name read per changed symbol. The index hands over calls first.
pub(super) const REFERENCE_POOL: usize = 1000;
/// Inline test modules read per name in [`INLINE_MODULE_NAMES`].
const MAX_INLINE_MODULES: usize = 10_000;
/// The names of a Rust module that holds a file's own tests, as `#[cfg(test)] mod tests`.
/// The index keeps no attributes, so the name tells.
const INLINE_MODULE_NAMES: [&str; 2] = ["tests", "test"];
const TEST_FILES_PER_ITEM: usize = 8;
const TEST_NAMES_PER_FILE: usize = 5;

/// The change whose tests are wanted.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Request<'a> {
    /// The tree after the change, indexed.
    pub(crate) head: &'a IndexedTree,
    /// Every file of the change.
    pub(crate) files: &'a [ChangedFile<'a>],
}

/// A file of the change.
#[derive(Debug, Clone)]
pub(crate) struct ChangedFile<'a> {
    /// Its change, as `Repo::diff` makes it.
    pub(crate) diff: &'a FileDiff,
    /// The names of the symbols the change touches in it: added, modified or removed.
    pub(crate) symbols: Vec<&'a str>,
}

/// The `tests` items, and what was left out of them.
#[derive(Debug)]
pub(crate) struct TestsContext {
    /// One item per changed file that has tests, in the order of the files.
    pub(crate) items: Vec<Item>,
    /// What was left out, in the order it was found.
    pub(crate) left_out: Vec<LeftOut>,
}

/// Something about the change whose tests may be missing.
#[derive(Debug)]
pub(crate) enum LeftOut {
    /// Changed files past the first 50, whose tests are not looked for.
    Files {
        /// How many.
        count: usize,
    },
    /// Changed symbols of one file past its first 20, whose references in tests are not
    /// looked for.
    Names {
        /// The changed file.
        path: String,
        /// How many symbols.
        count: usize,
    },
    /// A changed symbol whose uses were too many to read, so tests that reference it may be
    /// missing.
    References {
        /// The changed file.
        path: String,
        /// The symbol's name.
        name: String,
    },
    /// Rust modules named like inline tests were too many to read, so some files with
    /// inline tests are not known as tests.
    InlineModules,
}

impl fmt::Display for LeftOut {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let shown = |text: &str| escape::for_display(text).into_owned();
        match self {
            LeftOut::Files { count } => write!(
                f,
                "changed files past the first {MAX_FILES} have no tests listed: {count} of them"
            ),
            LeftOut::Names { path, count } => write!(
                f,
                "{}: changed symbols past the first {MAX_NAMES_PER_FILE} are not looked for in \
                 tests: {count} of them",
                shown(path)
            ),
            LeftOut::References { path, name } => write!(
                f,
                "{}: uses of {} past the first {REFERENCE_POOL} are not read, so tests that \
                 reference it may be missing",
                shown(path),
                shown(name)
            ),
            LeftOut::InlineModules => write!(
                f,
                "Rust modules named {} past the first {MAX_INLINE_MODULES} are not read, so \
                 some files with inline tests are not known as tests",
                INLINE_MODULE_NAMES.join(" or ")
            ),
        }
    }
}

/// Builds one `tests` item per changed file, outside tests, that has test files covering
/// it. Only files with hunks count as changed, and only the first 50. A test file covers a
/// changed file, from the strongest evidence to the weakest, when:
///
/// - **it references** the name of a symbol the change touches, in its tests;
/// - **it is named like it,** by its language's convention, as `test_refund.py` or
///   `tests/test_refund.py` for `refund.py`, `refund.test.ts` for `refund.ts`, or
///   `refund_test.go` for `refund.go`;
/// - **it imports it,** matched as a best effort per language: a Python module by its
///   dotted path, a JavaScript or TypeScript relative specifier resolved to the file with
///   or without its extension or `/index`, a Go package path ending with the file's folder,
///   or a Rust `crate::` or `super::` path naming the file's module in the same crate;
/// - **it is the changed file itself,** a Rust file with an inline test module.
///
/// A test file is one whose path says so (see `test_paths`), or the lines of a Rust module
/// named `tests` or `test` that has a body. `conftest.py` supports tests and covers nothing.
///
/// Each test file is listed once, for its strongest evidence: references first, those
/// referencing more of the changed names before the others, then by path. An item lists at
/// most 8 test files, each with whether the change touched its tests and, for references,
/// at most 5 names of the test functions holding them.
///
/// # Errors
///
/// [`IndexError`] when the code index cannot be queried.
pub(crate) fn gather(store: &Store, request: &Request<'_>) -> Result<TestsContext, IndexError> {
    let mut left_out = Vec::new();
    let mut changed: Vec<&ChangedFile<'_>> = request
        .files
        .iter()
        .filter(|file| {
            !file.diff.hunks.is_empty() && test_paths::test_role(file.diff.path()).is_none()
        })
        .collect();
    if changed.len() > MAX_FILES {
        left_out.push(LeftOut::Files { count: changed.len() - MAX_FILES });
        changed.truncate(MAX_FILES);
    }
    if changed.is_empty() {
        return Ok(TestsContext { items: Vec::new(), left_out });
    }

    let tests = TestFiles::of(store, request.head, &mut left_out)?;
    let imports = tests.imports(store, request.head)?;
    let diffs: HashMap<&str, &FileDiff> = request
        .files
        .iter()
        .filter_map(|file| Some((file.diff.new_path.as_deref()?, file.diff)))
        .collect();
    let mut items = Vec::new();
    for file in changed {
        let found = covering(store, request.head, &tests, &imports, file, &mut left_out)?;
        if !found.is_empty() {
            items.push(item(store, request.head, &tests, &diffs, file.diff.path(), &found)?);
        }
    }
    Ok(TestsContext { items, left_out })
}

/// The test files of the tree.
struct TestFiles {
    /// Files whose path says they hold tests.
    whole: BTreeSet<String>,
    /// Other Rust files, with their inline test modules.
    inline: BTreeMap<String, Vec<InlineModule>>,
}

struct InlineModule {
    name: String,
    lines: RangeInclusive<u32>,
}

/// Whether `definition`, in the file at `path`, is an inline test module: a Rust module
/// named like one, with a body, in a file that is not a test file already.
pub(super) fn is_inline_test_module(path: &str, definition: &Definition) -> bool {
    definition.kind == DefinitionKind::Module
        && INLINE_MODULE_NAMES.contains(&definition.name.as_str())
        && definition.lines.start() < definition.lines.end()
        && test_paths::family_of(path) == Some(Family::Rust)
        && test_paths::test_role(path).is_none()
}

/// An import made by tests.
struct TestImport {
    importer: String,
    /// The inline test module it is made in, when it is in one.
    inline_module: Option<String>,
    module: String,
}

impl TestFiles {
    fn of(
        store: &Store,
        head: &IndexedTree,
        left_out: &mut Vec<LeftOut>,
    ) -> Result<Self, IndexError> {
        let whole: BTreeSet<String> = head
            .paths()
            .filter(|path| test_paths::test_role(path) == Some(TestRole::Tests))
            .map(str::to_owned)
            .collect();
        let mut inline: BTreeMap<String, Vec<InlineModule>> = BTreeMap::new();
        let mut cut = false;
        for name in INLINE_MODULE_NAMES {
            let found = head.definitions_named(store, name, MAX_INLINE_MODULES + 1)?;
            cut |= found.len() > MAX_INLINE_MODULES;
            for module in found {
                if is_inline_test_module(&module.path, &module.item) {
                    inline
                        .entry(module.path)
                        .or_default()
                        .push(InlineModule { name: module.item.name, lines: module.item.lines });
                }
            }
        }
        if cut {
            left_out.push(LeftOut::InlineModules);
        }
        Ok(TestFiles { whole, inline })
    }

    fn inline_module_at(&self, path: &str, line: u32) -> Option<&InlineModule> {
        self.inline.get(path)?.iter().find(|module| module.lines.contains(&line))
    }

    fn holds_tests_at(&self, path: &str, line: u32) -> bool {
        self.whole.contains(path) || self.inline_module_at(path, line).is_some()
    }

    /// Whether the change touched the tests in the file at `path`: the file, when it is a
    /// test file, or else the lines of its inline test modules.
    fn touched(&self, path: &str, diffs: &HashMap<&str, &FileDiff>) -> bool {
        let Some(diff) = diffs.get(path) else { return false };
        if self.whole.contains(path) {
            return !diff.hunks.is_empty();
        }
        self.inline
            .get(path)
            .is_some_and(|modules| modules.iter().any(|module| changes_lines(diff, &module.lines)))
    }

    /// The imports of every test file, those of inline test modules included.
    fn imports(&self, store: &Store, head: &IndexedTree) -> Result<Vec<TestImport>, IndexError> {
        let mut imports = Vec::new();
        for path in &self.whole {
            imports.extend(head.imports_of(store, path)?.into_iter().map(|import| TestImport {
                importer: path.clone(),
                inline_module: None,
                module: import.module,
            }));
        }
        for path in self.inline.keys() {
            for import in head.imports_of(store, path)? {
                if let Some(module) = self.inline_module_at(path, import.line) {
                    imports.push(TestImport {
                        importer: path.clone(),
                        inline_module: Some(module.name.clone()),
                        module: import.module,
                    });
                }
            }
        }
        Ok(imports)
    }
}

/// Whether `diff` adds or removes a line within `lines` of the new side. A removed line
/// sits before the next line the new side keeps.
fn changes_lines(diff: &FileDiff, lines: &RangeInclusive<u32>) -> bool {
    diff.hunks.iter().any(|hunk| {
        let mut next_new = hunk.new_start;
        hunk.lines.iter().any(|line| match (line.kind, line.new_no) {
            (LineKind::Removed, _) => *lines.start() < next_new && next_new <= *lines.end(),
            (kind, Some(new_no)) => {
                next_new = new_no + 1;
                kind == LineKind::Added && lines.contains(&new_no)
            }
            (_, None) => false,
        })
    })
}

/// Why a test file covers a changed file, strongest first.
#[derive(Debug, PartialEq, Eq)]
enum Evidence<'n> {
    /// Its tests reference these changed names, on these lines.
    References {
        names: Vec<&'n str>,
        lines: BTreeSet<u32>,
    },
    Named,
    Imports,
    Inline,
}

impl Evidence<'_> {
    fn strength(&self) -> (u8, Reverse<usize>) {
        match self {
            Evidence::References { names, .. } => (0, Reverse(names.len())),
            Evidence::Named => (1, Reverse(0)),
            Evidence::Imports => (2, Reverse(0)),
            Evidence::Inline => (3, Reverse(0)),
        }
    }
}

/// The test files covering `file`, each with its strongest evidence, strongest first.
fn covering<'f>(
    store: &Store,
    head: &IndexedTree,
    tests: &TestFiles,
    imports: &[TestImport],
    file: &ChangedFile<'f>,
    left_out: &mut Vec<LeftOut>,
) -> Result<Vec<(String, Evidence<'f>)>, IndexError> {
    let target = file.diff.path();
    let mut found: BTreeMap<String, Evidence<'f>> = BTreeMap::new();

    let mut seen = HashSet::new();
    let mut names: Vec<&'f str> =
        file.symbols.iter().copied().filter(|name| seen.insert(*name)).collect();
    if names.len() > MAX_NAMES_PER_FILE {
        let count = names.len() - MAX_NAMES_PER_FILE;
        left_out.push(LeftOut::Names { path: target.to_owned(), count });
        names.truncate(MAX_NAMES_PER_FILE);
    }
    for name in names {
        let references = head.references_to(store, name, REFERENCE_POOL + 1)?;
        if references.len() > REFERENCE_POOL {
            left_out.push(LeftOut::References { path: target.to_owned(), name: name.to_owned() });
        }
        for reference in references {
            if !tests.holds_tests_at(&reference.path, reference.item.line) {
                continue;
            }
            let evidence = found.entry(reference.path).or_insert_with(|| Evidence::References {
                names: Vec::new(),
                lines: BTreeSet::new(),
            });
            if let Evidence::References { names, lines } = evidence {
                if names.last() != Some(&name) {
                    names.push(name);
                }
                lines.insert(reference.item.line);
            }
        }
    }
    for path in &tests.whole {
        if test_paths::is_named_after(path, target) {
            found.entry(path.clone()).or_insert(Evidence::Named);
        }
    }
    for import in imports {
        if import.importer != target && imports_file(import, target) {
            found.entry(import.importer.clone()).or_insert(Evidence::Imports);
        }
    }
    if tests.inline.contains_key(target) {
        found.entry(target.to_owned()).or_insert(Evidence::Inline);
    }

    let mut found: Vec<(String, Evidence<'f>)> = found.into_iter().collect();
    found.sort_by(|(a_path, a), (b_path, b)| (a.strength(), a_path).cmp(&(b.strength(), b_path)));
    Ok(found)
}

fn item(
    store: &Store,
    head: &IndexedTree,
    tests: &TestFiles,
    diffs: &HashMap<&str, &FileDiff>,
    target: &str,
    found: &[(String, Evidence<'_>)],
) -> Result<Item, IndexError> {
    let shown_target = escape_path(target);
    let mut lines =
        vec![format!("Test files that may cover {shown_target}, strongest evidence first:")];
    for (path, evidence) in found.iter().take(TEST_FILES_PER_ITEM) {
        let why = match evidence {
            Evidence::References { names, .. } => format!(
                "references {}",
                names.iter().map(|name| escape_for_prompt(name)).collect::<Vec<_>>().join(", ")
            ),
            Evidence::Named => "named like it".to_owned(),
            Evidence::Imports => "imports it".to_owned(),
            Evidence::Inline => "has its own inline tests".to_owned(),
        };
        let touched =
            if tests.touched(path, diffs) { "touched by this change" } else { "not touched" };
        lines.push(format!("{}: {why}; {touched}", escape_path(path)));
        if let Evidence::References { lines: reference_lines, .. } = evidence {
            let (names, more) = test_names(store, head, path, reference_lines)?;
            if !names.is_empty() {
                let more = if more > 0 { format!(" ({more} more)") } else { String::new() };
                lines.push(format!("  in: {}{more}", names.join(", ")));
            }
        }
    }
    if found.len() > TEST_FILES_PER_ITEM {
        lines.push(format!("({} more test files not shown)", found.len() - TEST_FILES_PER_ITEM));
    }
    if !found.iter().any(|(path, _)| tests.touched(path, diffs)) {
        lines.push("This change touched none of these tests.".to_owned());
    }
    Ok(Item::new(
        Source::Tests,
        format!("Tests of {shown_target}"),
        vec![target.to_owned()],
        lines.join("\n"),
    ))
}

/// The first 5 names, escaped, of the innermost functions holding `lines` of the file at
/// `path`, each once in line order, and how many more there are.
fn test_names(
    store: &Store,
    head: &IndexedTree,
    path: &str,
    lines: &BTreeSet<u32>,
) -> Result<(Vec<String>, usize), IndexError> {
    let (Some(&first), Some(&last)) = (lines.first(), lines.last()) else {
        return Ok((Vec::new(), 0));
    };
    let definitions = head.definitions_in(store, path, first..=last)?;
    let mut names: Vec<&str> = Vec::new();
    for line in lines {
        let innermost = definitions.iter().rfind(|definition| {
            matches!(definition.kind, DefinitionKind::Function | DefinitionKind::Method)
                && definition.lines.contains(line)
        });
        if let Some(definition) = innermost
            && !names.contains(&definition.name.as_str())
        {
            names.push(&definition.name);
        }
    }
    let more = names.len().saturating_sub(TEST_NAMES_PER_FILE);
    Ok((
        names
            .iter()
            .take(TEST_NAMES_PER_FILE)
            .map(|name| escape_for_prompt(name).into_owned())
            .collect(),
        more,
    ))
}

/// Whether `import` names the module of the file at `target`, in the same language.
fn imports_file(import: &TestImport, target: &str) -> bool {
    let family = test_paths::family_of(target);
    if family != test_paths::family_of(&import.importer) {
        return false;
    }
    match family {
        Some(Family::Python) => python_imports(&import.importer, &import.module, target),
        Some(Family::Script) => script_imports(&import.importer, &import.module, target),
        Some(Family::Go) => go_imports(&import.module, target),
        Some(Family::Rust) => {
            rust_imports(&import.importer, import.inline_module.as_deref(), &import.module, target)
        }
        Some(Family::Ruby) | None => false,
    }
}

fn folders(path: &str) -> Vec<&str> {
    path.rsplit_once('/').map_or_else(Vec::new, |(folder, _)| folder.split('/').collect())
}

/// The dotted path of a Python file, as segments: `a/b.py` is `a.b`, `a/__init__.py` is `a`.
fn python_module(path: &str) -> Option<Vec<&str>> {
    let mut segments: Vec<&str> = path.strip_suffix(".py")?.split('/').collect();
    if segments.last() == Some(&"__init__") {
        segments.pop();
    }
    (!segments.is_empty()).then_some(segments)
}

/// Python records `from a.b import c` as `a.b.c`, so the module is the import or the import
/// without its last name. An absolute import names a file whose dotted path ends with it,
/// whatever folder the package root is; a relative one is resolved from the importer's
/// folder.
fn python_imports(importer: &str, module: &str, target: &str) -> bool {
    let Some(target) = python_module(target) else { return false };
    let names = module.trim_start_matches('.');
    let dots = module.len() - names.len();
    let mut module_path: Vec<&str> = Vec::new();
    if dots > 0 {
        module_path = folders(importer);
        for _ in 1..dots {
            if module_path.pop().is_none() {
                return false;
            }
        }
    }
    module_path.extend(names.split('.').filter(|name| !name.is_empty()));
    let without_last = &module_path[..module_path.len().saturating_sub(1)];
    [&module_path[..], without_last]
        .into_iter()
        .filter(|module| !module.is_empty())
        .any(|module| if dots > 0 { target == module } else { target.ends_with(module) })
}

/// `path` without a JavaScript or TypeScript extension.
fn without_script_extension(path: &str) -> &str {
    match path.rsplit_once('.') {
        Some((stem, _)) if test_paths::family_of(path) == Some(Family::Script) => stem,
        _ => path,
    }
}

/// A relative specifier resolved from the importer's folder names the file with or without
/// its extension, under another script extension as `./refund.js` names `refund.ts`, or as
/// a folder whose `index` it is.
fn script_imports(importer: &str, specifier: &str, target: &str) -> bool {
    if !(specifier.starts_with("./") || specifier.starts_with("../")) {
        return false;
    }
    let mut resolved = folders(importer);
    for part in specifier.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                if resolved.pop().is_none() {
                    return false;
                }
            }
            part => resolved.push(part),
        }
    }
    let resolved = resolved.join("/");
    let target = without_script_extension(target);
    without_script_extension(&resolved) == target
        || target.strip_suffix("/index") == Some(resolved.as_str())
}

/// A Go import path names every file of the package whose folder it ends with.
fn go_imports(import_path: &str, target: &str) -> bool {
    let Some((folder, _)) = target.rsplit_once('/') else { return false };
    import_path == folder
        || import_path.strip_suffix(folder).is_some_and(|start| start.ends_with('/'))
}

/// The folder of a Rust file's crate, up to its last `src` folder, and the file's module
/// path within the crate: `c/src/a/b.rs` and `c/src/a/b/mod.rs` are `a::b` in `c/src`.
fn rust_module(path: &str) -> Option<(&str, Vec<&str>)> {
    let segments: Vec<&str> = path.strip_suffix(".rs")?.split('/').collect();
    let src = segments[..segments.len() - 1].iter().rposition(|segment| *segment == "src")?;
    let root_len = segments[..=src].iter().map(|segment| segment.len() + 1).sum::<usize>() - 1;
    let mut module = segments[src + 1..].to_vec();
    match module.as_slice() {
        ["lib" | "main"] => module.clear(),
        [.., "mod"] => {
            module.pop();
        }
        _ => {}
    }
    Some((&path[..root_len], module))
}

/// A `crate::` path, or a `super::` path resolved from the importer's module, inside its
/// inline test module if the import is there, names the file's module or something in it.
fn rust_imports(importer: &str, inline_module: Option<&str>, path: &str, target: &str) -> bool {
    let Some((crate_root, target_module)) = rust_module(target) else { return false };
    let Some((importer_root, mut module)) = rust_module(importer) else { return false };
    if target_module.is_empty() || importer_root != crate_root {
        return false;
    }
    module.extend(inline_module);
    let mut segments = path.split("::").peekable();
    let resolved: Vec<&str> = match segments.next() {
        Some("crate") => segments.collect(),
        Some("super") => {
            if module.pop().is_none() {
                return false;
            }
            while segments.next_if_eq(&"super").is_some() {
                if module.pop().is_none() {
                    return false;
                }
            }
            module.extend(segments);
            module
        }
        _ => return false,
    };
    resolved.starts_with(&target_module)
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::Path;
    use std::process::Command;

    use tempfile::TempDir;

    use super::*;
    use crate::diff;
    use crate::git::{CommitId, Repo};
    use crate::index;
    use crate::time::Timestamp;

    const T0: Timestamp = Timestamp::from_millis(1_700_000_000_000);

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

    fn commit(dir: &Path, files: &[(&str, &str)]) -> String {
        for (path, contents) in files {
            let path = dir.join(path);
            fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
            fs::write(path, contents).expect("write file");
        }
        run_git(dir, &["add", "-A"]);
        run_git(dir, &["commit", "-q", "-m", "Commit"]);
        run_git(dir, &["rev-parse", "HEAD"])
    }

    /// Commits `before`, then `after` on top, and gathers the tests of the second commit,
    /// given the names of the symbols it changes in each file.
    fn gathered(
        before: &[(&str, &str)],
        after: &[(&str, &str)],
        symbols: &[(&str, &[&str])],
    ) -> TestsContext {
        let dir = TempDir::new().expect("temp dir");
        run_git(dir.path(), &["init", "-q", "-b", "main"]);
        commit(dir.path(), before);
        let head = commit(dir.path(), after);
        let repo = Repo::discover(dir.path()).expect("discover");
        let head_id: CommitId = head.parse().expect("commit id");
        let diffs = crate::context::changed_files(&repo, &crate::queue::Target::Commit(head_id))
            .expect("changed files")
            .reviewed;
        let mut store = Store::open_in_memory().expect("store");
        let indexed = index::update(&mut store, &repo, &head, T0).expect("index");
        let files: Vec<ChangedFile<'_>> = diffs
            .iter()
            .map(|diff| ChangedFile {
                diff,
                symbols: symbols
                    .iter()
                    .find(|(path, _)| *path == diff.path())
                    .map_or_else(Vec::new, |(_, names)| names.to_vec()),
            })
            .collect();
        gather(&store, &Request { head: &indexed, files: &files }).expect("gather")
    }

    fn shown(context: &TestsContext) -> Vec<(&str, &str)> {
        context.items.iter().map(|item| (item.title(), item.text())).collect()
    }

    const REFUND: &str = "\
pub fn refund(amount: u32) -> u32 {
    amount
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn refunds_in_full() {
        let refunded = refund(3);
        assert_eq!(refunded, 3);
    }
}
";

    const REFUND_CHANGED: &str = "\
pub fn refund(amount: u32) -> u32 {
    amount + 0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn refunds_in_full() {
        let refunded = refund(3);
        assert_eq!(refunded, 3);
    }
}
";

    const API: &str = "\
pub fn api() -> u32 {
    crate::refund::refund(1)
}

#[cfg(test)]
mod tests {
    #[test]
    fn api_refunds() {
        crate::refund::refund(2);
    }
}
";

    const LEDGER_TESTS: &str = "\
use crate::refund::*;

#[test]
fn ledger_balances() {}
";

    const SMOKE: &str = "\
#[test]
fn smoke() {}
";

    #[test]
    fn each_rule_matches_and_a_file_is_listed_once_for_its_strongest_evidence() {
        let before = [
            ("src/refund.rs", REFUND),
            ("src/api.rs", API),
            ("src/ledger/tests.rs", LEDGER_TESTS),
            ("tests/refund.rs", SMOKE),
            ("src/other.rs", "pub fn other() {}\n"),
        ];
        let context = gathered(
            &before,
            &[("src/refund.rs", REFUND_CHANGED)],
            &[("src/refund.rs", &["refund"])],
        );

        assert_eq!(
            shown(&context),
            [(
                "Tests of src/refund.rs",
                "\
Test files that may cover src/refund.rs, strongest evidence first:
src/api.rs: references refund; not touched
  in: api_refunds
src/refund.rs: references refund; not touched
  in: refunds_in_full
tests/refund.rs: named like it; not touched
src/ledger/tests.rs: imports it; not touched
This change touched none of these tests."
            )]
        );
        assert!(context.left_out.is_empty());
    }

    #[test]
    fn a_file_with_inline_tests_that_reference_nothing_changed_is_still_its_own_test() {
        let before = [(
            "src/fee.rs",
            "pub fn fee() {}\n\n#[cfg(test)]\nmod tests {\n    #[test]\n    fn free() {}\n}\n",
        )];
        let after = [(
            "src/fee.rs",
            "pub fn fee() { }\n\n#[cfg(test)]\nmod tests {\n    #[test]\n    fn free() {}\n}\n",
        )];

        let context = gathered(&before, &after, &[("src/fee.rs", &["fee"])]);

        assert_eq!(
            shown(&context),
            [(
                "Tests of src/fee.rs",
                "\
Test files that may cover src/fee.rs, strongest evidence first:
src/fee.rs: has its own inline tests; not touched
This change touched none of these tests."
            )]
        );
    }

    #[test]
    fn tests_are_touched_when_the_change_edits_their_file_or_its_inline_test_module() {
        let before = [("src/refund.rs", REFUND), ("tests/refund.rs", SMOKE)];
        let refund_and_its_tests = REFUND_CHANGED.replace("refund(3)", "refund(4)");
        let after = [
            ("src/refund.rs", refund_and_its_tests.as_str()),
            ("tests/refund.rs", "#[test]\nfn smoke() { assert!(true); }\n"),
        ];

        let context = gathered(&before, &after, &[("src/refund.rs", &["refund"])]);

        assert_eq!(
            shown(&context),
            [(
                "Tests of src/refund.rs",
                "\
Test files that may cover src/refund.rs, strongest evidence first:
src/refund.rs: references refund; touched by this change
  in: refunds_in_full
tests/refund.rs: named like it; touched by this change"
            )]
        );
    }

    #[test]
    fn files_referencing_more_changed_names_come_first() {
        let before = [
            ("src/pay.rs", "pub fn refund() {}\npub fn fee() {}\n"),
            ("tests/a.rs", "#[test]\nfn only_refund() { refund(); }\n"),
            ("tests/b.rs", "#[test]\nfn both() { refund(); fee(); }\n"),
        ];
        let after = [("src/pay.rs", "pub fn refund() { }\npub fn fee() { }\n")];

        let context = gathered(&before, &after, &[("src/pay.rs", &["refund", "fee", "refund"])]);

        assert_eq!(
            shown(&context),
            [(
                "Tests of src/pay.rs",
                "\
Test files that may cover src/pay.rs, strongest evidence first:
tests/b.rs: references refund, fee; not touched
  in: both
tests/a.rs: references refund; not touched
  in: only_refund
This change touched none of these tests."
            )]
        );
    }

    #[test]
    fn an_item_lists_at_most_8_test_files_and_5_test_names_each() {
        let many_tests: String = (0..7)
            .map(|i| format!("#[test]\nfn case_{i}() {{ refund(); }}\n"))
            .collect::<Vec<_>>()
            .concat();
        let one_test = "#[test]\nfn case() { refund(); }\n";
        let mut before =
            vec![("src/pay.rs", "pub fn refund() {}\n"), ("tests/a.rs", many_tests.as_str())];
        let others: Vec<String> = (0..9).map(|i| format!("tests/t{i}.rs")).collect();
        before.extend(others.iter().map(|path| (path.as_str(), one_test)));

        let context = gathered(
            &before,
            &[("src/pay.rs", "pub fn refund() { }\n")],
            &[("src/pay.rs", &["refund"])],
        );

        assert_eq!(
            shown(&context),
            [(
                "Tests of src/pay.rs",
                "\
Test files that may cover src/pay.rs, strongest evidence first:
tests/a.rs: references refund; not touched
  in: case_0, case_1, case_2, case_3, case_4 (2 more)
tests/t0.rs: references refund; not touched
  in: case
tests/t1.rs: references refund; not touched
  in: case
tests/t2.rs: references refund; not touched
  in: case
tests/t3.rs: references refund; not touched
  in: case
tests/t4.rs: references refund; not touched
  in: case
tests/t5.rs: references refund; not touched
  in: case
tests/t6.rs: references refund; not touched
  in: case
(2 more test files not shown)
This change touched none of these tests."
            )]
        );
    }

    #[test]
    fn a_change_to_test_files_only_has_no_item() {
        let before = [("src/refund.rs", REFUND), ("tests/refund.rs", SMOKE)];
        let after = [("tests/refund.rs", "#[test]\nfn smoke() { super::refund(1); }\n")];

        let context = gathered(&before, &after, &[("tests/refund.rs", &["smoke"])]);

        assert_eq!(shown(&context), []);
    }

    #[test]
    fn python_tests_match_by_reference_name_and_import_but_conftest_covers_nothing() {
        let before = [
            ("payments/refund.py", "def refund(amount):\n    return amount\n"),
            ("tests/test_refund.py", "def test_smoke():\n    pass\n"),
            (
                "tests/test_api.py",
                "from payments.refund import refund\n\ndef test_api():\n    pass\n",
            ),
            (
                "tests/test_ledger.py",
                "import payments.refund\n\nclass TestLedger:\n    def test_refunds(self):\n        payments.refund.refund(1)\n",
            ),
            ("tests/conftest.py", "def fixture():\n    return refund(1)\n"),
        ];
        let after = [("payments/refund.py", "def refund(amount):\n    return amount + 0\n")];

        let context = gathered(&before, &after, &[("payments/refund.py", &["refund"])]);

        assert_eq!(
            shown(&context),
            [(
                "Tests of payments/refund.py",
                "\
Test files that may cover payments/refund.py, strongest evidence first:
tests/test_ledger.py: references refund; not touched
  in: test_refunds
tests/test_refund.py: named like it; not touched
tests/test_api.py: imports it; not touched
This change touched none of these tests."
            )]
        );
    }

    #[test]
    fn python_imports_name_a_module_by_its_dotted_path() {
        let target = "src/payments/refund.py";
        let matches = [
            ("tests/test_a.py", "payments.refund"),
            ("tests/test_a.py", "payments.refund.refund"),
            ("tests/test_a.py", "src.payments.refund"),
            ("src/payments/tests/test_a.py", "..refund"),
            ("src/payments/tests/test_a.py", "..refund.refund"),
            ("src/payments/test_a.py", ".refund"),
        ];
        let misses = [
            ("tests/test_a.py", "payments"),
            ("tests/test_a.py", "billing.refund"),
            ("tests/test_a.py", "payments.refund_v2"),
            ("tests/test_a.py", ".refund"),
            ("test_a.py", "...refund"),
        ];

        assert!(matches.iter().all(|(importer, module)| python_imports(importer, module, target)));
        assert!(!misses.iter().any(|(importer, module)| python_imports(importer, module, target)));
        assert!(python_imports("tests/test_a.py", "payments.refund", "payments/__init__.py"));
    }

    #[test]
    fn script_imports_resolve_a_relative_specifier_to_the_file() {
        let matches = [
            ("web/refund.test.ts", "./refund", "web/refund.ts"),
            ("web/refund.test.ts", "./refund.js", "web/refund.ts"),
            ("web/refund.test.ts", "./refund.ts", "web/refund.ts"),
            ("web/__tests__/a.test.tsx", "../refund", "web/refund.tsx"),
            ("web/__tests__/a.test.js", "../lib", "web/lib/index.js"),
            ("web/__tests__/a.test.js", "../lib/", "web/lib/index.ts"),
        ];
        let misses = [
            ("web/refund.test.ts", "refund", "web/refund.ts"),
            ("web/refund.test.ts", "@shop/refund", "web/refund.ts"),
            ("web/refund.test.ts", "./refund.css", "web/refund.ts"),
            ("web/refund.test.ts", "./refunds", "web/refund.ts"),
            ("web/refund.test.ts", "../../../refund", "web/refund.ts"),
        ];

        assert!(
            matches.iter().all(|(importer, specifier, target)| {
                script_imports(importer, specifier, target)
            })
        );
        assert!(
            !misses.iter().any(|(importer, specifier, target)| {
                script_imports(importer, specifier, target)
            })
        );
    }

    #[test]
    fn go_imports_name_the_package_by_a_path_ending_with_its_folder() {
        assert!(go_imports("example.com/shop/pkg/pay", "pkg/pay/refund.go"));
        assert!(go_imports("pkg/pay", "pkg/pay/refund.go"));
        assert!(!go_imports("example.com/shop/pkg/xpay", "pkg/pay/refund.go"));
        assert!(!go_imports("example.com/shop/pkg/pay/v2", "pkg/pay/refund.go"));
        assert!(!go_imports("example.com/shop", "refund.go"));
    }

    #[test]
    fn rust_imports_name_a_module_by_a_crate_or_super_path_in_the_same_crate() {
        let target = "crates/shop/src/payments/refund.rs";
        let matches = [
            ("crates/shop/src/api.rs", Some("tests"), "crate::payments::refund::refund"),
            ("crates/shop/src/payments/refund/tests.rs", None, "super::*"),
            ("crates/shop/src/payments/tests.rs", None, "super::refund::Refund"),
            ("crates/shop/src/payments/ledger.rs", Some("tests"), "super::super::refund"),
            ("crates/shop/src/payments/mod.rs", Some("tests"), "super::refund::*"),
        ];
        let misses = [
            ("crates/shop/src/api.rs", Some("tests"), "crate::payments"),
            ("crates/shop/src/api.rs", Some("tests"), "crate::payments::refunds"),
            ("crates/shop/src/api.rs", Some("tests"), "shop::payments::refund"),
            ("crates/other/src/api.rs", Some("tests"), "crate::payments::refund"),
            ("crates/shop/tests/refund.rs", None, "crate::payments::refund"),
            ("crates/shop/src/lib.rs", None, "super::payments::refund"),
        ];

        assert!(
            matches
                .iter()
                .all(|(importer, inline, path)| { rust_imports(importer, *inline, path, target) })
        );
        assert!(
            !misses
                .iter()
                .any(|(importer, inline, path)| { rust_imports(importer, *inline, path, target) })
        );
        assert!(!rust_imports(
            "crates/shop/src/api.rs",
            Some("tests"),
            "crate::x",
            "crates/shop/src/lib.rs"
        ));
    }

    #[test]
    fn a_removed_line_counts_where_it_sat_on_the_new_side() {
        let diffs = diff::parse(
            "\
diff --git a/src/a.rs b/src/a.rs
--- a/src/a.rs
+++ b/src/a.rs
@@ -1,5 +1,4 @@
 one
-two
 three
 four
 five
",
        )
        .expect("parse");

        assert!(changes_lines(&diffs[0], &(1..=2)));
        assert!(!changes_lines(&diffs[0], &(2..=4)));
        assert!(!changes_lines(&diffs[0], &(0..=1)));
    }
}
