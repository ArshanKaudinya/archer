//! clippy, the Rust linter, run once for each Cargo workspace that holds a changed file. It
//! compiles the workspace from the worktree, build scripts and macros included, so it runs
//! only when the repository is trusted and the worktree matches the code under review.

use std::collections::{BTreeMap, BTreeSet};
use std::fs::File;
use std::io::Read;
use std::iter;
use std::path::Path;

use serde::Deserialize;

use super::{
    Job, Ran, Reason, Severity, Target, Warning, failure_detail, folders_containing,
    is_regular_file, repository_path,
};

const MANIFEST: &str = "Cargo.toml";
/// A `Cargo.toml` larger than this is not read.
const MAX_MANIFEST_BYTES: u64 = 1 << 20;
/// The rule id given to a compiler message without a code, such as a syntax error.
const NO_RULE: &str = "rustc";

pub(super) fn reads(path: &str) -> bool {
    path.rsplit_once('.').is_some_and(|(_, extension)| extension == "rs")
}

/// Runs `cargo-clippy` from each workspace's root on the packages that own a changed file,
/// building into this repository's folder in Archer's cache, so it never waits on or
/// invalidates the user's own build. `--locked` keeps cargo from writing `Cargo.lock`, and
/// `RUSTUP_AUTO_INSTALL=0` keeps rustup 1.28.1 and later from downloading a toolchain the
/// repository asks for. The repository's build scripts and macros still run unconfined.
pub(super) fn check(job: &Job<'_>, targets: &[Target<'_>]) -> Result<Vec<Warning>, Reason> {
    let mut workspaces: BTreeMap<&str, Packages> = BTreeMap::new();
    for target in targets {
        let Some((root, package)) = workspace_of(job.worktree, target.path) else {
            continue;
        };
        let name = package_name(&job.worktree.join(package).join(MANIFEST));
        match (workspaces.entry(root).or_insert_with(|| Packages::Named(BTreeSet::new())), name) {
            (Packages::Named(names), Some(name)) => {
                names.insert(name);
            }
            (packages, None) => *packages = Packages::Workspace,
            (Packages::Workspace, Some(_)) => {}
        }
    }
    if workspaces.is_empty() {
        return Ok(Vec::new());
    }
    let build = job.cache_folder("clippy")?;
    let mut warnings = Vec::new();
    for (root, packages) in workspaces {
        let mut command = job.command()?;
        command
            .current_dir(job.worktree.join(root))
            .env("CARGO_TARGET_DIR", &build)
            .env("CARGO_BUILD_BUILD_DIR", &build)
            .env("RUSTUP_AUTO_INSTALL", "0")
            .args(["clippy", "--offline", "--locked", "--message-format=json", "--quiet"])
            .arg("--all-targets");
        match packages {
            Packages::Named(names) => {
                command.args(names.iter().map(|name| format!("--package={name}")));
            }
            Packages::Workspace => {
                command.arg("--workspace");
            }
        }
        let ran = job.run(&mut command, None)?;
        let (diagnostics, skipped) = parse(&ran.stdout);
        if !ran.status.success() && diagnostics.is_empty() {
            return Err(build_failed(&ran, skipped));
        }
        warnings.extend(
            diagnostics
                .into_iter()
                .filter_map(|diagnostic| warning(diagnostic, job.worktree, root, targets)),
        );
    }
    Ok(warnings)
}

/// Which packages of a workspace to check.
#[derive(Debug, PartialEq, Eq)]
enum Packages {
    Named(BTreeSet<String>),
    /// All of them, because a changed file's package has no name Archer could read.
    Workspace,
}

/// The folders, relative to the worktree, of the workspace that builds `path` and of its
/// package: the package of its nearest `Cargo.toml`, and the root of the workspace that holds
/// that package, or the package's own folder if it is in none. A `Cargo.toml` that is a
/// symbolic link, or not a regular file, is not used.
fn workspace_of<'a>(worktree: &Path, path: &'a str) -> Option<(&'a str, &'a str)> {
    let package = folders_containing(path)
        .find(|folder| is_regular_file(&worktree.join(folder).join(MANIFEST)))?;
    let workspace = iter::once(package).chain(folders_containing(package)).find(|folder| {
        manifest(&worktree.join(folder).join(MANIFEST))
            .is_some_and(|table| table.contains_key("workspace"))
    });
    Some((workspace.unwrap_or(package), package))
}

/// The `[package].name` in `manifest`, if it is a name cargo accepts.
fn package_name(manifest_path: &Path) -> Option<String> {
    let table = manifest(manifest_path)?;
    let name = table.get("package")?.get("name")?.as_str()?;
    let valid = !name.is_empty()
        && name.bytes().all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'));
    valid.then(|| name.to_owned())
}

/// `manifest`, parsed, if it is a regular file of at most 1 MiB of valid TOML.
fn manifest(manifest: &Path) -> Option<toml::Table> {
    if !is_regular_file(manifest) {
        return None;
    }
    let mut text = String::new();
    let bytes = File::open(manifest)
        .and_then(|file| file.take(MAX_MANIFEST_BYTES + 1).read_to_string(&mut text))
        .ok()?;
    if bytes as u64 > MAX_MANIFEST_BYTES {
        return None;
    }
    text.parse().ok()
}

#[derive(Deserialize)]
#[serde(tag = "reason", rename_all = "kebab-case")]
enum Record {
    CompilerMessage {
        message: Diagnostic,
    },
    #[serde(other)]
    Other,
}

#[derive(Debug, Deserialize, PartialEq, Eq)]
struct Diagnostic {
    message: String,
    code: Option<Code>,
    level: String,
    spans: Vec<Span>,
}

#[derive(Debug, Deserialize, PartialEq, Eq)]
struct Code {
    code: String,
}

#[derive(Debug, Deserialize, PartialEq, Eq)]
struct Span {
    /// Relative to the workspace's root, or absolute.
    file_name: String,
    line_start: u32,
    line_end: u32,
    is_primary: bool,
}

/// The compiler messages in cargo's JSON lines, and how many lines were not its records,
/// such as a macro or build script printing to the same output. Other records are skipped.
fn parse(stdout: &[u8]) -> (Vec<Diagnostic>, usize) {
    let mut diagnostics = Vec::new();
    let mut skipped = 0;
    for line in stdout.split(|&byte| byte == b'\n').map(<[u8]>::trim_ascii) {
        if line.is_empty() {
            continue;
        }
        match serde_json::from_slice(line) {
            Ok(Record::CompilerMessage { message }) => diagnostics.push(message),
            Ok(Record::Other) => {}
            Err(_) => skipped += 1,
        }
    }
    (diagnostics, skipped)
}

/// The warning for `diagnostic`, from the workspace at `root`, at its first primary span on a
/// changed line, if it has one.
fn warning(
    diagnostic: Diagnostic,
    worktree: &Path,
    root: &str,
    targets: &[Target<'_>],
) -> Option<Warning> {
    let (path, span) = diagnostic.spans.iter().filter(|span| span.is_primary).find_map(|span| {
        let path = repository_path(worktree, root, &span.file_name)?;
        let target = targets.iter().find(|target| target.path == path)?;
        target.covers(span.line_start, span.line_end).then_some((path, span))
    })?;
    Some(Warning {
        path,
        start: span.line_start,
        end: span.line_end,
        rule: diagnostic.code.map_or_else(|| NO_RULE.to_owned(), |code| code.code),
        severity: match diagnostic.level.as_str() {
            "error" => Severity::Error,
            "warning" => Severity::Warning,
            "note" | "help" => Severity::Info,
            _ => Severity::Unrated,
        },
        message: diagnostic.message,
    })
}

/// The failure of a build that gave no compiler messages, such as a build script that
/// failed, quoting cargo from its first error.
fn build_failed(ran: &Ran, skipped: usize) -> Reason {
    let stderr = String::from_utf8_lossy(&ran.stderr);
    let first_error =
        if stderr.starts_with("error") { Some(0) } else { stderr.find("\nerror").map(|at| at + 1) };
    let excerpt = first_error.and_then(|at| stderr.get(at..)).unwrap_or(&stderr);
    let mut detail = failure_detail(ran.status, excerpt.as_bytes());
    if skipped > 0 {
        detail = format!("{detail} ({skipped} lines of its output were not cargo's JSON)");
    }
    Reason::Failed { detail }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::os::unix::process::ExitStatusExt;
    use std::process::ExitStatus;

    use tempfile::TempDir;

    use super::*;

    /// As cargo 1.89 prints a clippy lint, a rustc warning whose primary span is on a line
    /// before a second, secondary span, and its other records, trimmed of fields Archer does
    /// not read.
    const OUTPUT: &str = r#"{"reason":"compiler-artifact","package_id":"path+file:///home/ana/shop#0.1.0","manifest_path":"/home/ana/shop/Cargo.toml","target":{"kind":["lib"],"name":"shop","src_path":"/home/ana/shop/src/lib.rs"},"profile":{},"features":[],"filenames":[],"executable":null,"fresh":true}
{"reason":"compiler-message","package_id":"path+file:///home/ana/shop#0.1.0","manifest_path":"/home/ana/shop/Cargo.toml","target":{"kind":["lib"],"name":"shop","src_path":"/home/ana/shop/src/lib.rs"},"message":{"rendered":"warning: unneeded `return` statement\n","$message_type":"diagnostic","children":[{"children":[],"code":null,"level":"help","message":"remove `return`","rendered":null,"spans":[]}],"code":{"code":"clippy::needless_return","explanation":null},"level":"warning","message":"unneeded `return` statement","spans":[{"byte_end":60,"byte_start":50,"column_end":15,"column_start":5,"expansion":null,"file_name":"src/lib.rs","is_primary":true,"label":null,"line_end":3,"line_start":3,"suggested_replacement":null,"suggestion_applicability":null,"text":[]}]}}
{"reason":"compiler-message","package_id":"path+file:///home/ana/shop#0.1.0","manifest_path":"/home/ana/shop/Cargo.toml","target":{"kind":["lib"],"name":"shop","src_path":"/home/ana/shop/src/lib.rs"},"message":{"rendered":"error[E0308]: mismatched types\n","$message_type":"diagnostic","children":[],"code":{"code":"E0308","explanation":"Expected type did not match the received type."},"level":"error","message":"mismatched types","spans":[{"byte_end":20,"byte_start":10,"column_end":5,"column_start":1,"expansion":null,"file_name":"src/other.rs","is_primary":false,"label":"expected due to this","line_end":1,"line_start":1,"suggested_replacement":null,"suggestion_applicability":null,"text":[]},{"byte_end":90,"byte_start":80,"column_end":9,"column_start":1,"expansion":null,"file_name":"src/lib.rs","is_primary":true,"label":"expected `u32`, found `&str`","line_end":8,"line_start":7,"suggested_replacement":null,"suggestion_applicability":null,"text":[]}]}}
{"reason":"build-finished","success":true}
"#;

    fn lib_changed_on(lines: &[std::ops::RangeInclusive<u32>]) -> [Target<'_>; 1] {
        [Target { path: "src/lib.rs", content: b"", lines }]
    }

    #[test]
    fn reads_rust_sources_only() {
        assert!(reads("src/main.rs"));
        for path in ["Cargo.toml", "rs", "a.rs/readme.md", "a.rlib"] {
            assert!(!reads(path), "{path}");
        }
    }

    #[test]
    fn parses_compiler_messages_and_skips_other_records() {
        let (diagnostics, skipped) = parse(OUTPUT.as_bytes());

        let summary: Vec<_> = diagnostics
            .iter()
            .map(|d| (d.code.as_ref().unwrap().code.as_str(), d.spans.len()))
            .collect();
        assert_eq!(summary, [("clippy::needless_return", 1), ("E0308", 2)]);
        assert_eq!(skipped, 0);
    }

    #[test]
    fn lines_that_are_not_its_json_are_skipped_and_counted() {
        let mut lines: Vec<&str> = OUTPUT.lines().collect();
        lines.insert(2, "expanding noisy");
        lines.insert(0, "{ not json");
        let output = lines.join("\n");

        let (diagnostics, skipped) = parse(output.as_bytes());

        assert_eq!(diagnostics.len(), 2);
        assert_eq!(skipped, 2);
    }

    #[test]
    fn a_message_is_kept_at_its_primary_span_on_a_changed_line() {
        let worktree = Path::new("/home/ana/shop");
        let lines = [3..=3, 8..=8];
        let targets = lib_changed_on(&lines);

        let warnings: Vec<_> = parse(OUTPUT.as_bytes())
            .0
            .into_iter()
            .filter_map(|diagnostic| warning(diagnostic, worktree, "", &targets))
            .collect();

        assert_eq!(
            warnings,
            [
                Warning {
                    path: "src/lib.rs".to_owned(),
                    start: 3,
                    end: 3,
                    rule: "clippy::needless_return".to_owned(),
                    message: "unneeded `return` statement".to_owned(),
                    severity: Severity::Warning,
                },
                Warning {
                    path: "src/lib.rs".to_owned(),
                    start: 7,
                    end: 8,
                    rule: "E0308".to_owned(),
                    message: "mismatched types".to_owned(),
                    severity: Severity::Error,
                },
            ]
        );
    }

    #[test]
    fn a_message_whose_primary_span_is_on_an_unchanged_line_is_dropped() {
        let worktree = Path::new("/home/ana/shop");
        let lines = [1..=2, 4..=6];
        let targets = lib_changed_on(&lines);

        let kept = parse(OUTPUT.as_bytes())
            .0
            .into_iter()
            .filter_map(|diagnostic| warning(diagnostic, worktree, "", &targets))
            .count();

        assert_eq!(kept, 0);
    }

    #[test]
    fn span_paths_are_relative_to_the_workspace_root() {
        let worktree = Path::new("/home/ana/shop");
        let lines = [3..=3];
        let targets = [Target { path: "tools/gen/src/lib.rs", content: b"", lines: &lines }];

        let kept = parse(OUTPUT.as_bytes())
            .0
            .into_iter()
            .filter_map(|diagnostic| warning(diagnostic, worktree, "tools/gen", &targets))
            .count();

        assert_eq!(kept, 1);
    }

    #[test]
    fn a_failed_build_is_quoted_from_its_first_error() {
        let ran = Ran {
            status: ExitStatus::from_raw(101 << 8),
            stdout: Vec::new(),
            stderr: b"warning: unused manifest key\n\
                      error: failed to run custom build command for `shop`\n"
                .to_vec(),
        };

        let Reason::Failed { detail } = build_failed(&ran, 0) else {
            panic!("not a failure");
        };

        assert!(
            detail.ends_with(": error: failed to run custom build command for `shop`"),
            "{detail}"
        );
        let Reason::Failed { detail } = build_failed(&ran, 3) else {
            panic!("not a failure");
        };
        assert!(detail.ends_with("(3 lines of its output were not cargo's JSON)"), "{detail}");
    }

    #[test]
    fn a_package_is_checked_from_the_root_of_its_workspace() {
        let worktree = TempDir::new().unwrap();
        let root = worktree.path();
        for folder in ["crates/core/src", "tools/solo/src", "loose"] {
            fs::create_dir_all(root.join(folder)).unwrap();
        }
        fs::write(root.join(MANIFEST), "[workspace]\nmembers = [\"crates/*\"]\n").unwrap();
        fs::write(root.join("crates/core").join(MANIFEST), "[package]\nname = \"core\"\n").unwrap();
        fs::write(
            root.join("tools/solo").join(MANIFEST),
            "[package]\nname = \"solo\"\n[workspace]\n",
        )
        .unwrap();

        assert_eq!(workspace_of(root, "crates/core/src/lib.rs"), Some(("", "crates/core")));
        assert_eq!(
            workspace_of(root, "tools/solo/src/main.rs"),
            Some(("tools/solo", "tools/solo"))
        );
        assert_eq!(workspace_of(root, "build.rs"), Some(("", "")));
        fs::write(root.join(MANIFEST), "[package]\nname = \"top\"\n").unwrap();
        assert_eq!(
            workspace_of(root, "crates/core/src/lib.rs"),
            Some(("crates/core", "crates/core"))
        );
        fs::remove_file(root.join(MANIFEST)).unwrap();
        assert_eq!(workspace_of(root, "loose/a.rs"), None);
    }

    #[test]
    fn a_package_name_is_read_only_when_cargo_would_accept_it() {
        let folder = TempDir::new().unwrap();
        let manifest = folder.path().join(MANIFEST);
        for (text, name) in [
            ("[package]\nname = \"shop-core_2\"\n", Some("shop-core_2")),
            ("[package]\nname = \"--workspace=x\"\n", None),
            ("[package]\nname = \"\"\n", None),
            ("[workspace]\nmembers = []\n", None),
            ("[package\n", None),
        ] {
            fs::write(&manifest, text).unwrap();

            assert_eq!(package_name(&manifest).as_deref(), name, "{text}");
        }
    }
}
