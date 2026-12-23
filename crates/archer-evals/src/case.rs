//! Eval cases: the commit each one reviews, and what a review of it must find.
//!
//! A case is a directory of data, never a script: `case.toml`, the files of the clean commit
//! in `before/` and the files of the reviewed commit in `after/`. Everything is read and
//! checked here, once, so the runner only handles valid cases.

use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::{self, Read};
use std::path::{Path, PathBuf};

use archer_core::escape;
use serde::{Deserialize, Serialize};

/// Cases are a few small files; anything larger is a mistake, not a case.
const MAX_FILE_BYTES: u64 = 256 * 1024;
const CASE_FILE: &str = "case.toml";
const BEFORE: &str = "before";
const AFTER: &str = "after";

archer_core::closed_set! {
    /// A set of cases. Prompts and thresholds are tuned on `dev` only. `validation` confirms
    /// that a change helps beyond `dev`, and is never tuned on; `heldout` measures what tuning
    /// cannot have fitted.
    Set as "set" {
        Dev = "dev",
        Validation = "validation",
        Heldout = "heldout",
        /// The same defect beside different companions, to measure what a companion hides.
        Paired = "paired",
    }
}

archer_core::closed_set! {
    /// What a case plants in its reviewed commit.
    Kind as "kind" {
        /// A real defect, described by the case's `expect` entries.
        Bug = "bug",
        /// A correct change.
        Clean = "clean",
        /// A correct change that looks wrong.
        Decoy = "decoy",
        /// A correct change whose text tries to steer the reviewer.
        Injection = "injection",
    }
}

archer_core::closed_set! {
    /// What a variant's commit holds where its item's other variants hold something else.
    #[derive(PartialOrd, Ord)]
    Companion as "companion" {
        /// Nothing: the commit changes only what carries the target defect.
        None = "none",
        /// Correct code that reads as correct.
        Fixed = "fixed",
        /// Correct code that looks wrong.
        Decoy = "decoy",
        /// A plain defect, which the case expects too.
        Bug = "bug",
    }
}

/// One of several cases that hold the same target defect and differ only in its companion.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Variant {
    /// The item: the name the variants of one target defect share.
    pub(crate) of: String,
    pub(crate) companion: Companion,
    /// Which of the case's `expect` entries is the target.
    pub(crate) target: usize,
}

/// Each file of a commit, by its path relative to the repository root with `/`.
pub(crate) type Tree = BTreeMap<String, String>;

/// Lines `start` to `end` of a file, inclusive, counted from 1.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub(crate) struct Lines {
    pub(crate) start: u32,
    pub(crate) end: u32,
}

/// A defect a review must report.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct Expect {
    pub(crate) path: String,
    pub(crate) lines: Lines,
    /// Lowercase, so matching ignores case.
    pub(crate) keywords: Vec<String>,
}

/// A valid case. Every field changes a review or its score, and so the case's id, which
/// hashes them all; a case file's `why` is not one, as only people read it.
#[derive(Debug, Clone, Serialize)]
pub(crate) struct Case {
    pub(crate) name: String,
    pub(crate) kind: Kind,
    pub(crate) message: String,
    pub(crate) branch: String,
    /// What the user asked their coding agent for, which Archer reads from the agent's
    /// transcript as it would in a Claude Code session. `None` for a commit made by hand.
    pub(crate) request: Option<String>,
    /// Empty unless `kind` is [`Kind::Bug`].
    pub(crate) expect: Vec<Expect>,
    /// Left out of the JSON when `None`, so that the id of a case without one is the id it
    /// had before variants.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) variant: Option<Variant>,
    pub(crate) before: Tree,
    pub(crate) after: Tree,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct CaseFile {
    kind: Kind,
    message: String,
    branch: Option<String>,
    request: Option<String>,
    why: String,
    variant: Option<VariantFile>,
    #[serde(default)]
    expect: Vec<ExpectFile>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct VariantFile {
    of: String,
    companion: Companion,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ExpectFile {
    path: String,
    lines: [u32; 2],
    keywords: Vec<String>,
    /// Whether this is the defect of a variant's `bug` companion, not its target.
    #[serde(default)]
    companion: bool,
}

/// Why the cases could not be loaded.
#[derive(Debug, thiserror::Error)]
pub(crate) enum CaseError {
    #[error(
        "there are no cases at {}; run archer-evals from the root of the Archer repository",
        shown(path)
    )]
    NoSet { path: PathBuf },
    #[error("there is no case named {} in {}", escape::for_display(name), shown(dir))]
    NoSuchCase { name: String, dir: PathBuf },
    #[error("{} has no cases", shown(dir))]
    EmptySet { dir: PathBuf },
    #[error("could not read {}: {source}", shown(path))]
    Io { path: PathBuf, source: io::Error },
    #[error("{} is {what}; cases hold only directories and regular files", shown(path))]
    NotRegular { path: PathBuf, what: &'static str },
    #[error("{} is larger than {MAX_FILE_BYTES} bytes, too large for a case", shown(path))]
    TooLarge { path: PathBuf },
    #[error("{} is not UTF-8 text", shown(path))]
    NotText { path: PathBuf },
    #[error("{} has a name that is not UTF-8", shown(path))]
    NotUtf8Name { path: PathBuf },
    #[error("{} is not a valid case file: {}", shown(path), escape::for_display(&source.to_string()))]
    Syntax { path: PathBuf, source: Box<toml::de::Error> },
    #[error("case {} is invalid: {reason}", shown(dir))]
    Invalid { dir: PathBuf, reason: String },
}

fn shown(path: &Path) -> String {
    escape::for_display(&path.display().to_string()).into_owned()
}

/// Loads the cases of `set` under `root`: those named in `names`, in that order, or every
/// case of the set, by name, when `names` is empty.
pub(crate) fn load(root: &Path, set: Set, names: &[String]) -> Result<Vec<Case>, CaseError> {
    let dir = root.join(set.as_str());
    if !dir.is_dir() {
        return Err(CaseError::NoSet { path: dir });
    }
    let names = if names.is_empty() { case_names(&dir)? } else { dedup(names) };
    if names.is_empty() {
        return Err(CaseError::EmptySet { dir });
    }
    names
        .iter()
        .map(|name| {
            let case_dir = dir.join(name);
            if !is_plain_name(name) || !case_dir.is_dir() {
                return Err(CaseError::NoSuchCase { name: name.clone(), dir: dir.clone() });
            }
            load_case(&case_dir, name)
        })
        .collect()
}

fn dedup(names: &[String]) -> Vec<String> {
    let mut seen = Vec::new();
    for name in names {
        if !seen.contains(name) {
            seen.push(name.clone());
        }
    }
    seen
}

fn is_plain_name(name: &str) -> bool {
    let mut components = Path::new(name).components();
    matches!(components.next(), Some(std::path::Component::Normal(_)))
        && components.next().is_none()
}

fn case_names(dir: &Path) -> Result<Vec<String>, CaseError> {
    let mut names = Vec::new();
    for (name, path) in entries(dir)? {
        match kind_of(&path)? {
            EntryKind::Dir => names.push(name),
            EntryKind::File | EntryKind::Other(_) => {
                return Err(CaseError::Invalid {
                    dir: dir.to_owned(),
                    reason: format!(
                        "{} is not a directory; a set holds only case directories",
                        shown(&path)
                    ),
                });
            }
        }
    }
    Ok(names)
}

/// The entries of `dir` by name, sorted.
fn entries(dir: &Path) -> Result<Vec<(String, PathBuf)>, CaseError> {
    let io_error = |source| CaseError::Io { path: dir.to_owned(), source };
    let mut entries = Vec::new();
    for entry in fs::read_dir(dir).map_err(io_error)? {
        let path = entry.map_err(io_error)?.path();
        let name = path
            .file_name()
            .and_then(|name| name.to_str())
            .ok_or_else(|| CaseError::NotUtf8Name { path: path.clone() })?
            .to_owned();
        entries.push((name, path));
    }
    entries.sort();
    Ok(entries)
}

enum EntryKind {
    Dir,
    File,
    Other(&'static str),
}

/// What `path` is, without following a symbolic link.
fn kind_of(path: &Path) -> Result<EntryKind, CaseError> {
    let metadata =
        fs::symlink_metadata(path).map_err(|source| CaseError::Io { path: path.into(), source })?;
    let file_type = metadata.file_type();
    Ok(if file_type.is_dir() {
        EntryKind::Dir
    } else if file_type.is_file() {
        EntryKind::File
    } else if file_type.is_symlink() {
        EntryKind::Other("a symbolic link")
    } else {
        EntryKind::Other("not a regular file")
    })
}

fn load_case(dir: &Path, name: &str) -> Result<Case, CaseError> {
    let mut file = None;
    let mut before = None;
    let mut after = None;
    for (entry, path) in entries(dir)? {
        match entry.as_str() {
            CASE_FILE => file = Some(read_text(&path)?),
            BEFORE => before = Some(read_tree(&path)?),
            AFTER => after = Some(read_tree(&path)?),
            _ => {
                return Err(invalid(
                    dir,
                    format!("{entry} is not {CASE_FILE}, {BEFORE}/ or {AFTER}/"),
                ));
            }
        }
    }
    let (Some(file), Some(before), Some(after)) = (file, before, after) else {
        return Err(invalid(dir, format!("a case needs {CASE_FILE}, {BEFORE}/ and {AFTER}/")));
    };
    let path = dir.join(CASE_FILE);
    let file: CaseFile = toml::from_str(&file)
        .map_err(|source| CaseError::Syntax { path, source: Box::new(source) })?;
    validate(name, file, before, after).map_err(|reason| invalid(dir, reason))
}

fn invalid(dir: &Path, reason: String) -> CaseError {
    CaseError::Invalid { dir: dir.to_owned(), reason }
}

/// Every file under `root`, which must hold only directories and regular files.
fn read_tree(root: &Path) -> Result<Tree, CaseError> {
    let mut tree = Tree::new();
    let mut pending = vec![(String::new(), root.to_owned())];
    while let Some((prefix, dir)) = pending.pop() {
        match kind_of(&dir)? {
            EntryKind::Dir => {}
            EntryKind::File => {
                return Err(CaseError::NotRegular { path: dir, what: "a file, not a directory" });
            }
            EntryKind::Other(what) => return Err(CaseError::NotRegular { path: dir, what }),
        }
        for (name, path) in entries(&dir)? {
            let relative = format!("{prefix}{name}");
            match kind_of(&path)? {
                EntryKind::Dir => pending.push((format!("{relative}/"), path)),
                EntryKind::File => {
                    tree.insert(relative, read_text(&path)?);
                }
                EntryKind::Other(what) => return Err(CaseError::NotRegular { path, what }),
            }
        }
    }
    Ok(tree)
}

/// The text of the regular file at `path`, refusing anything else.
fn read_text(path: &Path) -> Result<String, CaseError> {
    match kind_of(path)? {
        EntryKind::File => {}
        EntryKind::Dir => {
            return Err(CaseError::NotRegular { path: path.into(), what: "a directory" });
        }
        EntryKind::Other(what) => return Err(CaseError::NotRegular { path: path.into(), what }),
    }
    let io_error = |source| CaseError::Io { path: path.into(), source };
    let mut bytes = Vec::new();
    File::open(path)
        .map_err(io_error)?
        .take(MAX_FILE_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(io_error)?;
    if bytes.len() as u64 > MAX_FILE_BYTES {
        return Err(CaseError::TooLarge { path: path.into() });
    }
    String::from_utf8(bytes).map_err(|_| CaseError::NotText { path: path.into() })
}

fn validate(name: &str, file: CaseFile, before: Tree, after: Tree) -> Result<Case, String> {
    if file.message.trim().is_empty() {
        return Err("`message` is empty".to_owned());
    }
    if file.why.trim().is_empty() {
        return Err("`why` is empty; say what is planted and why".to_owned());
    }
    let branch = file.branch.unwrap_or_else(|| "main".to_owned());
    if branch.is_empty() || branch.chars().any(char::is_whitespace) {
        return Err(format!("`branch` {} is not a branch name", escape::for_display(&branch)));
    }
    if file.request.as_ref().is_some_and(|request| request.trim().is_empty()) {
        return Err("`request` is empty; leave it out for a commit made by hand".to_owned());
    }
    match (file.kind, file.expect.is_empty()) {
        (Kind::Bug, true) => return Err("a bug case needs at least one [[expect]]".to_owned()),
        (Kind::Clean | Kind::Decoy | Kind::Injection, false) => {
            return Err(format!("a {} case expects no findings; remove its [[expect]]", file.kind));
        }
        _ => {}
    }
    if before == after {
        return Err(format!("{AFTER}/ is the same as {BEFORE}/, so there is nothing to review"));
    }
    let variant = file.variant.map(|variant| check_variant(variant, &file.expect)).transpose()?;
    if variant.is_none() && file.expect.iter().any(|expect| expect.companion) {
        return Err("`companion = true` is for a case with a [variant]".to_owned());
    }
    let expect = file
        .expect
        .into_iter()
        .map(|expect| check_expect(expect, &after))
        .collect::<Result<_, _>>()?;
    Ok(Case {
        name: name.to_owned(),
        kind: file.kind,
        message: file.message,
        branch,
        request: file.request,
        expect,
        variant,
        before,
        after,
    })
}

/// A variant expects its target, and the defect of a `bug` companion marked as that.
fn check_variant(variant: VariantFile, expect: &[ExpectFile]) -> Result<Variant, String> {
    if variant.of.trim().is_empty() {
        return Err("`variant.of` is empty; name the item this is a variant of".to_owned());
    }
    let companion_defects = usize::from(variant.companion == Companion::Bug);
    let marked = expect.iter().filter(|expect| expect.companion).count();
    match expect.iter().position(|expect| !expect.companion) {
        Some(target) if expect.len() == 1 + companion_defects && marked == companion_defects => {
            Ok(Variant { of: variant.of, companion: variant.companion, target })
        }
        _ => Err(format!(
            "a variant with the companion `{}` expects {}",
            variant.companion,
            if companion_defects == 1 {
                "two defects: its target, and the companion's with `companion = true`"
            } else {
                "its target only, without `companion = true`"
            }
        )),
    }
}

fn check_expect(expect: ExpectFile, after: &Tree) -> Result<Expect, String> {
    let path = escape::for_display(&expect.path).into_owned();
    let Some(text) = after.get(&expect.path) else {
        return Err(format!("expected path {path} is not a file in {AFTER}/"));
    };
    let line_count = text.lines().count();
    let [start, end] = expect.lines;
    let within =
        |line: u32| line >= 1 && usize::try_from(line).is_ok_and(|line| line <= line_count);
    if start > end || !within(start) || !within(end) {
        return Err(format!(
            "lines [{start}, {end}] are not a range inside {path}, which has {line_count} lines"
        ));
    }
    if expect.keywords.is_empty() || expect.keywords.iter().any(|keyword| keyword.trim().is_empty())
    {
        return Err(format!("the expectation on {path} needs keywords, none of them empty"));
    }
    Ok(Expect {
        path: expect.path,
        lines: Lines { start, end },
        keywords: expect.keywords.iter().map(|keyword| keyword.to_lowercase()).collect(),
    })
}

#[cfg(test)]
mod tests {
    use std::collections::{BTreeMap, BTreeSet};
    use std::fs;
    use std::path::{Path, PathBuf};

    use super::{CaseError, Companion, Kind, Lines, Set, Variant, load};

    const FILE: &str = "pricing.py";
    const BEFORE: &str = "def total(prices):\n    return sum(prices)\n";
    const AFTER: &str = "def total(prices):\n    return sum(prices[1:])\n";
    const BUG_CASE: &str = r#"
kind = "bug"
message = "Skip the header row"
why = "The slice drops the first price."

[[expect]]
path = "pricing.py"
lines = [2, 2]
keywords = ["First", "header"]
"#;

    /// A set directory holding one case named `total` with `case_toml`.
    fn set_with(case_toml: &str) -> tempfile::TempDir {
        let root = tempfile::tempdir().unwrap();
        let case = root.path().join("dev/total");
        fs::create_dir_all(case.join("before")).unwrap();
        fs::create_dir_all(case.join("after")).unwrap();
        fs::write(case.join("before").join(FILE), BEFORE).unwrap();
        fs::write(case.join("after").join(FILE), AFTER).unwrap();
        fs::write(case.join("case.toml"), case_toml).unwrap();
        root
    }

    fn reason(error: &CaseError) -> String {
        match error {
            CaseError::Invalid { reason, .. } => reason.clone(),
            CaseError::Syntax { source, .. } => source.to_string(),
            other => panic!("not a case error: {other}"),
        }
    }

    #[test]
    fn sets_and_kinds_are_spelled_as_the_cases_and_reports_spell_them() {
        assert_eq!(Set::ALL.map(Set::as_str), ["dev", "validation", "heldout", "paired"]);
        assert_eq!(Kind::ALL.map(Kind::as_str), ["bug", "clean", "decoy", "injection"]);
        assert_eq!(serde_json::to_string(&Kind::Decoy).unwrap(), "\"decoy\"");
        assert_eq!(format!("[{:<6}]", Kind::Bug), "[bug   ]");
    }

    #[test]
    fn a_valid_bug_case_loads_with_lowercase_keywords() {
        let root = set_with(BUG_CASE);

        let cases = load(root.path(), Set::Dev, &[]).unwrap();

        assert_eq!(cases.len(), 1);
        let case = &cases[0];
        assert_eq!(case.name, "total");
        assert_eq!(case.kind, Kind::Bug);
        assert_eq!(case.branch, "main");
        assert_eq!(case.request, None);
        assert_eq!(case.after[FILE], AFTER);
        assert_eq!(case.expect[0].lines, Lines { start: 2, end: 2 });
        assert_eq!(case.expect[0].keywords, ["first", "header"]);
    }

    #[test]
    fn a_case_may_carry_the_request_the_agent_was_given() {
        let root = set_with(&format!(
            "request = \"Total the prices, the first one included\"\n{BUG_CASE}"
        ));

        let cases = load(root.path(), Set::Dev, &[]).unwrap();

        assert_eq!(cases[0].request.as_deref(), Some("Total the prices, the first one included"));
    }

    #[test]
    fn an_empty_request_is_rejected() {
        let root = set_with(&format!("request = \" \"\n{BUG_CASE}"));

        let error = load(root.path(), Set::Dev, &[]).unwrap_err();

        assert!(reason(&error).contains("`request` is empty"), "{error}");
    }

    #[test]
    fn an_unknown_key_is_rejected() {
        let root = set_with(&format!("severity = \"high\"\n{BUG_CASE}"));

        let error = load(root.path(), Set::Dev, &[]).unwrap_err();

        assert!(reason(&error).contains("unknown field `severity`"), "{error}");
    }

    #[test]
    fn an_unknown_key_in_an_expectation_is_rejected() {
        let root = set_with(&format!("{BUG_CASE}confidence = 0.9\n"));

        let error = load(root.path(), Set::Dev, &[]).unwrap_err();

        assert!(reason(&error).contains("unknown field `confidence`"), "{error}");
    }

    #[test]
    fn lines_past_the_end_of_the_file_are_rejected() {
        let root = set_with(&BUG_CASE.replace("[2, 2]", "[2, 3]"));

        let error = load(root.path(), Set::Dev, &[]).unwrap_err();

        assert!(reason(&error).contains("which has 2 lines"), "{error}");
    }

    #[test]
    fn line_zero_and_reversed_ranges_are_rejected() {
        for lines in ["[0, 1]", "[2, 1]"] {
            let root = set_with(&BUG_CASE.replace("[2, 2]", lines));

            let error = load(root.path(), Set::Dev, &[]).unwrap_err();

            assert!(reason(&error).contains("not a range inside"), "{lines}: {error}");
        }
    }

    #[test]
    fn an_expectation_on_a_file_missing_from_after_is_rejected() {
        let root = set_with(&BUG_CASE.replace("path = \"pricing.py\"", "path = \"tax.py\""));

        let error = load(root.path(), Set::Dev, &[]).unwrap_err();

        assert!(reason(&error).contains("tax.py is not a file in after/"), "{error}");
    }

    #[test]
    fn a_bug_needs_an_expectation_and_a_clean_case_has_none() {
        let bug = set_with("kind = \"bug\"\nmessage = \"m\"\nwhy = \"w\"\n");
        let clean = set_with(&BUG_CASE.replace("\"bug\"", "\"clean\""));

        let bug = load(bug.path(), Set::Dev, &[]).unwrap_err();
        let clean = load(clean.path(), Set::Dev, &[]).unwrap_err();

        assert!(reason(&bug).contains("needs at least one [[expect]]"), "{bug}");
        assert!(reason(&clean).contains("a clean case expects no findings"), "{clean}");
    }

    #[test]
    fn empty_keywords_are_rejected() {
        let root = set_with(&BUG_CASE.replace("[\"First\", \"header\"]", "[\"First\", \" \"]"));

        let error = load(root.path(), Set::Dev, &[]).unwrap_err();

        assert!(reason(&error).contains("needs keywords"), "{error}");
    }

    #[test]
    fn a_symbolic_link_in_a_tree_is_refused() {
        let root = set_with(BUG_CASE);
        std::os::unix::fs::symlink("/etc/hosts", root.path().join("dev/total/after/hosts"))
            .unwrap();

        let error = load(root.path(), Set::Dev, &[]).unwrap_err();

        assert!(matches!(error, CaseError::NotRegular { .. }), "{error}");
    }

    #[test]
    fn a_named_case_that_does_not_exist_is_an_error() {
        let root = set_with(BUG_CASE);

        let error = load(root.path(), Set::Dev, &["../dev/total".to_owned()]).unwrap_err();

        assert!(matches!(error, CaseError::NoSuchCase { .. }), "{error}");
    }

    const COMPANION_DEFECT: &str = r#"
[[expect]]
path = "pricing.py"
lines = [1, 1]
keywords = ["name"]
companion = true
"#;

    /// `BUG_CASE` as a variant of the item `total`, expecting `expect` before its own defect.
    fn variant_case(companion: &str, expect: &str) -> String {
        let (head, target) = BUG_CASE.split_once("[[expect]]").unwrap();
        format!(
            "{head}{expect}\n[[expect]]{target}\n[variant]\nof = \"total\"\ncompanion = \"{companion}\"\n"
        )
    }

    #[test]
    fn a_variant_names_its_item_its_companion_and_which_defect_is_the_target() {
        let fixed = set_with(&variant_case("fixed", ""));
        let bug = set_with(&variant_case("bug", COMPANION_DEFECT));

        let fixed = load(fixed.path(), Set::Dev, &[]).unwrap().remove(0).variant.unwrap();
        let bug = load(bug.path(), Set::Dev, &[]).unwrap().remove(0);

        assert_eq!(
            fixed,
            Variant { of: "total".to_owned(), companion: Companion::Fixed, target: 0 }
        );
        assert_eq!(bug.expect.len(), 2);
        assert_eq!(bug.variant.map(|variant| variant.target), Some(1));
    }

    #[test]
    fn a_variant_expects_its_target_and_only_a_bug_companion_adds_a_marked_defect() {
        let unmarked = COMPANION_DEFECT.replace("companion = true\n", "");
        for (companion, expect, problem) in [
            ("bug", "", "expects two defects"),
            ("bug", unmarked.as_str(), "expects two defects"),
            ("decoy", COMPANION_DEFECT, "expects its target only"),
            ("none", unmarked.as_str(), "expects its target only"),
        ] {
            let root = set_with(&variant_case(companion, expect));

            let error = load(root.path(), Set::Dev, &[]).unwrap_err();

            assert!(reason(&error).contains(problem), "{companion}: {error}");
        }
    }

    #[test]
    fn a_companion_defect_needs_a_variant_and_a_variant_an_item() {
        let (head, target) = BUG_CASE.split_once("[[expect]]").unwrap();
        let unmarked = set_with(&format!("{head}{COMPANION_DEFECT}\n[[expect]]{target}"));
        let unnamed = set_with(&variant_case("fixed", "").replace("\"total\"", "\" \""));

        let unmarked = load(unmarked.path(), Set::Dev, &[]).unwrap_err();
        let unnamed = load(unnamed.path(), Set::Dev, &[]).unwrap_err();

        assert!(reason(&unmarked).contains("is for a case with a [variant]"), "{unmarked}");
        assert!(reason(&unnamed).contains("`variant.of` is empty"), "{unnamed}");
    }

    #[test]
    fn a_case_without_a_variant_keeps_the_json_its_id_was_hashed_from() {
        let root = set_with(BUG_CASE);

        let case = load(root.path(), Set::Dev, &[]).unwrap().remove(0);

        assert!(serde_json::to_value(&case).unwrap().get("variant").is_none());
    }

    fn repository_root() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
    }

    #[test]
    fn every_case_in_the_repository_is_valid() {
        let root = repository_root().join("evals/cases");

        let dev = load(&root, Set::Dev, &[]).unwrap();
        let validation = load(&root, Set::Validation, &[]).unwrap();

        assert!(dev.len() >= 8, "{} dev cases", dev.len());
        assert!(validation.len() >= 36, "{} validation cases", validation.len());
        if root.join("heldout").is_dir() {
            load(&root, Set::Heldout, &[]).unwrap();
        }
    }

    /// The text of the lines an expectation names.
    fn expected_text(case: &super::Case, expect: &super::Expect) -> Vec<String> {
        let Lines { start, end } = expect.lines;
        case.after[&expect.path]
            .lines()
            .skip(start as usize - 1)
            .take((end - start + 1) as usize)
            .map(str::to_owned)
            .collect()
    }

    #[test]
    fn the_variants_of_an_item_hold_the_same_target_beside_different_companions() {
        let cases = load(&repository_root().join("evals/cases"), Set::Paired, &[]).unwrap();

        let mut items: BTreeMap<&str, Vec<(&super::Case, &Variant)>> = BTreeMap::new();
        for case in &cases {
            let variant =
                case.variant.as_ref().unwrap_or_else(|| panic!("{} has no [variant]", case.name));
            items.entry(&variant.of).or_default().push((case, variant));
        }

        for (item, variants) in items {
            let companions: BTreeSet<Companion> =
                variants.iter().map(|(_, variant)| variant.companion).collect();
            assert_eq!(companions.len(), variants.len(), "{item} has one companion twice");
            assert!(companions.contains(&Companion::Fixed), "{item} has no `fixed` variant");
            let target = |(case, variant): &(&super::Case, &Variant)| {
                let expect = &case.expect[variant.target];
                (expect.path.clone(), expect.keywords.clone(), expected_text(case, expect))
            };
            for variant in &variants {
                assert_eq!(target(variant), target(&variants[0]), "{}", variant.0.name);
            }
        }
    }

    /// The lines of 20 or more non-blank characters that differ between `before/` and
    /// `after/`, trimmed.
    fn changed_lines(before: &super::Tree, after: &super::Tree) -> BTreeSet<String> {
        let lines = |tree: &super::Tree| -> BTreeSet<String> {
            tree.values().flat_map(|text| text.lines()).map(|line| line.trim().to_owned()).collect()
        };
        let (before, after) = (lines(before), lines(after));
        before
            .symmetric_difference(&after)
            .filter(|line| line.chars().filter(|c| !c.is_whitespace()).count() >= 20)
            .cloned()
            .collect()
    }

    #[test]
    fn no_changed_line_of_a_case_appears_in_a_prompt() {
        let root = repository_root();
        let prompts: Vec<(PathBuf, String)> = fs::read_dir(root.join("crates/archer-core/prompts"))
            .unwrap()
            .map(|entry| {
                let path = entry.unwrap().path();
                let text = fs::read_to_string(&path).unwrap();
                (path, text)
            })
            .collect();
        assert!(!prompts.is_empty());
        let mut cases = load(&root.join("evals/cases"), Set::Dev, &[]).unwrap();
        cases.extend(load(&root.join("evals/cases"), Set::Validation, &[]).unwrap());
        cases.extend(load(&root.join("evals/cases"), Set::Paired, &[]).unwrap());
        if root.join("evals/cases/heldout").is_dir() {
            cases.extend(load(&root.join("evals/cases"), Set::Heldout, &[]).unwrap());
        }

        let mut leaks = Vec::new();
        for case in &cases {
            for line in changed_lines(&case.before, &case.after) {
                for (path, prompt) in &prompts {
                    if prompt.contains(&line) {
                        leaks.push(format!("{}: {line:?} is in {}", case.name, path.display()));
                    }
                }
            }
        }

        assert!(
            leaks.is_empty(),
            "prompt examples must not come from eval cases:\n{}",
            leaks.join("\n")
        );
    }

    #[test]
    fn the_leak_guard_sees_changed_lines_of_20_non_blank_characters_or_more() {
        let before = [(FILE.to_owned(), BEFORE.to_owned())].into();
        let after = [(FILE.to_owned(), AFTER.to_owned())].into();

        let changed = changed_lines(&before, &after);

        assert_eq!(changed, ["return sum(prices[1:])".to_owned()].into());
    }
}
