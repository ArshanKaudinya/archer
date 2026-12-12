//! eslint, the JavaScript and TypeScript linter, run on each changed file's content through
//! stdin. It loads the repository's JavaScript configuration, so it runs only when trusted.

use std::ffi::OsString;

use serde::Deserialize;

use super::{Job, Reason, Severity, Target, Warning, failure_detail, unparsable};

/// The rule id given to a message eslint reports without one, such as a parsing error.
const NO_RULE: &str = "eslint";
/// How eslint's warning that it ignores a file starts, in eslint 8 and 9.
const IGNORED_FILE: &str = "File ignored ";

pub(super) fn reads(path: &str) -> bool {
    path.rsplit_once('.').is_some_and(|(_, extension)| {
        matches!(extension, "js" | "jsx" | "mjs" | "cjs" | "ts" | "tsx" | "mts" | "cts")
    })
}

/// Runs eslint once per file, from the folder of the `node_modules` it came from, or else the
/// worktree, so that it finds the configuration that applies there, and with the file's path
/// so that per-file settings and ignores apply. A file with no eslint above it and none on
/// the search path is not checked.
pub(super) fn check(job: &Job<'_>, targets: &[Target<'_>]) -> Result<Vec<Warning>, Reason> {
    let mut warnings = Vec::new();
    for target in targets {
        let mut command = match job.command_for(target.path) {
            Ok(command) => command,
            Err(Reason::NotInstalled) => continue,
            Err(reason) => return Err(reason),
        };
        let mut filename = OsString::from("--stdin-filename=");
        filename.push(job.worktree.join(target.path));
        command.args(["--format", "json", "--no-color", "--stdin"]).arg(filename);
        let ran = job.run(&mut command, Some(target.content))?;
        // 1 means it found problems; 2 means it could not lint, such as a broken config.
        if !matches!(ran.status.code(), Some(0 | 1)) {
            return Err(Reason::Failed { detail: failure_detail(ran.status, &ran.stderr) });
        }
        warnings.extend(parse(&ran.stdout, target.path)?);
    }
    Ok(warnings)
}

#[derive(Deserialize)]
struct FileResult {
    messages: Vec<Problem>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Problem {
    rule_id: Option<String>,
    severity: u8,
    message: String,
    line: Option<u32>,
    end_line: Option<u32>,
}

/// Reads `eslint --format json` on one file, whose absolute path eslint prints, so `path`
/// names it instead. A message with no line, such as the warning that eslint ignores the
/// file, is not about the code.
fn parse(stdout: &[u8], path: &str) -> Result<Vec<Warning>, Reason> {
    let results: Vec<FileResult> =
        serde_json::from_slice(stdout).map_err(|error| unparsable(&error))?;
    Ok(results
        .into_iter()
        .flat_map(|result| result.messages)
        .filter(|problem| !(problem.rule_id.is_none() && problem.message.starts_with(IGNORED_FILE)))
        .filter_map(|problem| {
            let start = problem.line?;
            Some(Warning {
                path: path.to_owned(),
                start,
                end: problem.end_line.unwrap_or(start),
                rule: problem.rule_id.unwrap_or_else(|| NO_RULE.to_owned()),
                message: problem.message,
                severity: match problem.severity {
                    2 => Severity::Error,
                    1 => Severity::Warning,
                    _ => Severity::Unrated,
                },
            })
        })
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// As eslint 9.39 prints a warning, an error and a parsing error, trimmed of `fix` and
    /// `suggestions`.
    const OUTPUT: &str = r#"[{"filePath":"/home/ana/shop/src/cart.js","messages":[
{"ruleId":"no-var","severity":1,"message":"Unexpected var, use let or const instead.","line":1,"column":1,"nodeType":"VariableDeclaration","messageId":"unexpectedVar","endLine":1,"endColumn":11},
{"ruleId":"no-unused-vars","severity":2,"message":"'a' is assigned a value but never used.","line":3,"column":5,"nodeType":"Identifier","messageId":"unusedVar","endLine":4,"endColumn":6},
{"ruleId":null,"nodeType":null,"fatal":true,"severity":2,"message":"Parsing error: Unexpected token =","line":7,"column":5}
],"suppressedMessages":[],"errorCount":2,"fatalErrorCount":1,"warningCount":1,"fixableErrorCount":0,"fixableWarningCount":1,"source":"var a = 1;\n","usedDeprecatedRules":[]}]"#;

    /// As eslint 9.39 prints a file its configuration ignores.
    const IGNORED: &str = r#"[{"filePath":"/home/ana/shop/dist/x.js","messages":[{"ruleId":null,"fatal":false,"severity":1,"message":"File ignored because of a matching ignore pattern. Use \"--no-ignore\" to disable file ignore settings or use \"--no-warn-ignored\" to suppress this warning.","nodeType":null}],"suppressedMessages":[],"errorCount":0,"warningCount":1,"fatalErrorCount":0,"fixableErrorCount":0,"fixableWarningCount":0,"usedDeprecatedRules":[]}]"#;

    #[test]
    fn reads_javascript_and_typescript_sources() {
        for path in ["a.js", "b.jsx", "c.mjs", "d.cjs", "e.ts", "f.tsx", "g.mts", "h.cts"] {
            assert!(reads(path), "{path}");
        }
        for path in ["a.json", "js", "a.js/readme.md", "a.vue", "a.d"] {
            assert!(!reads(path), "{path}");
        }
    }

    #[test]
    fn parses_each_message_with_its_rule_lines_and_severity() {
        let warnings = parse(OUTPUT.as_bytes(), "src/cart.js").unwrap();

        assert_eq!(
            warnings,
            [
                Warning {
                    path: "src/cart.js".to_owned(),
                    start: 1,
                    end: 1,
                    rule: "no-var".to_owned(),
                    message: "Unexpected var, use let or const instead.".to_owned(),
                    severity: Severity::Warning,
                },
                Warning {
                    path: "src/cart.js".to_owned(),
                    start: 3,
                    end: 4,
                    rule: "no-unused-vars".to_owned(),
                    message: "'a' is assigned a value but never used.".to_owned(),
                    severity: Severity::Error,
                },
                Warning {
                    path: "src/cart.js".to_owned(),
                    start: 7,
                    end: 7,
                    rule: "eslint".to_owned(),
                    message: "Parsing error: Unexpected token =".to_owned(),
                    severity: Severity::Error,
                },
            ]
        );
    }

    #[test]
    fn a_file_it_ignores_gives_no_warnings() {
        assert_eq!(parse(IGNORED.as_bytes(), "dist/x.js").unwrap(), []);
    }

    #[test]
    fn output_that_is_not_its_json_is_unreadable() {
        for stdout in [&b"Oops! Something went wrong!"[..], b"{}", br#"[{"messages": [{}]}]"#] {
            let reason = parse(stdout, "a.js").unwrap_err();

            assert!(matches!(reason, Reason::OutputUnreadable { .. }), "{reason:?}");
        }
    }
}
