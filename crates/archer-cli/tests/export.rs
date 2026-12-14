//! End-to-end checks of `archer export`, run against a database seeded through
//! `archer-core`.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::ffi::OsStr;
use std::fs;
use std::os::unix::fs::symlink;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use archer_core::finding::{
    self, Actor, Category, FindingId, MinConfidence, NewFinding, Origin, Pass, Severity, Stored,
    Threshold, Verdict,
};
use archer_core::queue::{self, Enqueued, NewJob, Priority, Request, Target};
use archer_core::store::Store;
use archer_core::time::Timestamp;
use serde_json::{Map, Value, json};
use tempfile::TempDir;

const COMMIT: &str = "9fceb02d0ae598e95dc970b74767f19372d61af8";
const MODEL: &str = "qwen2.5-coder:14b@sha256:abc";

/// A home, XDG directories and git repositories of its own for one test, removed when
/// dropped.
struct Sandbox {
    root: PathBuf,
    _dir: TempDir,
}

impl Sandbox {
    fn new(name: &str) -> Sandbox {
        let dir = tempfile::Builder::new().prefix(&format!("archer-x-{name}-")).tempdir().unwrap();
        let root = fs::canonicalize(dir.path()).unwrap();
        fs::create_dir(root.join("home")).unwrap();
        Sandbox { root, _dir: dir }
    }

    fn data_dir(&self) -> PathBuf {
        self.root.join("data").join("archer")
    }

    fn plain_dir(&self, name: &str) -> PathBuf {
        let dir = self.root.join(name);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn git_repo(&self, name: &str) -> PathBuf {
        let dir = self.plain_dir(name);
        let status = self.command("git", &dir).args(["init", "--quiet"]).status().unwrap();
        assert!(status.success(), "git init failed in {}", dir.display());
        dir
    }

    /// `program`, run in `dir`, seeing only this sandbox's home, XDG directories and
    /// repositories.
    fn command(&self, program: impl AsRef<OsStr>, dir: &Path) -> Command {
        let mut command = Command::new(program);
        command
            .current_dir(dir)
            .env("HOME", self.root.join("home"))
            .env("XDG_CONFIG_HOME", self.root.join("config"))
            .env("XDG_DATA_HOME", self.root.join("data"))
            .env("XDG_STATE_HOME", self.root.join("state"))
            .env("XDG_CACHE_HOME", self.root.join("cache"))
            .env("GIT_CEILING_DIRECTORIES", &self.root)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env_remove("GIT_DIR")
            .env_remove("GIT_WORK_TREE")
            .env_remove("GIT_COMMON_DIR")
            .env_remove("GIT_INDEX_FILE");
        command
    }

    fn archer(&self, dir: &Path, args: &[&str]) -> Output {
        self.command(env!("CARGO_BIN_EXE_archer"), dir).args(args).output().unwrap()
    }

    fn store(&self) -> Store {
        fs::create_dir_all(self.data_dir()).unwrap();
        Store::open(&self.data_dir().join("archer.db")).unwrap()
    }
}

/// Stores `findings` as found by one review of `worktree`, gated on the default
/// `delivery.min_severity` alone, and returns their ids.
fn seed(store: &mut Store, worktree: &Path, findings: &[NewFinding]) -> Vec<FindingId> {
    let now = Timestamp::now();
    let git_dir = fs::canonicalize(worktree.join(".git")).unwrap();
    let repo = queue::register_repo(store, &git_dir, now).unwrap();
    let job = NewJob {
        repo,
        worktree: worktree.to_path_buf(),
        target: Target::Commit(COMMIT.parse().unwrap()),
        priority: Priority::UserCommit,
        agent: None,
        session: None,
        transcript: None,
        requested: Request::Event,
    };
    let (Enqueued::New(job)
    | Enqueued::Requeued(job)
    | Enqueued::Merged(job)
    | Enqueued::Unchanged(job)
    | Enqueued::AlreadyDone(job)) = queue::enqueue(store, &job, now).unwrap();
    let origin = Origin {
        job,
        commit: Some(COMMIT.parse().unwrap()),
        model: MODEL.to_owned(),
        prompt_version: 1,
    };
    let min_confidence = MinConfidence::try_from(0.5).unwrap();
    let threshold = Threshold { min_severity: Severity::Medium, min_confidence };
    findings
        .iter()
        .map(|finding| {
            match finding::store(store, &origin, finding, &[], threshold, now).unwrap() {
                Stored::Inserted(id) => id,
                other => panic!("expected a new finding, got {other:?}"),
            }
        })
        .collect()
}

fn new_finding(
    path: &str,
    lines: (u32, u32),
    category: Category,
    severity: Severity,
    title: &str,
) -> NewFinding {
    NewFinding {
        path: path.to_owned(),
        line_start: lines.0,
        line_end: lines.1,
        pass: Pass::Correctness,
        category,
        severity,
        confidence: 0.8,
        title: title.to_owned(),
        body: format!("Why {title} matters."),
        evidence: format!("evidence of {title}"),
    }
}

fn refund() -> NewFinding {
    NewFinding {
        confidence: 0.82,
        body: "`amount` is compared with the order total.\nA partially captured order can be \
               refunded in full."
            .to_owned(),
        ..new_finding(
            "payments/refund.py",
            (88, 91),
            Category::Logic,
            Severity::High,
            "Refund can exceed the captured amount",
        )
    }
}

fn sql_injection() -> NewFinding {
    NewFinding {
        pass: Pass::Security,
        ..new_finding(
            "api/search.py",
            (12, 12),
            Category::Security,
            Severity::Critical,
            "Query is built from the request",
        )
    }
}

fn missing_test() -> NewFinding {
    new_finding(
        "payments/refund_test.py",
        (1, 3),
        Category::TestGap,
        Severity::Low,
        "Partial captures are not tested",
    )
}

fn reject(store: &mut Store, id: FindingId) {
    finding::resolve(
        store,
        id,
        Verdict::Rejected,
        "not reachable",
        Actor::User,
        None,
        Timestamp::now(),
    )
    .unwrap();
}

fn stdout(output: &Output) -> String {
    String::from_utf8(output.stdout.clone()).unwrap()
}

fn stderr(output: &Output) -> String {
    String::from_utf8(output.stderr.clone()).unwrap()
}

fn json(output: &Output) -> Value {
    assert!(output.status.success(), "{}", stderr(output));
    serde_json::from_slice(&output.stdout).unwrap()
}

fn object<'a>(value: &'a Value, what: &str) -> &'a Map<String, Value> {
    value.as_object().unwrap_or_else(|| panic!("{what} is not an object: {value}"))
}

fn array<'a>(value: &'a Value, what: &str) -> &'a Vec<Value> {
    value.as_array().unwrap_or_else(|| panic!("{what} is not an array: {value}"))
}

/// Fails unless `object` has every key in `required`, and no key that is neither required
/// nor in `optional`, so a misspelt SARIF property is caught.
fn assert_keys(object: &Map<String, Value>, what: &str, required: &[&str], optional: &[&str]) {
    for key in required {
        assert!(object.contains_key(*key), "{what} lacks {key}: {object:?}");
    }
    for key in object.keys() {
        assert!(
            required.contains(&key.as_str()) || optional.contains(&key.as_str()),
            "{what} has {key}, which SARIF does not define here"
        );
    }
}

/// Checks `log` against the properties SARIF 2.1.0 requires, the values it allows, and the
/// properties Archer is meant to fill.
fn assert_valid_sarif(log: &Value) {
    let log = object(log, "the log");
    assert_keys(log, "the log", &["version", "runs"], &["$schema"]);
    assert_eq!(log["version"], "2.1.0");
    assert_eq!(log["$schema"], "https://json.schemastore.org/sarif-2.1.0.json");
    let runs = array(&log["runs"], "runs");
    assert_eq!(runs.len(), 1);

    let run = object(&runs[0], "the run");
    assert_keys(run, "the run", &["tool", "results"], &[]);
    let tool = object(&run["tool"], "tool");
    assert_keys(tool, "tool", &["driver"], &[]);
    let driver = object(&tool["driver"], "the driver");
    assert_keys(driver, "the driver", &["name", "version", "rules"], &["informationUri"]);
    assert_eq!(driver["name"], "Archer");
    assert!(driver["version"].is_string());
    let rules = array(&driver["rules"], "rules");
    for rule in rules {
        let rule = object(rule, "a rule");
        assert_keys(rule, "a rule", &["id", "shortDescription"], &[]);
        assert!(rule["id"].is_string());
        let description = object(&rule["shortDescription"], "a shortDescription");
        assert_keys(description, "a shortDescription", &["text"], &[]);
        assert!(!description["text"].as_str().unwrap().is_empty());
    }

    for result in array(&run["results"], "results") {
        let result = object(result, "a result");
        assert_keys(
            result,
            "a result",
            &[
                "ruleId",
                "ruleIndex",
                "level",
                "message",
                "locations",
                "partialFingerprints",
                "properties",
            ],
            &[],
        );
        let index = usize::try_from(result["ruleIndex"].as_u64().unwrap()).unwrap();
        assert_eq!(rules[index]["id"], result["ruleId"], "ruleIndex points at another rule");
        assert!(["error", "warning", "note"].contains(&result["level"].as_str().unwrap()));
        let message = object(&result["message"], "a message");
        assert_keys(message, "a message", &["text"], &[]);
        assert!(message["text"].is_string());

        let locations = array(&result["locations"], "locations");
        assert_eq!(locations.len(), 1);
        let location = object(&locations[0], "a location");
        assert_keys(location, "a location", &["physicalLocation"], &[]);
        let physical = object(&location["physicalLocation"], "a physicalLocation");
        assert_keys(physical, "a physicalLocation", &["artifactLocation", "region"], &[]);
        let artifact = object(&physical["artifactLocation"], "an artifactLocation");
        assert_keys(artifact, "an artifactLocation", &["uri", "uriBaseId"], &[]);
        assert_eq!(artifact["uriBaseId"], "%SRCROOT%");
        let uri = artifact["uri"].as_str().unwrap();
        assert!(!uri.starts_with('/') && !uri.contains(['\\', ' ', '#', '?']), "{uri}");
        let region = object(&physical["region"], "a region");
        assert_keys(region, "a region", &["startLine", "endLine"], &[]);
        let start = region["startLine"].as_u64().unwrap();
        assert!(start >= 1 && region["endLine"].as_u64().unwrap() >= start);

        let fingerprints = object(&result["partialFingerprints"], "partialFingerprints");
        assert_keys(fingerprints, "partialFingerprints", &["archerFingerprint/v1"], &[]);
        assert_eq!(fingerprints["archerFingerprint/v1"].as_str().unwrap().len(), 64);
        let properties = object(&result["properties"], "properties");
        assert_keys(
            properties,
            "properties",
            &["id", "severity", "confidence", "pass", "state", "gate"],
            &[],
        );
    }
}

fn results(log: &Value) -> &Vec<Value> {
    array(&log["runs"][0]["results"], "results")
}

fn rule_ids(log: &Value) -> Vec<&str> {
    array(&log["runs"][0]["tool"]["driver"]["rules"], "rules")
        .iter()
        .map(|rule| rule["id"].as_str().unwrap())
        .collect()
}

#[test]
fn findings_become_results_with_rules_only_for_their_categories() {
    let sandbox = Sandbox::new("results");
    let repo = sandbox.git_repo("shop");
    let mut store = sandbox.store();
    let ids = seed(&mut store, &repo, &[refund(), sql_injection(), missing_test()]);

    let log = json(&sandbox.archer(&repo, &["export", "--sarif"]));

    assert_valid_sarif(&log);
    assert_eq!(rule_ids(&log), ["logic", "security", "test_gap"]);
    let driver = &log["runs"][0]["tool"]["driver"];
    assert_eq!(driver["informationUri"], "https://github.com/ArshanKaudinya/archer");
    let results = results(&log);
    let levels: Vec<&str> = results.iter().map(|r| r["level"].as_str().unwrap()).collect();
    assert_eq!(levels, ["error", "error", "note"]);
    let refund = results.iter().find(|r| r["ruleId"] == "logic").unwrap();
    assert_eq!(
        refund["message"]["text"],
        "Refund can exceed the captured amount\n\n`amount` is compared with the order total.\nA \
         partially captured order can be refunded in full."
    );
    let location = &refund["locations"][0]["physicalLocation"];
    assert_eq!(location["artifactLocation"]["uri"], "payments/refund.py");
    assert_eq!(location["region"], json!({ "startLine": 88, "endLine": 91 }));
    let stored = finding::get(&store, ids[0]).unwrap().unwrap();
    assert_eq!(
        refund["partialFingerprints"]["archerFingerprint/v1"],
        stored.fingerprint.to_string()
    );
    assert_eq!(
        refund["properties"],
        json!({
            "id": ids[0].to_string().parse::<u64>().unwrap(),
            "severity": "high",
            "confidence": 0.82,
            "pass": "correctness",
            "state": "open",
            "gate": "deliver",
        })
    );
}

#[test]
fn the_same_findings_export_to_the_same_bytes() {
    let sandbox = Sandbox::new("deterministic");
    let repo = sandbox.git_repo("shop");
    let mut store = sandbox.store();
    seed(&mut store, &repo, &[refund(), sql_injection(), missing_test()]);

    let first = sandbox.archer(&repo, &["export", "--sarif"]);
    let second = sandbox.archer(&repo, &["export", "--sarif"]);

    assert!(first.status.success(), "{}", stderr(&first));
    assert_eq!(first.stdout, second.stdout);
}

#[test]
fn an_empty_export_is_a_valid_log_with_no_results() {
    let sandbox = Sandbox::new("empty");
    let repo = sandbox.git_repo("shop");

    let without_database = json(&sandbox.archer(&repo, &["export", "--sarif"]));
    sandbox.store();
    let without_findings = json(&sandbox.archer(&repo, &["export", "--sarif"]));

    for log in [&without_database, &without_findings] {
        assert_valid_sarif(log);
        assert!(results(log).is_empty());
        assert!(rule_ids(log).is_empty());
    }
}

#[test]
fn export_picks_findings_as_archer_findings_does() {
    let sandbox = Sandbox::new("selection");
    let repo = sandbox.git_repo("shop");
    let mut store = sandbox.store();
    let ids = seed(&mut store, &repo, &[refund(), sql_injection()]);
    reject(&mut store, ids[1]);

    let default = json(&sandbox.archer(&repo, &["export", "--sarif"]));
    let all = json(&sandbox.archer(&repo, &["export", "--sarif", "--all"]));
    let rejected = json(&sandbox.archer(&repo, &["export", "--sarif", "--state", "rejected"]));

    let titles = |log: &Value| -> Vec<String> {
        results(log)
            .iter()
            .map(|r| r["message"]["text"].as_str().unwrap().lines().next().unwrap().to_owned())
            .collect()
    };
    assert_eq!(titles(&default), ["Refund can exceed the captured amount"]);
    assert_eq!(
        titles(&all),
        ["Query is built from the request", "Refund can exceed the captured amount"]
    );
    assert_eq!(titles(&rejected), ["Query is built from the request"]);
    assert_eq!(results(&rejected)[0]["properties"]["state"], "rejected");
}

#[test]
fn findings_of_other_repositories_are_left_out() {
    let sandbox = Sandbox::new("other-repo");
    let shop = sandbox.git_repo("shop");
    let blog = sandbox.git_repo("blog");
    let mut store = sandbox.store();
    seed(&mut store, &shop, &[refund()]);
    seed(&mut store, &blog, &[sql_injection()]);

    let log = json(&sandbox.archer(&shop, &["export", "--sarif"]));

    assert_eq!(rule_ids(&log), ["logic"]);
    assert_eq!(results(&log).len(), 1);
}

#[test]
fn paths_are_uri_references_and_model_text_has_no_terminal_escapes() {
    let sandbox = Sandbox::new("escapes");
    let repo = sandbox.git_repo("shop");
    let mut store = sandbox.store();
    seed(
        &mut store,
        &repo,
        &[NewFinding {
            body: "Line one\n\tindented \u{1b}[2J".to_owned(),
            ..new_finding(
                "my docs/naïve #1?.md",
                (3, 3),
                Category::Rule,
                Severity::Medium,
                "Looks \u{1b}[31mred",
            )
        }],
    );

    let log = json(&sandbox.archer(&repo, &["export", "--sarif"]));

    assert_valid_sarif(&log);
    let result = &results(&log)[0];
    assert_eq!(
        result["locations"][0]["physicalLocation"]["artifactLocation"]["uri"],
        "my%20docs/na%C3%AFve%20%231%3F.md"
    );
    assert_eq!(
        result["message"]["text"],
        "Looks \\u{001B}[31mred\n\nLine one\n\tindented \\u{001B}[2J"
    );
}

#[test]
fn output_replaces_the_file_whole_and_says_how_many_it_wrote() {
    let sandbox = Sandbox::new("output");
    let repo = sandbox.git_repo("shop");
    let mut store = sandbox.store();
    seed(&mut store, &repo, &[refund(), sql_injection()]);
    fs::write(
        repo.join("archer.sarif"),
        "an older, much longer export than this one will be\n".repeat(500),
    )
    .unwrap();

    let written = sandbox.archer(&repo, &["export", "--sarif", "--output", "archer.sarif"]);
    let printed = sandbox.archer(&repo, &["export", "--sarif"]);

    assert!(written.status.success(), "{}", stderr(&written));
    assert_eq!(stdout(&written), "Wrote 2 findings to archer.sarif\n");
    let file = fs::read(repo.join("archer.sarif")).unwrap();
    assert_eq!(file, printed.stdout);
    let mut names: Vec<_> = fs::read_dir(&repo)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect();
    names.sort();
    assert_eq!(names, [".git", "archer.sarif"], "a temporary file was left behind");
}

#[test]
fn output_keeps_the_permission_bits_of_the_file_it_replaces() {
    use std::os::unix::fs::PermissionsExt;

    let sandbox = Sandbox::new("permissions");
    let repo = sandbox.git_repo("shop");
    let mut store = sandbox.store();
    seed(&mut store, &repo, &[refund()]);
    let private = repo.join("private.sarif");
    fs::write(&private, "old").unwrap();
    fs::set_permissions(&private, fs::Permissions::from_mode(0o600)).unwrap();

    let written = sandbox.archer(&repo, &["export", "--sarif", "--output", "private.sarif"]);

    assert!(written.status.success(), "{}", stderr(&written));
    assert_ne!(fs::read_to_string(&private).unwrap(), "old");
    assert_eq!(fs::metadata(&private).unwrap().permissions().mode() & 0o7777, 0o600);
}

#[test]
fn output_counts_one_finding_in_the_singular() {
    let sandbox = Sandbox::new("singular");
    let repo = sandbox.git_repo("shop");
    let mut store = sandbox.store();
    seed(&mut store, &repo, &[refund()]);
    let reports = sandbox.plain_dir("reports");

    let written = sandbox.archer(
        &repo,
        &["export", "--sarif", "--output", reports.join("shop.sarif").to_str().unwrap()],
    );

    assert!(written.status.success(), "{}", stderr(&written));
    assert!(stdout(&written).starts_with("Wrote 1 finding to "), "{}", stdout(&written));
    assert_valid_sarif(
        &serde_json::from_slice(&fs::read(reports.join("shop.sarif")).unwrap()).unwrap(),
    );
}

#[test]
fn output_refuses_a_symbolic_link_and_leaves_both_ends_alone() {
    let sandbox = Sandbox::new("symlink");
    let repo = sandbox.git_repo("shop");
    let mut store = sandbox.store();
    seed(&mut store, &repo, &[refund()]);
    let precious = sandbox.root.join("precious.txt");
    fs::write(&precious, "keep me").unwrap();
    symlink(&precious, repo.join("archer.sarif")).unwrap();

    let refused = sandbox.archer(&repo, &["export", "--sarif", "--output", "archer.sarif"]);

    assert_eq!(refused.status.code(), Some(1));
    assert!(stderr(&refused).contains("archer.sarif is a symbolic link"), "{}", stderr(&refused));
    assert!(stdout(&refused).is_empty());
    assert_eq!(fs::read_to_string(&precious).unwrap(), "keep me");
    assert!(fs::symlink_metadata(repo.join("archer.sarif")).unwrap().is_symlink());
}

#[test]
fn output_refuses_a_directory() {
    let sandbox = Sandbox::new("directory");
    let repo = sandbox.git_repo("shop");
    let reports = sandbox.plain_dir("shop/reports");

    let refused = sandbox.archer(&repo, &["export", "--sarif", "--output", "reports"]);

    assert_eq!(refused.status.code(), Some(1));
    assert!(stderr(&refused).contains("reports is a directory"), "{}", stderr(&refused));
    assert_eq!(fs::read_dir(&reports).unwrap().count(), 0);
}

#[test]
fn json_without_output_prints_the_log_itself() {
    let sandbox = Sandbox::new("json-stdout");
    let repo = sandbox.git_repo("shop");
    let mut store = sandbox.store();
    seed(&mut store, &repo, &[refund()]);

    let plain = sandbox.archer(&repo, &["export", "--sarif"]);
    let with_json = sandbox.archer(&repo, &["export", "--sarif", "--json"]);

    assert!(with_json.status.success(), "{}", stderr(&with_json));
    assert_eq!(with_json.stdout, plain.stdout);
}

#[test]
fn json_with_output_prints_the_path_and_the_count() {
    let sandbox = Sandbox::new("json-file");
    let repo = sandbox.git_repo("shop");
    let mut store = sandbox.store();
    seed(&mut store, &repo, &[refund(), missing_test()]);

    let written =
        json(&sandbox.archer(&repo, &["export", "--sarif", "--output", "out.sarif", "--json"]));

    assert_eq!(written, json!({ "v": 1, "path": "out.sarif", "results": 2 }));
    assert_valid_sarif(
        &serde_json::from_slice(&fs::read(repo.join("out.sarif")).unwrap()).unwrap(),
    );
}

#[test]
fn export_outside_a_repository_fails() {
    let sandbox = Sandbox::new("outside");
    let elsewhere = sandbox.plain_dir("elsewhere");

    let refused = sandbox.archer(&elsewhere, &["export", "--sarif"]);
    let refused_json = sandbox.archer(&elsewhere, &["export", "--sarif", "--json"]);

    assert_eq!(refused.status.code(), Some(1));
    assert!(stderr(&refused).contains("not in a git repository"), "{}", stderr(&refused));
    assert_eq!(refused_json.status.code(), Some(1));
    let error: Value = serde_json::from_slice(&refused_json.stdout).unwrap();
    assert!(error["error"]["message"].as_str().unwrap().contains("not in a git repository"));
}

#[test]
fn a_format_is_required() {
    let sandbox = Sandbox::new("no-format");
    let repo = sandbox.git_repo("shop");

    let refused = sandbox.archer(&repo, &["export"]);

    assert_eq!(refused.status.code(), Some(2));
    assert!(stderr(&refused).contains("--sarif"), "{}", stderr(&refused));
}
