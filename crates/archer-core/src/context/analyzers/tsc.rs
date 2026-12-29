//! tsc, the TypeScript compiler, run once for each project that holds a changed file. It
//! checks the whole project from the worktree, and runs `node_modules` code, so it runs only
//! when the repository is trusted and the worktree matches the code under review.

use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::Read;
use std::os::unix::ffi::OsStrExt;
use std::path::Path;

use serde::Deserialize;

use super::{
    Job, Reason, Severity, Target, Warning, failure_detail, folders_containing, is_regular_file,
    parent_folder, repository_path,
};

const CONFIG: &str = "tsconfig.json";
/// The most indented lines kept after a message, which tsc prints for a chain of reasons.
const MAX_CONTINUATION_LINES: usize = 8;
/// The most projects the references of a `tsconfig.json` are followed to.
const MAX_REFERENCES: usize = 8;
/// A `tsconfig.json` larger than this is not read.
const MAX_CONFIG_BYTES: u64 = 1 << 20;
/// The error on importing from a referenced project that was not built. It is about the state
/// of the worktree, not about the code.
const REFERENCE_NOT_BUILT: &str = "TS6305";

pub(super) fn reads(path: &str) -> bool {
    path.rsplit_once('.')
        .is_some_and(|(_, extension)| matches!(extension, "ts" | "tsx" | "mts" | "cts"))
}

/// Runs `tsc --noEmit` once for each project that holds a changed file, from the project's
/// folder, so the paths it prints are relative to it. Its incremental build information,
/// which it would otherwise write into the worktree, goes to Archer's cache.
pub(super) fn check(job: &Job<'_>, targets: &[Target<'_>]) -> Result<Vec<Warning>, Reason> {
    let mut nearest: BTreeMap<&str, &str> = BTreeMap::new();
    for target in targets {
        if let Some(folder) = project_of(job.worktree, target.path) {
            nearest.entry(folder).or_insert(target.path);
        }
    }
    // Each config, with a changed file whose `node_modules` provides tsc for it.
    let mut configs: BTreeMap<String, &str> = BTreeMap::new();
    for (folder, file) in nearest {
        for config in projects(job.worktree, &in_folder(folder, CONFIG))? {
            configs.entry(config).or_insert(file);
        }
    }
    if configs.is_empty() {
        return Ok(Vec::new());
    }
    let build_info = job.cache_folder("tsc")?;
    let mut warnings = Vec::new();
    for (config, file) in configs {
        let mut command = match job.command_for(file) {
            Ok(command) => command,
            Err(Reason::NotInstalled) => continue,
            Err(reason) => return Err(reason),
        };
        let project = parent_folder(&config).unwrap_or_default();
        let config_path = job.worktree.join(&config);
        let hash = blake3::hash(config_path.as_os_str().as_bytes());
        command
            .current_dir(job.worktree.join(project))
            .args(["--noEmit", "--pretty", "false", "--incremental", "--tsBuildInfoFile"])
            .arg(build_info.join(format!("{}.tsbuildinfo", hash.to_hex())))
            .arg("-p")
            .arg(config_path);
        let ran = job.run(&mut command, None)?;
        let diagnostics = parse(&ran.stdout);
        // 2 means it found errors. 1 means that it could not check, as with a broken config,
        // or that it repeats from its build information the errors of an unchanged project.
        let checked = match ran.status.code() {
            Some(0) => true,
            Some(1) => diagnostics.iter().any(|diagnostic| {
                Path::new(&diagnostic.path).extension().is_none_or(|extension| extension != "json")
            }),
            Some(2) => !diagnostics.is_empty(),
            _ => false,
        };
        if !checked {
            let printed =
                if ran.stderr.trim_ascii().is_empty() { &ran.stdout } else { &ran.stderr };
            return Err(Reason::Failed { detail: failure_detail(ran.status, printed) });
        }
        let about_code = diagnostics.into_iter().filter(|d| d.code != REFERENCE_NOT_BUILT);
        warnings.extend(about_code.filter_map(|diagnostic| {
            Some(Warning {
                path: repository_path(job.worktree, project, &diagnostic.path)?,
                start: diagnostic.line,
                end: diagnostic.line,
                rule: diagnostic.code,
                message: diagnostic.message,
                severity: Severity::Error,
            })
        }));
    }
    Ok(warnings)
}

/// The folder, relative to the worktree, of the `tsconfig.json` nearest to `path`: in its own
/// folder or the closest one above it, up to the worktree's root. A config that is a symbolic
/// link, or not a regular file, is not used.
fn project_of<'a>(worktree: &Path, path: &'a str) -> Option<&'a str> {
    folders_containing(path).find(|folder| is_regular_file(&worktree.join(folder).join(CONFIG)))
}

fn in_folder(folder: &str, name: &str) -> String {
    if folder.is_empty() { name.to_owned() } else { format!("{folder}/{name}") }
}

/// The configs to check for the project whose config is `config`, relative to the worktree:
/// `config`, for which tsc checks its own files and nothing if it has none, as in a
/// solution-style config such as Vite's, and the projects it references. References are
/// followed one level deep, to at most [`MAX_REFERENCES`] configs, each a regular file inside
/// the worktree.
fn projects(worktree: &Path, config: &str) -> Result<Vec<String>, Reason> {
    let unreadable = |why: String| Reason::Failed {
        detail: format!("Archer could not read the TypeScript config {config}: {why}"),
    };
    let text = read_config(&worktree.join(config)).map_err(unreadable)?;
    let parsed: Config =
        serde_json::from_str(&strip_jsonc(&text)).map_err(|error| unreadable(error.to_string()))?;
    let folder = parent_folder(config).unwrap_or_default();
    let referenced = parsed.references.iter().take(MAX_REFERENCES).map(|reference| {
        referenced_config(worktree, folder, &reference.path).ok_or_else(|| {
            unreadable(format!(
                "its reference {:?} is not a config file inside the worktree",
                reference.path
            ))
        })
    });
    std::iter::once(Ok(config.to_owned())).chain(referenced).collect()
}

/// The config a reference names, as a path relative to `folder`, or to a folder holding a
/// `tsconfig.json`, if it resolves to a regular file inside the worktree.
fn referenced_config(worktree: &Path, folder: &str, reference: &str) -> Option<String> {
    let mut config = repository_path(worktree, folder, reference)?;
    if fs::symlink_metadata(worktree.join(&config)).is_ok_and(|metadata| metadata.is_dir()) {
        config = in_folder(&config, CONFIG);
    }
    let resolved = fs::canonicalize(worktree.join(&config)).ok()?;
    (resolved.starts_with(worktree) && is_regular_file(&worktree.join(&config))).then_some(config)
}

#[derive(Deserialize)]
struct Config {
    #[serde(default)]
    references: Vec<Reference>,
}

#[derive(Deserialize)]
struct Reference {
    path: String,
}

fn read_config(path: &Path) -> Result<String, String> {
    if !is_regular_file(path) {
        return Err("it is not a regular file".to_owned());
    }
    let mut bytes = Vec::new();
    File::open(path)
        .and_then(|file| file.take(MAX_CONFIG_BYTES + 1).read_to_end(&mut bytes))
        .map_err(|error| error.to_string())?;
    if bytes.len() as u64 > MAX_CONFIG_BYTES {
        return Err(format!("it is larger than {} MiB", MAX_CONFIG_BYTES >> 20));
    }
    let text = String::from_utf8(bytes).map_err(|_| "it is not UTF-8".to_owned())?;
    Ok(text.strip_prefix('\u{feff}').map(str::to_owned).unwrap_or(text))
}

/// `text`, which tsconfig reads as JSON with comments and trailing commas, as plain JSON.
/// Text inside strings is kept as it is.
fn strip_jsonc(text: &str) -> String {
    strip_trailing_commas(&strip_comments(text))
}

fn strip_comments(text: &str) -> String {
    let mut plain = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    let mut in_string = false;
    while let Some(c) = chars.next() {
        if in_string {
            plain.push(c);
            match c {
                '\\' => plain.extend(chars.next()),
                '"' => in_string = false,
                _ => {}
            }
            continue;
        }
        match (c, chars.peek()) {
            ('/', Some('/')) => while chars.next_if(|&next| next != '\n').is_some() {},
            ('/', Some('*')) => {
                chars.next();
                let mut last = ' ';
                for next in chars.by_ref() {
                    if last == '*' && next == '/' {
                        break;
                    }
                    last = next;
                }
                plain.push(' ');
            }
            _ => {
                in_string = c == '"';
                plain.push(c);
            }
        }
    }
    plain
}

fn strip_trailing_commas(text: &str) -> String {
    let mut plain = String::with_capacity(text.len());
    let mut in_string = false;
    let mut escaped = false;
    for (at, c) in text.char_indices() {
        if in_string {
            if escaped {
                escaped = false;
            } else if c == '\\' {
                escaped = true;
            } else if c == '"' {
                in_string = false;
            }
        } else if c == '"' {
            in_string = true;
        } else if c == ','
            && text.get(at + 1..).is_some_and(|rest| rest.trim_start().starts_with(['}', ']']))
        {
            continue;
        }
        plain.push(c);
    }
    plain
}

/// One error as tsc prints it with `--pretty false`.
#[derive(Debug, PartialEq, Eq)]
struct Diagnostic {
    /// As tsc printed it: relative to its working folder, or absolute.
    path: String,
    line: u32,
    code: String,
    message: String,
}

/// Reads the lines `path(line,col): error TSnnnn: message`, each followed by any indented
/// lines that continue it. Errors not about a file, such as a missing type library, are
/// left out.
fn parse(stdout: &[u8]) -> Vec<Diagnostic> {
    let stdout = String::from_utf8_lossy(stdout);
    let mut diagnostics: Vec<Diagnostic> = Vec::new();
    // How many more indented lines may continue the last error: none after other lines.
    let mut room = 0;
    for line in stdout.lines() {
        if line.starts_with(' ') {
            if let Some(diagnostic) = diagnostics.last_mut().filter(|_| room > 0) {
                diagnostic.message.push(' ');
                diagnostic.message.push_str(line.trim());
                room -= 1;
            }
            continue;
        }
        match parse_line(line) {
            Some(diagnostic) => {
                diagnostics.push(diagnostic);
                room = MAX_CONTINUATION_LINES;
            }
            None => room = 0,
        }
    }
    diagnostics
}

fn parse_line(line: &str) -> Option<Diagnostic> {
    let (location, rest) = line.split_once("): error TS")?;
    let (path, position) = location.rsplit_once('(')?;
    let (line, _column) = position.split_once(',')?;
    let (number, message) = rest.split_once(": ")?;
    if path.is_empty() || number.is_empty() || !number.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    Some(Diagnostic {
        path: path.to_owned(),
        line: line.parse().ok()?,
        code: format!("TS{number}"),
        message: message.to_owned(),
    })
}

#[cfg(test)]
mod tests {
    use std::fs;

    use tempfile::TempDir;

    use super::*;

    /// As tsc 5.9 prints two errors, the second with a chain of reasons, and an error that
    /// is not about a file.
    const OUTPUT: &str = "src/a.ts(1,7): error TS2322: Type 'string' is not assignable to type 'number'.
src/a.ts(3,3): error TS2345: Argument of type '{ b: number; }' is not assignable to parameter of type '{ b: string; }'.
  Types of property 'b' are incompatible.
    Type 'number' is not assignable to type 'string'.
error TS2688: Cannot find type definition file for 'node'.
  The file is in the program because:
/home/ana/shop/lib/b.ts(12,1): error TS1005: ';' expected.
";

    #[test]
    fn reads_typescript_sources_only() {
        for path in ["a.ts", "b.tsx", "c.mts", "d.cts", "types/e.d.ts"] {
            assert!(reads(path), "{path}");
        }
        for path in ["a.js", "ts", "a.ts/readme.md", "a.json"] {
            assert!(!reads(path), "{path}");
        }
    }

    #[test]
    fn parses_errors_with_their_continuation_lines() {
        let diagnostics = parse(OUTPUT.as_bytes());

        assert_eq!(
            diagnostics,
            [
                Diagnostic {
                    path: "src/a.ts".to_owned(),
                    line: 1,
                    code: "TS2322".to_owned(),
                    message: "Type 'string' is not assignable to type 'number'.".to_owned(),
                },
                Diagnostic {
                    path: "src/a.ts".to_owned(),
                    line: 3,
                    code: "TS2345".to_owned(),
                    message: "Argument of type '{ b: number; }' is not assignable to parameter \
                              of type '{ b: string; }'. Types of property 'b' are incompatible. \
                              Type 'number' is not assignable to type 'string'."
                        .to_owned(),
                },
                Diagnostic {
                    path: "/home/ana/shop/lib/b.ts".to_owned(),
                    line: 12,
                    code: "TS1005".to_owned(),
                    message: "';' expected.".to_owned(),
                },
            ]
        );
    }

    #[test]
    fn continuation_lines_are_capped() {
        let indented = "  more\n".repeat(20);
        let diagnostics = parse(format!("a.ts(1,1): error TS1: first\n{indented}").as_bytes());

        assert_eq!(diagnostics[0].message, format!("first{}", " more".repeat(8)));
    }

    #[test]
    fn lines_that_are_not_errors_are_skipped() {
        for line in [
            "Found 2 errors.",
            "a.ts(x,1): error TS1: m",
            "a.ts(1,1): error TSx: m",
            "(1,1): error TS1: m",
        ] {
            assert_eq!(parse(line.as_bytes()), [], "{line}");
        }
    }

    #[test]
    fn the_nearest_config_above_a_file_is_its_project() {
        let worktree = TempDir::new().unwrap();
        let root = worktree.path();
        fs::create_dir_all(root.join("web/src/deep")).unwrap();
        fs::create_dir_all(root.join("api")).unwrap();
        fs::write(root.join(CONFIG), "{}").unwrap();
        fs::write(root.join("web").join(CONFIG), "{}").unwrap();
        std::os::unix::fs::symlink(root.join(CONFIG), root.join("api").join(CONFIG)).unwrap();

        assert_eq!(project_of(root, "web/src/deep/a.ts"), Some("web"));
        assert_eq!(project_of(root, "web/b.ts"), Some("web"));
        assert_eq!(project_of(root, "api/c.ts"), Some(""));
        assert_eq!(project_of(root, "d.ts"), Some(""));
        fs::remove_file(root.join(CONFIG)).unwrap();
        assert_eq!(project_of(root, "d.ts"), None);
    }

    #[test]
    fn jsonc_comments_and_trailing_commas_are_taken_out_but_not_from_strings() {
        let text = r#"{
  // a line comment, with "quotes"
  "compilerOptions": { "paths": { "@/*": ["./src/*",], }, /* block, ] */ },
  "include": ["a//b", "c/*d*/", "e\"//f", ",]", "g\\"], // done
  "files": [/* none */],
  "references": [{ "path": "./app" }, /*
     spans lines */ { "path": "./node" },],
}"#;

        let plain: serde_json::Value = serde_json::from_str(&strip_jsonc(text)).unwrap();

        assert_eq!(
            plain,
            serde_json::json!({
                "compilerOptions": { "paths": { "@/*": ["./src/*"] } },
                "include": ["a//b", "c/*d*/", "e\"//f", ",]", "g\\"],
                "files": [],
                "references": [{ "path": "./app" }, { "path": "./node" }],
            })
        );
    }

    #[test]
    fn an_unterminated_comment_runs_to_the_end() {
        assert_eq!(strip_jsonc("{} /* open"), "{}  ");
        assert_eq!(strip_jsonc("{} // open"), "{} ");
    }

    #[test]
    fn a_config_is_checked_with_the_projects_it_references() {
        let worktree = TempDir::new().unwrap();
        let root = fs::canonicalize(worktree.path()).unwrap();
        fs::create_dir_all(root.join("web/node")).unwrap();
        fs::write(
            root.join("web").join(CONFIG),
            r#"{ "files": [], // solution
  "references": [{ "path": "./tsconfig.app.json" }, { "path": "node" },], }"#,
        )
        .unwrap();
        fs::write(root.join("web/tsconfig.app.json"), "{}").unwrap();
        fs::write(root.join("web/node").join(CONFIG), "{}").unwrap();
        fs::write(root.join(CONFIG), "{ /* plain */ }").unwrap();

        assert_eq!(
            projects(&root, "web/tsconfig.json").unwrap(),
            ["web/tsconfig.json", "web/tsconfig.app.json", "web/node/tsconfig.json"]
        );
        assert_eq!(projects(&root, "tsconfig.json").unwrap(), ["tsconfig.json"]);
    }

    #[test]
    fn a_reference_out_of_the_worktree_or_an_unreadable_config_is_a_failure() {
        let worktree = TempDir::new().unwrap();
        let root = fs::canonicalize(worktree.path()).unwrap();
        let elsewhere = TempDir::new().unwrap();
        fs::write(elsewhere.path().join(CONFIG), "{}").unwrap();
        std::os::unix::fs::symlink(elsewhere.path(), root.join("linked")).unwrap();
        for (references, why) in [
            (r#"[{"path": "../outside"}]"#, "../outside"),
            (r#"[{"path": "./linked"}]"#, "./linked"),
            (r#"[{"path": "./missing.json"}]"#, "./missing.json"),
        ] {
            fs::write(root.join(CONFIG), format!(r#"{{"references": {references}}}"#)).unwrap();

            let Err(Reason::Failed { detail }) = projects(&root, CONFIG) else {
                panic!("{references}");
            };

            assert!(detail.contains(why) && detail.contains("tsconfig.json"), "{detail}");
        }
        fs::write(root.join(CONFIG), "{ not json").unwrap();
        let Err(Reason::Failed { detail }) = projects(&root, CONFIG) else {
            panic!("broken config");
        };
        assert!(detail.contains("could not read the TypeScript config tsconfig.json"), "{detail}");
    }

    #[test]
    fn references_are_followed_to_at_most_eight_projects() {
        let worktree = TempDir::new().unwrap();
        let root = fs::canonicalize(worktree.path()).unwrap();
        let references: Vec<_> = (0..12)
            .map(|n| {
                fs::write(root.join(format!("p{n}.json")), "{}").unwrap();
                format!(r#"{{"path": "p{n}.json"}}"#)
            })
            .collect();
        fs::write(root.join(CONFIG), format!(r#"{{"references": [{}]}}"#, references.join(",")))
            .unwrap();

        assert_eq!(projects(&root, CONFIG).unwrap().len(), 1 + MAX_REFERENCES);
    }
}
