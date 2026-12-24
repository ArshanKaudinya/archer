//! gitleaks, the secret scanner, run on each changed file's content through stdin.
//!
//! A hint about a secret must never carry the secret. gitleaks is asked to redact it, and
//! the `Secret` and `Match` fields that would hold it are never read.

use std::fs;
use std::io::ErrorKind;
use std::path::Path;

use serde::Deserialize;

use super::{
    ExtendBase, Job, Reason, RuleAuthor, Severity, Target, Warning, check_extends, unparsable,
};

/// The repository's own configuration, which gitleaks reads from the folder it runs in.
const CONFIG: &str = ".gitleaks.toml";

/// The file gitleaks 8.30 reads as TOML in place of [`CONFIG`] when both exist: it looks for
/// a configuration only when [`CONFIG`] exists, and then through viper 1.19, which tries the
/// extension `json` before `toml`.
const PRECEDING_CONFIG: &str = ".gitleaks.json";

/// Runs `gitleaks stdin` once per file, in the worktree so that gitleaks finds the
/// repository's `.gitleaksignore`, and with the repository's `.gitleaks.toml` given by
/// `--config` once Archer has checked that it extends no file outside the repository. Flags
/// as in gitleaks 8.30.
pub(super) fn check(job: &Job<'_>, targets: &[Target<'_>]) -> Result<Vec<Warning>, Reason> {
    let config = config(job.worktree)?;
    if let Some(config) = config {
        check_extends(job.worktree, config, ExtendBase::Worktree, extended)?;
    }
    let mut warnings = Vec::new();
    for target in targets {
        let mut command = job.command()?;
        command.args([
            "stdin",
            "--no-banner",
            "--no-color",
            "--redact=100",
            "--exit-code",
            "0",
            "--log-level",
            "error",
            "--report-format",
            "json",
            "--report-path",
            "-",
        ]);
        if let Some(config) = config {
            command.args(["--config", config]);
        }
        let stdout = job.stdout(&mut command, Some(target.content))?;
        warnings.extend(parse(&stdout, target.path)?);
    }
    Ok(warnings)
}

/// The configuration gitleaks would read in `worktree`, or `None` for its own rules. Archer
/// runs it only with [`CONFIG`], so that the file it checks is the one gitleaks reads.
fn config(worktree: &Path) -> Result<Option<&'static str>, Reason> {
    if !has_config(worktree) {
        return Ok(None);
    }
    if fs::metadata(worktree.join(PRECEDING_CONFIG)).is_ok_and(|metadata| !metadata.is_dir()) {
        return Err(Reason::UnsafeConfig {
            detail: format!(
                "gitleaks would read `{PRECEDING_CONFIG}` in place of `{CONFIG}`, unchecked; \
                 keep its configuration in `{CONFIG}` alone"
            ),
        });
    }
    Ok(Some(CONFIG))
}

/// The repository wrote gitleaks' rules whenever it has a configuration, which may add rules
/// of any name, even with `useDefault`.
pub(super) fn rule_author(worktree: &Path) -> RuleAuthor {
    if has_config(worktree) { RuleAuthor::Repository } else { RuleAuthor::Analyzer }
}

/// Whether anything is at [`CONFIG`], even what Archer cannot read or a link to nothing.
fn has_config(worktree: &Path) -> bool {
    !matches!(
        worktree.join(CONFIG).symlink_metadata(),
        Err(error) if error.kind() == ErrorKind::NotFound
    )
}

/// The file `[extend] path` names, which gitleaks reads from the folder it runs in. Its other
/// way to extend, `useDefault`, adds only gitleaks' own rules.
///
/// viper, which reads the file for gitleaks, ignores the case of names and takes a quoted
/// `"extend.path"` for the same setting. Which of several spellings wins is up to viper, so
/// more than one is refused.
fn extended<'t>(_: &str, config: &'t toml::Table) -> Result<Option<&'t toml::Value>, &'static str> {
    let dotted = named(config, "extend.path");
    let nested = named(config, "extend")
        .filter_map(toml::Value::as_table)
        .flat_map(|extend| named(extend, "path"));
    let mut paths = dotted.chain(nested);
    match (paths.next(), paths.next()) {
        (path, None) => Ok(path),
        (_, Some(_)) => Err("names the file it extends more than once"),
    }
}

/// The values of `table` whose name is `name` in any case.
fn named<'t>(table: &'t toml::Table, name: &str) -> impl Iterator<Item = &'t toml::Value> {
    table.iter().filter(move |(key, _)| key.eq_ignore_ascii_case(name)).map(|(_, value)| value)
}

/// The fields of a gitleaks finding that Archer reads. Leaving out the rest means the secret
/// is never held, even if gitleaks failed to redact it.
#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Leak {
    #[serde(rename = "RuleID")]
    rule_id: String,
    description: String,
    start_line: u32,
    end_line: u32,
}

/// Reads gitleaks' JSON report on stdin, whose `File` is empty, so `path` names it.
fn parse(stdout: &[u8], path: &str) -> Result<Vec<Warning>, Reason> {
    let leaks: Vec<Leak> = serde_json::from_slice(stdout).map_err(|error| unparsable(&error))?;
    Ok(leaks
        .into_iter()
        .map(|leak| Warning {
            path: path.to_owned(),
            start: leak.start_line,
            end: leak.end_line,
            rule: leak.rule_id,
            message: leak.description,
            severity: Severity::Unrated,
        })
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// As gitleaks 8.30 prints a finding on stdin, but with the secret left in, as if
    /// redaction had failed.
    const OUTPUT: &str = r#"[
 {
  "RuleID": "generic-api-key",
  "Description": "Detected a Generic API Key, potentially exposing access to various services and sensitive operations.",
  "StartLine": 2,
  "EndLine": 3,
  "StartColumn": 2,
  "EndColumn": 34,
  "Match": "aws_key = \"hunter2hunter2hunter2\"",
  "Secret": "hunter2hunter2hunter2",
  "File": "",
  "SymlinkFile": "",
  "Commit": "",
  "Entropy": 4.0706563,
  "Author": "",
  "Email": "",
  "Date": "",
  "Message": "",
  "Tags": [],
  "Fingerprint": ":generic-api-key:2"
 }
]"#;

    #[test]
    fn parses_the_rule_and_description_and_drops_the_secret() {
        let warnings = parse(OUTPUT.as_bytes(), "config/settings.py").unwrap();

        assert_eq!(warnings.len(), 1);
        let warning = &warnings[0];
        assert_eq!(warning.path, "config/settings.py");
        assert_eq!((warning.start, warning.end), (2, 3));
        assert_eq!(warning.rule, "generic-api-key");
        assert!(warning.message.starts_with("Detected a Generic API Key"));
        assert!(!format!("{warnings:?}").contains("hunter2"));
    }

    #[test]
    fn no_leaks_is_no_warnings() {
        assert_eq!(parse(b"[]", "a.py").unwrap(), []);
    }

    #[test]
    fn output_that_is_not_its_json_is_unreadable() {
        let reason = parse(b"WRN leaks found: 1", "a.py").unwrap_err();

        assert!(matches!(reason, Reason::OutputUnreadable { .. }), "{reason:?}");
    }
}
