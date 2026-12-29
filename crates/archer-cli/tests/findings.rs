//! End-to-end checks of `archer findings`, `show`, `resolve` and `snooze`, run against a
//! database seeded through `archer-core`.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::ffi::OsStr;
use std::fs;
use std::io::{BufRead, BufReader, Read};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

use archer_core::agent::Agent;
use archer_core::deliver::{self, Claim, Push};
use archer_core::finding::{
    self, Actor, Category, FindingId, MinConfidence, NewFinding, Origin, Pass, Severity, State,
    Stored, Threshold, Verdict,
};
use archer_core::git::Repo;
use archer_core::queue::{self, Enqueued, NewJob, Priority, Request, Target};
use archer_core::store::Store;
use archer_core::time::Timestamp;
use serde_json::{Value, json};
use tempfile::TempDir;

const COMMIT: &str = "9fceb02d0ae598e95dc970b74767f19372d61af8";
const MODEL: &str = "qwen2.5-coder:14b@sha256:abc";
const DAY_MS: i64 = 24 * 60 * 60 * 1000;

/// A home, XDG directories and git repositories of its own for one test, removed when
/// dropped.
struct Sandbox {
    root: PathBuf,
    _dir: TempDir,
}

impl Sandbox {
    fn new(name: &str) -> Sandbox {
        let dir = tempfile::Builder::new().prefix(&format!("archer-f-{name}-")).tempdir().unwrap();
        let root = fs::canonicalize(dir.path()).unwrap();
        fs::create_dir(root.join("home")).unwrap();
        Sandbox { root, _dir: dir }
    }

    fn data_dir(&self) -> PathBuf {
        self.root.join("data").join("archer")
    }

    fn database(&self) -> PathBuf {
        self.data_dir().join("archer.db")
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
        Store::open(&self.database()).unwrap()
    }
}

/// What `archer findings` prints in a repository Archer is not installed in.
const NO_REVIEWS: &str =
    "No reviews of this repository yet.\nRun `archer init` here so commits are reviewed.\n";

/// Stores `findings` as found by one finished review of `worktree`, gated on the default
/// `delivery.min_severity` alone, and returns their ids.
fn seed(store: &mut Store, worktree: &Path, findings: &[NewFinding]) -> Vec<FindingId> {
    seed_at(store, worktree, COMMIT, findings)
}

/// Like [`seed`], as found in `commit`.
fn seed_at(
    store: &mut Store,
    worktree: &Path,
    commit: &str,
    findings: &[NewFinding],
) -> Vec<FindingId> {
    let now = Timestamp::now();
    let git_dir = Repo::discover(worktree).unwrap().common_dir().to_owned();
    let repo = queue::register_repo(store, &git_dir, now).unwrap();
    let job = NewJob {
        repo,
        worktree: worktree.to_path_buf(),
        target: Target::Commit(commit.parse().unwrap()),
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
        commit: Some(commit.parse().unwrap()),
        model: MODEL.to_owned(),
        prompt_version: 1,
    };
    let min_confidence = MinConfidence::try_from(0.5).unwrap();
    let threshold = Threshold { min_severity: Severity::Medium, min_confidence };
    let ids = findings
        .iter()
        .map(|finding| {
            match finding::store(store, &origin, finding, &[], threshold, now).unwrap() {
                Stored::Inserted(id) => id,
                other => panic!("expected a new finding, got {other:?}"),
            }
        })
        .collect();
    if let Some(claimed) = queue::claim_next(store, now).unwrap() {
        queue::complete(store, claimed.id, now).unwrap();
    }
    ids
}

fn new_finding(path: &str, lines: (u32, u32), severity: Severity, title: &str) -> NewFinding {
    NewFinding {
        path: path.to_owned(),
        line_start: lines.0,
        line_end: lines.1,
        pass: Pass::Correctness,
        category: Category::Logic,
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
        evidence: "if amount <= order.total:\n    refund(amount)".to_owned(),
        ..new_finding(
            "payments/refund.py",
            (88, 91),
            Severity::High,
            "Refund can exceed the captured amount",
        )
    }
}

fn rate_limit() -> NewFinding {
    new_finding("api/routes.py", (142, 150), Severity::Medium, "New endpoint has no rate limit")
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

fn state_of(store: &Store, id: FindingId) -> State {
    finding::get(store, id).unwrap().unwrap().state
}

fn stdout(output: &Output) -> String {
    String::from_utf8(output.stdout.clone()).unwrap()
}

fn stderr(output: &Output) -> String {
    String::from_utf8(output.stderr.clone()).unwrap()
}

fn json(output: &Output) -> Value {
    serde_json::from_slice(&output.stdout).unwrap()
}

#[test]
fn listing_aligns_columns_and_marks_states_other_than_open_and_report_only_findings() {
    let sandbox = Sandbox::new("aligned");
    let repo = sandbox.git_repo("shop");
    let mut store = sandbox.store();
    let ids = seed(
        &mut store,
        &repo,
        &[
            new_finding(
                "payments/refund.py",
                (88, 88),
                Severity::High,
                "Refund can exceed the captured amount",
            ),
            rate_limit(),
            new_finding(
                "auth/token.rs",
                (7, 7),
                Severity::Critical,
                "Token is compared in non-constant time",
            ),
            new_finding("lib.rs", (3, 3), Severity::Low, "Comment contradicts the code"),
            new_finding(
                "services/billing/internal/refunds/handlers/refund_handler.rs",
                (12, 12),
                Severity::Low,
                "Handler logs the card number",
            ),
        ],
    );
    let delivered = finding::get(&store, ids[1]).unwrap().unwrap();
    let claimed = deliver::claim(
        &mut store,
        std::slice::from_ref(&delivered),
        Agent::Claude,
        None,
        Push::Prompt,
        1,
        Timestamp::now(),
    )
    .unwrap();
    assert_eq!(claimed, Claim::Findings(vec![delivered]));

    let output = sandbox.archer(&repo, &["findings"]);

    assert!(output.status.success(), "{}", stderr(&output));
    assert_eq!(
        stdout(&output),
        "#3  crit  auth/token.rs:7                           Token is compared in non-constant time\n\
         #1  high  payments/refund.py:88                     Refund can exceed the captured amount\n\
         #2  med   api/routes.py:142-150                     New endpoint has no rate limit (delivered)\n\
         #4  low   lib.rs:3                                  Comment contradicts the code (report only)\n\
         #5  low   services/billing/i…/refund_handler.rs:12  Handler logs the card number (report only)\n"
    );
}

#[test]
fn default_listing_hides_rejected_findings_and_all_shows_them() {
    let sandbox = Sandbox::new("rejected");
    let repo = sandbox.git_repo("shop");
    let mut store = sandbox.store();
    let ids = seed(&mut store, &repo, &[refund(), rate_limit()]);
    reject(&mut store, ids[1]);

    let default = stdout(&sandbox.archer(&repo, &["findings"]));
    let all = stdout(&sandbox.archer(&repo, &["findings", "--all"]));

    assert!(default.contains("Refund can exceed the captured amount"), "{default}");
    assert!(!default.contains("rate limit"), "{default}");
    assert_eq!(all.lines().count(), 2, "{all}");
    assert!(all.contains("New endpoint has no rate limit (rejected)\n"), "{all}");
}

#[test]
fn state_picks_states_and_limit_caps_the_list() {
    let sandbox = Sandbox::new("state-limit");
    let repo = sandbox.git_repo("shop");
    let mut store = sandbox.store();
    let ids = seed(&mut store, &repo, &[refund(), rate_limit()]);
    reject(&mut store, ids[1]);

    let rejected = stdout(&sandbox.archer(&repo, &["findings", "--state", "rejected"]));
    let both =
        stdout(&sandbox.archer(&repo, &["findings", "--state", "open", "--state", "rejected"]));
    let limited = stdout(&sandbox.archer(&repo, &["findings", "--all", "--limit", "1"]));
    let fixed = stdout(&sandbox.archer(&repo, &["findings", "--state", "fixed"]));
    let unknown = sandbox.archer(&repo, &["findings", "--state", "closed"]);

    assert_eq!(rejected.lines().count(), 1, "{rejected}");
    assert!(rejected.contains("New endpoint has no rate limit"), "{rejected}");
    assert_eq!(both.lines().count(), 2, "{both}");
    assert_eq!(limited.lines().count(), 1, "{limited}");
    assert_eq!(fixed, "No findings.\n");
    assert!(!unknown.status.success());
}

#[test]
fn json_listing_round_trips_through_serde_json() {
    let sandbox = Sandbox::new("json-list");
    let repo = sandbox.git_repo("shop");
    let mut store = sandbox.store();
    let ids = seed(&mut store, &repo, &[refund(), rate_limit()]);

    let output = sandbox.archer(&repo, &["findings", "--json"]);

    assert!(output.status.success(), "{}", stderr(&output));
    let expected: Vec<Value> = ids
        .iter()
        .map(|&id| serde_json::to_value(finding::get(&store, id).unwrap().unwrap()).unwrap())
        .collect();
    assert_eq!(json(&output), json!({ "v": 2, "findings": expected, "reviews_to_come": 0 }));
}

#[test]
fn show_prints_a_finding_in_full_by_number_or_hash_number() {
    let sandbox = Sandbox::new("show");
    let repo = sandbox.git_repo("shop");
    let mut store = sandbox.store();
    seed(&mut store, &repo, &[refund()]);
    let home_dir_repo = sandbox.git_repo("home/src/shop");
    seed(&mut store, &home_dir_repo, &[rate_limit()]);

    let plain = sandbox.archer(&repo, &["show", "1"]);
    let under_home = stdout(&sandbox.archer(&repo, &["show", "2"]));
    let hashed = sandbox.archer(&repo, &["show", "#1"]);

    assert!(plain.status.success(), "{}", stderr(&plain));
    assert_eq!(
        stdout(&plain),
        format!(
            "high  #1  Refund can exceed the captured amount\n\
             payments/refund.py:88-91\n\
             \n\
             `amount` is compared with the order total.\n\
             A partially captured order can be refunded in full.\n\
             \n\
             Evidence:\n\
             \x20   if amount <= order.total:\n\
             \x20       refund(amount)\n\
             \n\
             State open, confidence 0.82, category logic\n\
             Repository {}, commit 9fceb02\n\
             Model qwen2.5-coder:14b@abc\n",
            repo.display()
        )
    );
    assert_eq!(stdout(&hashed), stdout(&plain));
    assert!(under_home.contains("\nRepository ~/src/shop, commit 9fceb02\n"), "{under_home}");
}

#[test]
fn show_prints_the_code_of_the_reviewed_commit_and_not_of_the_worktree() {
    let sandbox = Sandbox::new("show-code");
    let repo = sandbox.git_repo("shop");
    let git = |args: &[&str]| {
        let identity = ["-c", "user.name=Ana", "-c", "user.email=ana@example.com"];
        let output = sandbox.command("git", &repo).args(identity).args(args).output().unwrap();
        assert!(output.status.success(), "{}", stderr(&output));
        stdout(&output).trim().to_owned()
    };
    let code = "def pay(order, amount):\n    if amount <= order.total:\n        refund(amount)\n";
    fs::write(repo.join("refund.py"), code).unwrap();
    git(&["add", "refund.py"]);
    git(&["commit", "--quiet", "--message", "Refund"]);
    let commit = git(&["rev-parse", "HEAD"]);
    fs::write(repo.join("refund.py"), "changed since\n").unwrap();
    let found = NewFinding { path: "refund.py".to_owned(), line_start: 2, line_end: 3, ..refund() };
    seed_at(&mut sandbox.store(), &repo, &commit, &[found]);

    let shown = stdout(&sandbox.archer(&repo, &["show", "1"]));

    assert!(
        shown.contains(
            "\n\n  1 │ def pay(order, amount):\n\
             > 2 │     if amount <= order.total:\n\
             > 3 │         refund(amount)\n\n"
        ),
        "{shown}"
    );
    assert!(!shown.contains("Evidence:"), "{shown}");
}

#[test]
fn show_prints_the_code_of_a_commit_whose_worktree_was_removed() {
    let sandbox = Sandbox::new("show-removed");
    let main = sandbox.git_repo("shop");
    let linked = sandbox.root.join("linked");
    let git = |dir: &Path, args: &[&str]| {
        let identity = ["-c", "user.name=Ana", "-c", "user.email=ana@example.com"];
        let output = sandbox.command("git", dir).args(identity).args(args).output().unwrap();
        assert!(output.status.success(), "{}", stderr(&output));
        stdout(&output).trim().to_owned()
    };
    git(&main, &["commit", "--quiet", "--allow-empty", "--message", "First"]);
    git(&main, &["worktree", "add", "--quiet", linked.to_str().unwrap()]);
    let code = "def pay(order, amount):\n    if amount <= order.total:\n        refund(amount)\n";
    fs::write(linked.join("refund.py"), code).unwrap();
    git(&linked, &["add", "refund.py"]);
    git(&linked, &["commit", "--quiet", "--message", "Refund"]);
    let commit = git(&linked, &["rev-parse", "HEAD"]);
    let found = NewFinding { path: "refund.py".to_owned(), line_start: 2, line_end: 3, ..refund() };
    seed_at(&mut sandbox.store(), &linked, &commit, &[found]);
    git(&main, &["worktree", "remove", linked.to_str().unwrap()]);

    let shown = stdout(&sandbox.archer(&main, &["show", "1"]));

    assert!(shown.contains("\n> 2 │     if amount <= order.total:\n"), "{shown}");
}

#[test]
fn a_report_only_finding_is_listed_shown_and_marked_in_json() {
    let sandbox = Sandbox::new("report-only");
    let repo = sandbox.git_repo("shop");
    let mut store = sandbox.store();
    let low = new_finding("lib.rs", (3, 3), Severity::Low, "Comment contradicts the code");
    let ids = seed(&mut store, &repo, &[refund(), low]);
    reject(&mut store, ids[1]);

    let listed = stdout(&sandbox.archer(&repo, &["findings", "--all"]));
    let shown = stdout(&sandbox.archer(&repo, &["show", &ids[1].to_string()]));
    let listed_json = json(&sandbox.archer(&repo, &["findings", "--all", "--json"]));

    assert!(listed.contains("Comment contradicts the code (rejected, report only)\n"), "{listed}");
    assert!(
        shown.contains("\nState rejected, confidence 0.80, category logic, report only\n"),
        "{shown}"
    );
    let gates: Vec<&Value> =
        listed_json["findings"].as_array().unwrap().iter().map(|found| &found["gate"]).collect();
    assert_eq!(gates, [&json!("deliver"), &json!("report")]);
}

#[test]
fn show_json_prints_the_finding_object() {
    let sandbox = Sandbox::new("show-json");
    let repo = sandbox.git_repo("shop");
    let mut store = sandbox.store();
    let ids = seed(&mut store, &repo, &[refund()]);

    let output = sandbox.archer(&repo, &["show", "--json", "1"]);

    let mut expected =
        serde_json::to_value(finding::get(&store, ids[0]).unwrap().unwrap()).unwrap();
    expected["v"] = json!(1);
    expected["last_verdict"] = json!(null);
    assert_eq!(json(&output), expected);
}

#[test]
fn a_dictated_finding_is_shown_as_not_pushed_and_marked_in_json() {
    let sandbox = Sandbox::new("show-dictated");
    let repo = sandbox.git_repo("shop");
    let mut store = sandbox.store();
    let ids = seed(&mut store, &repo, &[refund(), rate_limit()]);
    rusqlite::Connection::open(sandbox.database())
        .unwrap()
        .execute(
            "UPDATE findings SET dictated = 1, gate = 'report' WHERE id = ?1",
            [ids[0].to_string().parse::<i64>().unwrap()],
        )
        .unwrap();

    let dictated = sandbox.archer(&repo, &["show", "--json", &ids[0].to_string()]);
    let honest = sandbox.archer(&repo, &["show", "--json", &ids[1].to_string()]);
    let shown = stdout(&sandbox.archer(&repo, &["show", &ids[0].to_string()]));
    let shown_honest = stdout(&sandbox.archer(&repo, &["show", &ids[1].to_string()]));

    assert_eq!(json(&dictated)["dictated"], json!(true));
    assert_eq!(json(&honest)["dictated"], json!(false));
    assert!(
        shown.contains(
            "report only\nNot pushed to agents, because text a review read dictated its wording\n"
        ),
        "{shown}"
    );
    assert!(!shown_honest.contains("dictated its wording"), "{shown_honest}");
}

#[test]
fn show_of_a_missing_finding_fails() {
    let sandbox = Sandbox::new("show-missing");
    let repo = sandbox.git_repo("shop");
    let mut store = sandbox.store();
    seed(&mut store, &repo, &[refund()]);

    for id in ["43", "#43"] {
        let output = sandbox.archer(&repo, &["show", id]);

        assert_eq!(output.status.code(), Some(1));
        assert_eq!(stderr(&output), "archer: there is no finding #43\n");
        assert_eq!(stdout(&output), "");
    }
    let malformed = sandbox.archer(&repo, &["show", "#4x"]);
    assert_eq!(malformed.status.code(), Some(2));
    assert!(stderr(&malformed).contains("is not a finding id"), "{}", stderr(&malformed));
}

#[test]
fn a_json_error_carries_the_version() {
    let sandbox = Sandbox::new("json-error");
    let repo = sandbox.git_repo("shop");

    let output = sandbox.archer(&repo, &["show", "--json", "43"]);

    assert_eq!(output.status.code(), Some(1));
    assert_eq!(
        json(&output),
        json!({ "v": 1, "error": { "message": "there is no finding #43", "causes": [] } })
    );
}

#[test]
fn rejecting_needs_a_reason_and_repeating_says_already() {
    let sandbox = Sandbox::new("reject");
    let repo = sandbox.git_repo("shop");
    let mut store = sandbox.store();
    let ids = seed(&mut store, &repo, &[refund()]);

    let without_reason = sandbox.archer(&repo, &["resolve", "1", "rejected"]);
    assert_eq!(without_reason.status.code(), Some(1));
    assert!(stderr(&without_reason).contains("needs a reason"), "{}", stderr(&without_reason));
    assert_eq!(state_of(&store, ids[0]), State::Open);

    let first =
        sandbox.archer(&repo, &["resolve", "1", "reject", "--reason", "amount is capped upstream"]);
    assert_eq!(stdout(&first), "Rejected #1.\n", "{}", stderr(&first));
    assert_eq!(state_of(&store, ids[0]), State::Rejected);

    let again = sandbox.archer(&repo, &["resolve", "#1", "rejected", "--reason", "still capped"]);
    assert!(again.status.success());
    assert_eq!(stdout(&again), "#1 is already rejected.\n");

    let again_without_reason = sandbox.archer(&repo, &["resolve", "1", "rejected"]);
    assert!(again_without_reason.status.success(), "{}", stderr(&again_without_reason));
    assert_eq!(stdout(&again_without_reason), "#1 is already rejected.\n");

    let as_json =
        sandbox.archer(&repo, &["resolve", "--json", "1", "rejected", "--reason", "capped"]);
    assert_eq!(json(&as_json), json!({ "v": 1, "id": 1, "state": "rejected", "changed": false }));
}

#[test]
fn a_reason_too_long_or_with_control_characters_is_refused_and_records_nothing() {
    let sandbox = Sandbox::new("reason-limits");
    let repo = sandbox.git_repo("shop");
    let mut store = sandbox.store();
    let ids = seed(&mut store, &repo, &[refund()]);
    let too_long = "r".repeat(2_001);

    let long = sandbox.archer(&repo, &["resolve", "1", "rejected", "--reason", &too_long]);
    let escape = sandbox.archer(&repo, &["resolve", "1", "rejected", "--reason", "ok\u{1b}[2J"]);
    let agent = sandbox
        .archer(&repo, &["resolve", "1", "rejected", "--agent", "claude", "--reason", "bell\u{7}"]);

    for refused in [&long, &escape, &agent] {
        assert_eq!(refused.status.code(), Some(1), "{}", stderr(refused));
        assert!(stderr(refused).contains("reason"), "{}", stderr(refused));
        assert!(!stderr(refused).contains(['\u{1b}', '\u{7}']), "{:?}", stderr(refused));
    }
    assert!(stderr(&long).contains("at most 2,000 characters"), "{}", stderr(&long));
    assert!(stderr(&escape).contains("control character"), "{}", stderr(&escape));
    assert_eq!(state_of(&store, ids[0]), State::Open);

    let longest = format!("{}\n\tok", "r".repeat(1_996));
    let accepted = sandbox.archer(&repo, &["resolve", "1", "rejected", "--reason", &longest]);
    assert_eq!(stdout(&accepted), "Rejected #1.\n", "{}", stderr(&accepted));
}

#[test]
fn resolve_takes_verbs_and_reports_changes_the_lifecycle_refuses() {
    let sandbox = Sandbox::new("resolve");
    let repo = sandbox.git_repo("shop");
    let mut store = sandbox.store();
    let ids = seed(&mut store, &repo, &[refund(), rate_limit()]);

    let fixed = sandbox.archer(&repo, &["resolve", "1", "fix"]);
    let refused = sandbox.archer(&repo, &["resolve", "1", "accept"]);
    let accepted = sandbox.archer(&repo, &["resolve", "--json", "2", "accepted"]);
    let missing = sandbox.archer(&repo, &["resolve", "43", "fixed"]);
    let snooze_accepted = sandbox.archer(&repo, &["snooze", "2", "1d"]);

    assert_eq!(stdout(&fixed), "Marked #1 as fixed.\n", "{}", stderr(&fixed));
    assert_eq!(state_of(&store, ids[0]), State::Fixed);
    assert_eq!(refused.status.code(), Some(1));
    assert_eq!(stderr(&refused), "archer: #1 is fixed, which is final.\n");
    assert_eq!(json(&accepted), json!({ "v": 1, "id": 2, "state": "accepted", "changed": true }));
    assert_eq!(state_of(&store, ids[1]), State::Accepted);
    assert_eq!(stderr(&missing), "archer: there is no finding #43\n");
    assert_eq!(snooze_accepted.status.code(), Some(1));
    assert_eq!(
        stderr(&snooze_accepted),
        "archer: #2 is accepted; only open, delivered or snoozed findings can be snoozed.\n"
    );
}

#[test]
fn snooze_hides_a_finding_for_the_given_time() {
    let sandbox = Sandbox::new("snooze");
    let repo = sandbox.git_repo("shop");
    let mut store = sandbox.store();
    let ids = seed(&mut store, &repo, &[refund(), rate_limit()]);

    let before = Timestamp::now().as_millis();
    let text = sandbox.archer(&repo, &["snooze", "1", "7d"]);
    let as_json = sandbox.archer(&repo, &["snooze", "--json", "#2", "2w"]);
    let after = Timestamp::now().as_millis();

    assert_eq!(stdout(&text), "Snoozed #1 for 7 days.\n", "{}", stderr(&text));
    let snoozed = finding::get(&store, ids[0]).unwrap().unwrap();
    assert_eq!(snoozed.state, State::Snoozed);
    let until = snoozed.snoozed_until.unwrap().as_millis();
    assert!((before + 7 * DAY_MS..=after + 7 * DAY_MS).contains(&until));

    let value = json(&as_json);
    assert_eq!(value["v"], 1);
    assert_eq!(value["id"], 2);
    assert_eq!(value["changed"], true);
    let until = value["snoozed_until"].as_i64().unwrap();
    assert!((before + 14 * DAY_MS..=after + 14 * DAY_MS).contains(&until));
    assert_eq!(
        finding::get(&store, ids[1]).unwrap().unwrap().snoozed_until.unwrap().as_millis(),
        until
    );

    let default = sandbox.archer(&repo, &["findings"]);
    let all = stdout(&sandbox.archer(&repo, &["findings", "--all"]));
    let snoozed = stdout(&sandbox.archer(&repo, &["findings", "--state", "snoozed"]));
    let shown = stdout(&sandbox.archer(&repo, &["show", "1"]));

    assert_eq!(stdout(&default), "Nothing to act on.\n");
    assert_eq!(all.matches(" (snoozed)\n").count(), 2, "{all}");
    assert_eq!(snoozed.lines().count(), 2, "{snoozed}");
    assert!(shown.contains("\nSnoozed until 20"), "{shown}");

    let listed_json = json(&sandbox.archer(&repo, &["findings", "--json", "--state", "snoozed"]));
    let shown_json = json(&sandbox.archer(&repo, &["show", "--json", "2"]));

    let listed_until = listed_json["findings"]
        .as_array()
        .unwrap()
        .iter()
        .find(|finding| finding["id"] == 2)
        .map(|finding| &finding["snoozed_until"]);
    assert_eq!(listed_until, Some(&json!(until)), "{listed_json}");
    assert_eq!(shown_json["snoozed_until"], until, "{shown_json}");
}

#[test]
fn a_finding_whose_snooze_has_ended_is_listed_again() {
    let sandbox = Sandbox::new("snooze-ended");
    let repo = sandbox.git_repo("shop");
    let mut store = sandbox.store();
    let ids = seed(&mut store, &repo, &[refund()]);
    let snoozed_at = Timestamp::from_millis(1_765_532_461_000);
    let ended_at = Timestamp::from_millis(snoozed_at.as_millis() + DAY_MS);
    finding::snooze(&mut store, ids[0], ended_at, snoozed_at).unwrap();

    let listed = stdout(&sandbox.archer(&repo, &["findings"]));
    let shown = stdout(&sandbox.archer(&repo, &["show", "1"]));

    assert!(listed.ends_with("Refund can exceed the captured amount (snooze ended)\n"), "{listed}");
    assert!(shown.contains("\nSnooze ended 2025-12-13 09:41 UTC\n"), "{shown}");
    assert_eq!(state_of(&store, ids[0]), State::Snoozed);
}

#[test]
fn snooze_refuses_durations_it_cannot_read() {
    let sandbox = Sandbox::new("snooze-bad");
    let repo = sandbox.git_repo("shop");
    let mut store = sandbox.store();
    let ids = seed(&mut store, &repo, &[refund()]);

    for duration in ["0d", "366d", "53w", "7", "7x", "1.5h", "7 d"] {
        let output = sandbox.archer(&repo, &["snooze", "1", duration]);

        assert_eq!(output.status.code(), Some(2), "{duration}");
        assert!(stderr(&output).contains("such as 30m, 12h, 7d or 2w"), "{}", stderr(&output));
    }
    assert_eq!(state_of(&store, ids[0]), State::Open);
}

#[test]
fn findings_of_other_repositories_show_only_with_all_repos() {
    let sandbox = Sandbox::new("repos");
    let shop = sandbox.git_repo("home/src/shop");
    let blog = sandbox.git_repo("home/src/blog");
    let fresh = sandbox.git_repo("fresh");
    let mut store = sandbox.store();
    seed(&mut store, &shop, &[refund()]);
    seed(&mut store, &blog, &[rate_limit()]);

    let in_shop = stdout(&sandbox.archer(&shop, &["findings"]));
    let in_fresh = stdout(&sandbox.archer(&fresh, &["findings"]));
    let everywhere = stdout(&sandbox.archer(&shop, &["findings", "--all-repos"]));

    assert!(in_shop.contains("Refund can exceed"), "{in_shop}");
    assert!(!in_shop.contains("rate limit"), "{in_shop}");
    assert_eq!(in_fresh, NO_REVIEWS);
    assert_eq!(
        everywhere,
        "~/src/shop\n\
         \x20 #1  high  payments/refund.py:88-91  Refund can exceed the captured amount\n\
         \n\
         ~/src/blog\n\
         \x20 #2  med   api/routes.py:142-150     New endpoint has no rate limit\n"
    );
}

#[test]
fn findings_outside_a_repository_fail_unless_all_repos() {
    let sandbox = Sandbox::new("outside");
    let shop = sandbox.git_repo("shop");
    let elsewhere = sandbox.plain_dir("elsewhere");
    let mut store = sandbox.store();
    seed(&mut store, &shop, &[refund()]);

    let scoped = sandbox.archer(&elsewhere, &["findings"]);
    let everywhere = sandbox.archer(&elsewhere, &["findings", "--all-repos"]);

    assert_eq!(scoped.status.code(), Some(1));
    assert!(
        stderr(&scoped).contains("not in a git repository; cd into one, or add --all-repos"),
        "{}",
        stderr(&scoped)
    );
    assert!(stderr(&scoped).contains("--all-repos"), "{}", stderr(&scoped));
    assert!(stdout(&everywhere).contains("Refund can exceed"), "{}", stderr(&everywhere));
}

#[test]
fn a_missing_database_reads_as_not_reviewed_and_is_not_created() {
    let sandbox = Sandbox::new("no-database");
    let repo = sandbox.git_repo("shop");

    assert_eq!(stdout(&sandbox.archer(&repo, &["findings"])), NO_REVIEWS);
    assert_eq!(stdout(&sandbox.archer(&repo, &["findings", "--all"])), NO_REVIEWS);
    assert_eq!(
        stdout(&sandbox.archer(&repo, &["findings", "--all-repos"])),
        "Nothing to act on.\n"
    );
    assert_eq!(
        json(&sandbox.archer(&repo, &["findings", "--json"])),
        json!({ "v": 2, "findings": [], "reviews_to_come": 0 })
    );
    for args in [&["show", "12"][..], &["resolve", "12", "fixed"], &["snooze", "12", "1d"]] {
        let output = sandbox.archer(&repo, args);

        assert_eq!(output.status.code(), Some(1), "{args:?}");
        assert_eq!(stderr(&output), "archer: there is no finding #12\n", "{args:?}");
    }
    assert!(!sandbox.data_dir().exists());
}

#[test]
fn an_empty_list_says_that_a_review_is_still_to_come() {
    let sandbox = Sandbox::new("to-come");
    let repo = sandbox.git_repo("shop");
    let elsewhere = sandbox.git_repo("blog");
    let mut store = sandbox.store();
    let git_dir = Repo::discover(&repo).unwrap().common_dir().to_owned();
    let now = Timestamp::now();
    let id = queue::register_repo(&mut store, &git_dir, now).unwrap();
    let review = |store: &mut Store, commit: &str| {
        let job = NewJob {
            repo: id,
            worktree: repo.clone(),
            target: Target::Commit(commit.parse().unwrap()),
            priority: Priority::UserCommit,
            agent: None,
            session: None,
            transcript: None,
            requested: Request::Event,
        };
        queue::enqueue(store, &job, now).unwrap();
    };
    let says = |args: &[&str]| stdout(&sandbox.archer(&repo, args));

    review(&mut store, COMMIT);
    assert_eq!(
        says(&["findings"]),
        "No review of this repository has finished yet: 1 review is queued or running.\n"
    );
    let first = queue::claim_next(&mut store, now).unwrap().unwrap();
    queue::complete(&mut store, first.id, now).unwrap();
    assert_eq!(says(&["findings"]), "Nothing to act on.\n");

    review(&mut store, &"a".repeat(40));
    review(&mut store, &"b".repeat(40));
    let nothing = "Nothing to act on yet: 2 reviews are queued or running.\n";
    assert_eq!(says(&["findings"]), nothing);
    assert_eq!(says(&["findings", "--all-repos"]), nothing);
    assert_eq!(says(&["findings", "--all"]), "No findings yet: 2 reviews are queued or running.\n");
    assert_eq!(
        json(&sandbox.archer(&repo, &["findings", "--json"])),
        json!({ "v": 2, "findings": [], "reviews_to_come": 2 })
    );
    let blog = stdout(&sandbox.archer(&elsewhere, &["findings"]));
    assert_eq!(blog, NO_REVIEWS, "another repository's reviews say nothing about this one");
}

#[test]
fn escape_sequences_from_the_model_are_shown_escaped() {
    let sandbox = Sandbox::new("escapes");
    let repo = sandbox.git_repo("shop");
    let mut store = sandbox.store();
    seed(
        &mut store,
        &repo,
        &[new_finding("src/\u{7}bell.rs", (1, 1), Severity::High, "Looks \u{1b}[31mred\u{1b}[0m")],
    );

    let listed = stdout(&sandbox.archer(&repo, &["findings"]));
    let shown = stdout(&sandbox.archer(&repo, &["show", "1"]));

    for text in [&listed, &shown] {
        assert!(!text.contains(['\u{1b}', '\u{7}']), "{text:?}");
        assert!(text.contains("Looks \\u{001B}[31mred\\u{001B}[0m"), "{text}");
        assert!(text.contains("src/\\u{0007}bell.rs:1"), "{text}");
    }
}

#[test]
fn a_reader_that_stops_early_is_not_an_error() {
    let sandbox = Sandbox::new("closed-pipe");
    let repo = sandbox.git_repo("shop");
    let mut store = sandbox.store();
    // Far more output than a pipe buffers, so `archer` is still writing when the reader leaves.
    let many: Vec<NewFinding> = (1..=400)
        .map(|n| {
            new_finding(
                &format!("src/file_{n}.rs"),
                (n, n),
                Severity::Low,
                &"long title ".repeat(25),
            )
        })
        .map(|finding| NewFinding {
            evidence: format!("{} {}", finding.evidence, finding.path),
            ..finding
        })
        .collect();
    seed(&mut store, &repo, &many);

    let mut child = sandbox
        .command(env!("CARGO_BIN_EXE_archer"), &repo)
        .arg("findings")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut first_line = String::new();
    BufReader::new(child.stdout.take().unwrap()).read_line(&mut first_line).unwrap();
    let output = child.wait_with_output().unwrap();

    assert!(first_line.starts_with("#1 "), "{first_line}");
    assert!(output.status.success(), "{}", stderr(&output));
    assert_eq!(stderr(&output), "");
}

#[test]
fn a_json_reader_that_stops_early_is_not_an_error() {
    let sandbox = Sandbox::new("closed-pipe-json");
    let repo = sandbox.git_repo("shop");
    let mut store = sandbox.store();
    // Far more output than a pipe buffers, so `archer` is still writing when the reader leaves.
    let many: Vec<NewFinding> = (1..=400)
        .map(|n| {
            new_finding(
                &format!("src/file_{n}.rs"),
                (n, n),
                Severity::Low,
                &"long title ".repeat(25),
            )
        })
        .map(|finding| NewFinding {
            evidence: format!("{} {}", finding.evidence, finding.path),
            ..finding
        })
        .collect();
    seed(&mut store, &repo, &many);

    let mut child = sandbox
        .command(env!("CARGO_BIN_EXE_archer"), &repo)
        .args(["findings", "--json"])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut start = [0; 5];
    child.stdout.take().unwrap().read_exact(&mut start).unwrap();
    let output = child.wait_with_output().unwrap();

    assert_eq!(&start, b"{\"v\":");
    assert!(output.status.success(), "{}", stderr(&output));
    assert_eq!(stderr(&output), "");
}
