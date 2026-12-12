//! semgrep, run with the repository's own rules on copies of the changed files.
//!
//! semgrep never runs without the repository's configuration: `--config auto` and registry
//! rules would download rules and send metrics.

use std::fs::{self, DirBuilder, OpenOptions};
use std::io::{self, Write};
use std::os::unix::fs::DirBuilderExt;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use serde::Deserialize;

use super::{Job, Reason, Severity, Target, Warning, unparsable};

/// Where semgrep rules may be, in order of preference.
const CONFIGS: [&str; 3] = [".semgrep.yml", ".semgrep.yaml", ".semgrep"];
/// The most entries in a `.semgrep/` folder Archer checks before refusing it.
const MAX_CONFIG_ENTRIES: usize = 1000;

pub(super) fn check(job: &Job<'_>, targets: &[Target<'_>]) -> Result<Vec<Warning>, Reason> {
    let config = config(job.worktree).ok_or(Reason::NoConfig)?;
    let copies = Copies::of(targets).map_err(|error| Reason::Failed {
        detail: format!("Archer could not copy the changed files for it: {error}"),
    })?;
    if copies.paths.is_empty() {
        return Ok(Vec::new());
    }
    let mut command = job.command()?;
    command
        .current_dir(&copies.root)
        .env("SEMGREP_SEND_METRICS", "off")
        .args(["scan", "--json", "--metrics=off", "--disable-version-check", "--config"])
        .arg(&config)
        // `./` keeps a file named like an option from being read as one.
        .args(copies.paths.iter().map(|path| format!("./{path}")));
    let stdout = job.stdout(&mut command, None)?;
    parse(&stdout, &copies)
}

/// The repository's semgrep configuration in the worktree, if it has one that is a regular
/// file or a folder holding only regular files and folders. A symbolic link could lead
/// semgrep out of the worktree, and a pipe would stall it.
fn config(worktree: &Path) -> Option<PathBuf> {
    CONFIGS.iter().map(|name| worktree.join(name)).find(|path| match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.is_file() => true,
        Ok(metadata) if metadata.is_dir() => holds_only_plain_entries(path),
        _ => false,
    })
}

fn holds_only_plain_entries(folder: &Path) -> bool {
    let mut pending = vec![folder.to_owned()];
    let mut seen = 0;
    while let Some(folder) = pending.pop() {
        let Ok(entries) = fs::read_dir(&folder) else {
            return false;
        };
        for entry in entries {
            seen += 1;
            if seen > MAX_CONFIG_ENTRIES {
                return false;
            }
            let Ok(entry) = entry else {
                return false;
            };
            match entry.file_type() {
                Ok(kind) if kind.is_file() => {}
                Ok(kind) if kind.is_dir() => pending.push(entry.path()),
                _ => return false,
            }
        }
    }
    true
}

/// Copies of the changed files under their relative paths in a private folder, which is
/// removed when this is dropped.
struct Copies {
    root: PathBuf,
    /// The paths copied: every target whose path stays inside the folder.
    paths: Vec<String>,
}

impl Copies {
    fn of(targets: &[Target<'_>]) -> io::Result<Self> {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let mut copies = loop {
            let name = format!(
                "archer-semgrep-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            );
            let root = std::env::temp_dir().join(name);
            match DirBuilder::new().mode(0o700).create(&root) {
                Ok(()) => break Self { root, paths: Vec::new() },
                // Left by a crashed process with the same id; never build on it.
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
                Err(error) => return Err(error),
            }
        };
        // semgrep reports paths under the resolved folder, such as /private/var on macOS.
        copies.root = fs::canonicalize(&copies.root)?;
        for target in targets {
            if !stays_inside(target.path) {
                continue;
            }
            let path = copies.root.join(target.path);
            if let Some(parent) = path.parent() {
                DirBuilder::new().recursive(true).mode(0o700).create(parent)?;
            }
            OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&path)?
                .write_all(target.content)?;
            copies.paths.push(target.path.to_owned());
        }
        Ok(copies)
    }

    /// The changed file semgrep means by `reported`, which may be relative to the folder,
    /// with or without `./`, or absolute.
    fn path_of(&self, reported: &str) -> Option<&str> {
        let reported = Path::new(reported);
        let relative = reported.strip_prefix(&self.root).unwrap_or(reported);
        let relative = relative.strip_prefix(".").unwrap_or(relative);
        self.paths.iter().map(String::as_str).find(|path| Path::new(path) == relative)
    }
}

impl Drop for Copies {
    fn drop(&mut self) {
        // Nothing useful can be done if removal fails; the folder is private and in the
        // temporary directory, which the system clears.
        let _ = fs::remove_dir_all(&self.root);
    }
}

/// Whether `path` is relative and never climbs out of the folder it is joined onto.
fn stays_inside(path: &str) -> bool {
    !path.is_empty()
        && Path::new(path).components().all(|part| matches!(part, Component::Normal(_)))
}

#[derive(Deserialize)]
struct Output {
    results: Vec<Finding>,
}

#[derive(Deserialize)]
struct Finding {
    check_id: String,
    path: String,
    start: Position,
    end: Position,
    extra: Extra,
}

#[derive(Deserialize)]
struct Position {
    line: u32,
}

#[derive(Deserialize)]
struct Extra {
    message: String,
    severity: Option<String>,
}

/// Reads `semgrep scan --json`. A result about a file Archer did not give it is dropped.
fn parse(stdout: &[u8], copies: &Copies) -> Result<Vec<Warning>, Reason> {
    let output: Output = serde_json::from_slice(stdout).map_err(|error| unparsable(&error))?;
    Ok(output
        .results
        .into_iter()
        .filter_map(|finding| {
            Some(Warning {
                path: copies.path_of(&finding.path)?.to_owned(),
                start: finding.start.line,
                end: finding.end.line,
                rule: finding.check_id,
                message: finding.extra.message,
                severity: severity(finding.extra.severity.as_deref()),
            })
        })
        .collect())
}

/// semgrep's own levels, and the levels of its newer rule format.
fn severity(level: Option<&str>) -> Severity {
    match level {
        Some("CRITICAL") => Severity::Critical,
        Some("ERROR" | "HIGH") => Severity::Error,
        Some("WARNING" | "MEDIUM") => Severity::Warning,
        Some("INFO" | "LOW") => Severity::Info,
        _ => Severity::Unrated,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// As semgrep 1.x prints a scan of two files, trimmed of fields Archer does not read
    /// only where they repeat.
    fn output(root: &Path) -> String {
        format!(
            r#"{{
  "version": "1.97.0",
  "results": [
    {{
      "check_id": "rules.no-eval",
      "path": "app.py",
      "start": {{"line": 3, "col": 5, "offset": 40}},
      "end": {{"line": 3, "col": 20, "offset": 55}},
      "extra": {{
        "message": "Avoid eval() on input",
        "metadata": {{}},
        "severity": "WARNING",
        "fingerprint": "requires login",
        "lines": "requires login",
        "is_ignored": false,
        "engine_kind": "OSS",
        "validation_state": "NO_VALIDATOR"
      }}
    }},
    {{
      "check_id": "rules.sql-injection",
      "path": "./lib/db.py",
      "start": {{"line": 7, "col": 1, "offset": 90}},
      "end": {{"line": 9, "col": 2, "offset": 140}},
      "extra": {{"message": "SQL built from a string", "metadata": {{}}, "severity": "ERROR", "lines": "requires login"}}
    }},
    {{
      "check_id": "rules.todo",
      "path": "{root}/lib/db.py",
      "start": {{"line": 1, "col": 1, "offset": 0}},
      "end": {{"line": 1, "col": 5, "offset": 4}},
      "extra": {{"message": "A TODO", "metadata": {{}}, "severity": "INFO", "lines": "requires login"}}
    }},
    {{
      "check_id": "rules.todo",
      "path": "/etc/elsewhere.py",
      "start": {{"line": 1, "col": 1, "offset": 0}},
      "end": {{"line": 1, "col": 5, "offset": 4}},
      "extra": {{"message": "Not ours", "metadata": {{}}, "severity": "INFO", "lines": "requires login"}}
    }}
  ],
  "errors": [],
  "paths": {{"scanned": ["app.py", "lib/db.py"]}},
  "skipped_rules": []
}}"#,
            root = root.display()
        )
    }

    fn copies() -> Copies {
        Copies::of(&[
            Target { path: "app.py", content: b"one\n", lines: &[] },
            Target { path: "lib/db.py", content: b"two\n", lines: &[] },
        ])
        .unwrap()
    }

    #[test]
    fn parses_results_onto_the_changed_files_with_their_severity() {
        let copies = copies();

        let warnings = parse(output(&copies.root).as_bytes(), &copies).unwrap();

        let summary: Vec<_> = warnings
            .iter()
            .map(|w| (w.path.as_str(), w.start, w.end, w.rule.as_str(), w.severity))
            .collect();
        assert_eq!(
            summary,
            [
                ("app.py", 3, 3, "rules.no-eval", Severity::Warning),
                ("lib/db.py", 7, 9, "rules.sql-injection", Severity::Error),
                ("lib/db.py", 1, 1, "rules.todo", Severity::Info),
            ]
        );
        assert_eq!(warnings[0].message, "Avoid eval() on input");
    }

    #[test]
    fn output_that_is_not_its_json_is_unreadable() {
        let copies = copies();

        for stdout in [&b"Traceback (most recent call last):"[..], b"[]", br#"{"errors": []}"#] {
            let reason = parse(stdout, &copies).unwrap_err();

            assert!(matches!(reason, Reason::OutputUnreadable { .. }), "{reason:?}");
        }
    }

    #[test]
    fn copies_hold_the_given_content_and_are_removed_when_dropped() {
        let copies = copies();
        let root = copies.root.clone();

        assert_eq!(fs::read(root.join("lib/db.py")).unwrap(), b"two\n");
        assert_eq!(copies.paths, ["app.py", "lib/db.py"]);
        drop(copies);
        assert!(!root.exists());
    }

    #[test]
    fn paths_that_would_leave_the_copies_folder_are_not_copied() {
        for path in ["../escape.py", "a/../../escape.py", "/etc/passwd", "", "./a.py"] {
            assert!(!stays_inside(path), "{path}");
        }
        assert!(stays_inside("a/b.py"));
        assert!(stays_inside("-rf.py"));
    }

    #[test]
    fn severities_rank_from_critical_down() {
        let ranked = ["CRITICAL", "HIGH", "ERROR", "MEDIUM", "WARNING", "LOW", "INFO", "INVENTORY"]
            .map(|level| severity(Some(level)));

        assert!(ranked.is_sorted_by(|a, b| a >= b), "{ranked:?}");
        assert_eq!(severity(None), Severity::Unrated);
    }
}
