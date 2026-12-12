//! ruff, the Python linter, run on each changed file's content through stdin.

use std::collections::BTreeSet;

use serde::Deserialize;

use super::{
    ExtendBase, Job, Reason, Severity, Target, Warning, check_extends, folders_containing,
    unparsable,
};

/// The rule id given to a syntax error, for which ruff reports no code.
const SYNTAX_ERROR: &str = "syntax-error";

/// The files ruff takes its configuration from, in any folder from a checked file's own up.
const CONFIGS: [&str; 3] = [".ruff.toml", "ruff.toml", "pyproject.toml"];

pub(super) fn reads(path: &str) -> bool {
    path.rsplit_once('.').is_some_and(|(_, extension)| matches!(extension, "py" | "pyi"))
}

/// Runs `ruff check` once per file, in the worktree so that ruff finds the repository's
/// configuration, and with the path given so that per-file settings apply. It does not run
/// when a configuration file it could use for one of them extends a file outside the
/// repository.
pub(super) fn check(job: &Job<'_>, targets: &[Target<'_>]) -> Result<Vec<Warning>, Reason> {
    let configs: BTreeSet<String> = targets
        .iter()
        .flat_map(|target| folders_containing(target.path))
        .flat_map(|folder| {
            CONFIGS.map(|name| {
                if folder.is_empty() { name.to_owned() } else { format!("{folder}/{name}") }
            })
        })
        .collect();
    for config in &configs {
        check_extends(job.worktree, config, ExtendBase::ConfigFolder, extended)?;
    }
    let mut warnings = Vec::new();
    for target in targets {
        let mut command = job.command()?;
        command.args(["check", "--output-format", "json", "--no-cache", "--exit-zero"]);
        command.arg("--stdin-filename").arg(target.path).arg("-");
        let stdout = job.stdout(&mut command, Some(target.content))?;
        warnings.extend(parse(&stdout, target.path)?);
    }
    Ok(warnings)
}

/// The file a ruff configuration's `extend` names: under `[tool.ruff]` in a
/// `pyproject.toml`, and at the top of any other.
fn extended<'t>(path: &str, config: &'t toml::Table) -> Option<&'t toml::Value> {
    if path.rsplit('/').next() == Some("pyproject.toml") {
        config.get("tool")?.get("ruff")?.get("extend")
    } else {
        config.get("extend")
    }
}

#[derive(Deserialize)]
struct Diagnostic {
    code: Option<String>,
    message: String,
    location: Location,
    end_location: Location,
}

#[derive(Deserialize)]
struct Location {
    row: u32,
}

/// Reads `ruff check --output-format json` on one file, whose path ruff may print
/// differently, so `path` names it instead.
fn parse(stdout: &[u8], path: &str) -> Result<Vec<Warning>, Reason> {
    let diagnostics: Vec<Diagnostic> =
        serde_json::from_slice(stdout).map_err(|error| unparsable(&error))?;
    Ok(diagnostics
        .into_iter()
        .map(|diagnostic| Warning {
            path: path.to_owned(),
            start: diagnostic.location.row,
            end: diagnostic.end_location.row,
            rule: diagnostic.code.unwrap_or_else(|| SYNTAX_ERROR.to_owned()),
            message: diagnostic.message,
            severity: Severity::Unrated,
        })
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Two warnings and a syntax error, as ruff 0.6 and later print them.
    const OUTPUT: &str = r#"[
  {
    "cell": null,
    "code": "F401",
    "end_location": {"column": 10, "row": 1},
    "filename": "/home/ana/shop/payments/refund.py",
    "fix": {
      "applicability": "safe",
      "edits": [{"content": "", "end_location": {"column": 1, "row": 2}, "location": {"column": 1, "row": 1}}],
      "message": "Remove unused import: `os`"
    },
    "location": {"column": 8, "row": 1},
    "message": "`os` imported but unused",
    "noqa_row": 1,
    "url": "https://docs.astral.sh/ruff/rules/unused-import"
  },
  {
    "cell": null,
    "code": "E711",
    "end_location": {"column": 17, "row": 6},
    "filename": "/home/ana/shop/payments/refund.py",
    "fix": null,
    "location": {"column": 13, "row": 4},
    "message": "Comparison to `None` should be `cond is None`",
    "noqa_row": 4,
    "url": "https://docs.astral.sh/ruff/rules/none-comparison"
  },
  {
    "cell": null,
    "code": null,
    "end_location": {"column": 1, "row": 9},
    "filename": "/home/ana/shop/payments/refund.py",
    "fix": null,
    "location": {"column": 5, "row": 9},
    "message": "SyntaxError: Expected an expression",
    "noqa_row": null,
    "url": null
  }
]"#;

    #[test]
    fn reads_python_sources_and_stubs_only() {
        for path in ["a.py", "pkg/b.pyi", "x.y.py"] {
            assert!(reads(path), "{path}");
        }
        for path in ["a.rs", "py", "pkg.py/readme.md", "a.pyc", "a.ipynb"] {
            assert!(!reads(path), "{path}");
        }
    }

    #[test]
    fn parses_each_diagnostic_with_its_lines_under_the_given_path() {
        let warnings = parse(OUTPUT.as_bytes(), "payments/refund.py").unwrap();

        let summary: Vec<_> = warnings
            .iter()
            .map(|w| (w.path.as_str(), w.start, w.end, w.rule.as_str(), w.message.as_str()))
            .collect();
        assert_eq!(
            summary,
            [
                ("payments/refund.py", 1, 1, "F401", "`os` imported but unused"),
                (
                    "payments/refund.py",
                    4,
                    6,
                    "E711",
                    "Comparison to `None` should be `cond is None`"
                ),
                ("payments/refund.py", 9, 9, "syntax-error", "SyntaxError: Expected an expression"),
            ]
        );
        assert!(warnings.iter().all(|w| w.severity == Severity::Unrated));
    }

    #[test]
    fn no_diagnostics_is_no_warnings() {
        assert_eq!(parse(b"[]", "a.py").unwrap(), []);
    }

    #[test]
    fn output_that_is_not_its_json_is_unreadable() {
        for stdout in [&b"error: oops"[..], b"{}", br#"[{"code": "F401"}]"#] {
            let reason = parse(stdout, "a.py").unwrap_err();

            assert!(matches!(reason, Reason::OutputUnreadable { .. }), "{reason:?}");
        }
    }
}
