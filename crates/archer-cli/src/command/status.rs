//! `archer status`: whether the engine runs, what is queued, and the model's state.
//!
//! Status reports problems rather than failing on them, so it exits 0 unless it cannot
//! look at all. It starts nothing, pulls no model and creates no database or lock file.
//! With `--count` it prints only how many findings you can act on, for a shell prompt.

use std::env;
use std::path::Path;
use std::time::Duration;

use archer_core::actionable;
use archer_core::config::{Config, ModelConfig};
use archer_core::escape;
use archer_core::git::Repo;
use archer_core::install;
use archer_core::ipc::{self, EngineLock};
use archer_core::model::{self, ModelError};
use archer_core::paths::Paths;
use archer_core::queue::{self, JobCounts, NextTry, Problem};
use archer_core::store::Store;
use archer_core::time::Timestamp;
use archer_core::trust::Trust;
use serde_json::{Value, json};

use super::{current_repo, trust_of};
use crate::output::{Envelope, Failure, Message, Output};

/// Long enough for a local server to answer, short enough not to keep a person waiting.
const MODEL_TIMEOUT: Duration = Duration::from_secs(2);

/// An error shown on a status line is cut to this many characters.
const MAX_ERROR_CHARS: usize = 300;

/// Arguments of `archer status`.
#[derive(Debug, clap::Args)]
pub(crate) struct Args {
    /// Print only how many findings you can act on in this repository, or nothing when there
    /// are none; for a shell prompt. Never fails and never waits for the database.
    #[arg(long)]
    count: bool,
}

/// Everything `archer status` reports.
struct Status {
    engine_running: bool,
    model: ModelConfig,
    model_check: Result<(), ModelError>,
    /// Whether commits of the repository the command runs in reach Archer; `None` outside a
    /// repository.
    hooks: Option<Hooks>,
    /// `None` until the engine has created the database.
    queue: Option<Queue>,
    /// Events, such as commits, that wait for the engine to queue their reviews.
    events_waiting: usize,
    findings: Findings,
    /// Whether the repository the command runs in lets Archer run its own tools; `None`
    /// outside a repository.
    trust: Option<Trust>,
}

enum Hooks {
    Installed,
    NotInstalled,
    /// Whether they are could not be read, for this reason.
    Unknown(String),
}

struct Queue {
    counts: JobCounts,
    last_problem: Option<Problem>,
}

enum Findings {
    NotInRepository,
    NoReviews,
    Counted {
        to_act_on: usize,
        /// Accepted as real bugs, and not fixed yet.
        accepted: usize,
    },
}

pub(crate) fn run(args: &Args, out: &mut Output) -> Result<(), Failure> {
    if args.count {
        print_count(out);
        return Ok(());
    }
    let paths = Paths::from_env()?;
    let repo = current_repo()?;
    let loaded = Config::load(&paths, repo.as_ref().map(Repo::worktree))?;
    out.config_warnings(&loaded.warnings);
    let model = loaded.config.model;
    let engine_running = engine_running(&paths)?;
    let folders = repo.as_ref().map(Repo::own_folders).unwrap_or_default();
    let search_path = env::var_os("PATH").unwrap_or_default();
    let asked = ModelConfig { timeout: MODEL_TIMEOUT, ..model.clone() };
    let model_check = model::connect(&asked, &search_path, &folders, paths.cache_dir()).map(drop);

    let database = paths.database();
    let store = if exists(&database)? { Some(Store::open(&database)?) } else { None };
    let queue = match &store {
        Some(store) => {
            Some(Queue { counts: queue::counts(store)?, last_problem: queue::last_problem(store)? })
        }
        None => None,
    };
    let findings = match (&repo, &store) {
        (None, _) => Findings::NotInRepository,
        (Some(_), None) => Findings::NoReviews,
        (Some(repo), Some(store)) => findings_of(store, repo)?,
    };
    let hooks = repo.as_ref().map(|repo| match install::is_installed(repo) {
        Ok(true) => Hooks::Installed,
        Ok(false) => Hooks::NotInstalled,
        Err(error) => Hooks::Unknown(error.to_string()),
    });
    let events_waiting = ipc::events_waiting(&paths)?;
    let trust = match (&repo, &store) {
        (None, _) => None,
        (Some(_), None) => Some(Trust::NotTrusted),
        (Some(repo), Some(store)) => Some(trust_of(store, repo)?),
    };

    let status = Status {
        engine_running,
        model,
        model_check,
        hooks,
        queue,
        events_waiting,
        findings,
        trust,
    };
    if out.is_json() {
        out.json(&Envelope::new(STATUS_VERSION, to_json(&status)))?;
    } else {
        for line in to_lines(&status) {
            out.line(line)?;
        }
    }
    Ok(())
}

/// The version of what `--count --json` prints.
const COUNT_VERSION: u32 = 1;

/// Prints how many findings can be acted on here, for a shell prompt that runs it before
/// every prompt. Nothing is printed when the count cannot be read at once, and nothing goes
/// to stderr, so that a prompt never shows an error or waits on Archer.
fn print_count(out: &mut Output) {
    let Some(count) = count_here() else {
        return;
    };
    // A prompt has no one to tell about a failed write.
    let _ = if out.is_json() {
        out.json(&Envelope::new(COUNT_VERSION, json!({ "count": count })))
    } else if count > 0 {
        out.line(count)
    } else {
        Ok(())
    };
}

/// How many findings can be acted on in the current repository: 0 before the first review or
/// outside a repository, and `None` when the database cannot be read at once as it is.
fn count_here() -> Option<usize> {
    let database = Paths::from_env().ok()?.database();
    if !database.try_exists().ok()? {
        return Some(0);
    }
    let Some(repo) = current_repo().ok()? else {
        return Some(0);
    };
    let store = Store::open_read_only(&database).ok()?;
    count_to_act_on(&store, &repo).ok()
}

/// Whether another process holds the engine lock. Taking the lock would create the lock
/// file, so a missing file is answered without it; a lock this takes is released at once.
fn engine_running(paths: &Paths) -> Result<bool, Failure> {
    if !exists(&paths.engine_lock())? {
        return Ok(false);
    }
    Ok(EngineLock::try_acquire(paths)?.is_none())
}

fn exists(path: &Path) -> Result<bool, Message> {
    path.try_exists().map_err(|error| {
        Message(format!("could not check whether {} exists: {error}", path.display()))
    })
}

fn findings_of(store: &Store, repo: &Repo) -> Result<Findings, Failure> {
    let Some(id) = queue::find_repo(store, repo.common_dir())? else {
        return Ok(Findings::NoReviews);
    };
    let to_act_on = actionable::count(store, id, Timestamp::now())?;
    let accepted = actionable::count_accepted(store, id)?;
    if to_act_on + accepted == 0 && !queue::has_reviewed(store, id)? {
        return Ok(Findings::NoReviews);
    }
    Ok(Findings::Counted { to_act_on, accepted })
}

/// How many of `repo`'s findings can be acted on now, as `archer findings` lists them.
fn count_to_act_on(store: &Store, repo: &Repo) -> Result<usize, Failure> {
    let Some(id) = queue::find_repo(store, repo.common_dir())? else {
        return Ok(0);
    };
    Ok(actionable::count(store, id, Timestamp::now())?)
}

fn to_lines(status: &Status) -> Vec<String> {
    let mut rows = vec![
        ("engine", engine_text(status.engine_running)),
        ("model", model_text(&status.model, status.model_check.as_ref().err())),
    ];
    if let Some(hooks) = &status.hooks {
        rows.push(("hooks", hooks_text(hooks)));
    }
    rows.push(("queue", queue_text(status.queue.as_ref(), status.events_waiting)));
    if let Some(problem) = status.queue.as_ref().and_then(|queue| queue.last_problem.as_ref()) {
        rows.push(("last problem", problem_text(problem, status.engine_running)));
    }
    rows.push(("findings", findings_text(&status.findings)));
    if let Some(trust) = status.trust {
        rows.push(("trust", trust_text(trust)));
    }

    let width = rows.iter().map(|(label, _)| label.len()).max().unwrap_or(0) + 2;
    rows.into_iter().map(|(label, value)| format!("{label:<width$}{value}")).collect()
}

fn trust_text(trust: Trust) -> String {
    match trust {
        Trust::Trusted(since) => format!("trusted since {}", since.utc_date()),
        Trust::NotTrusted => "not trusted · see `archer trust`".to_owned(),
        Trust::DifferentRepository => "not trusted · trusted before, but this is a different \
                                       repository at the same path; run `archer trust` again"
            .to_owned(),
        Trust::NotItsWorktree => "not trusted · this folder's `.git` file names the git \
                                  directory of a trusted repository, but it is not one of that \
                                  repository's worktrees"
            .to_owned(),
    }
}

fn engine_text(running: bool) -> String {
    if running { "running" } else { "not running · start it with `archer`" }.to_owned()
}

fn model_text(model: &ModelConfig, error: Option<&ModelError>) -> String {
    let state = match error {
        None => "ready".to_owned(),
        Some(ModelError::Unreachable { .. }) => {
            "not reachable · start Ollama with `ollama serve`".to_owned()
        }
        Some(ModelError::ModelNotFound { .. }) => {
            format!("model not pulled · run `ollama pull {}`", escape::for_display(&model.name))
        }
        Some(error) => {
            escape::for_display_truncated(&error.to_string(), MAX_ERROR_CHARS).into_owned()
        }
    };
    let name = escape::for_display(&model.name);
    match model.provider {
        Some(provider) => format!("{name} through `{}` · {state}", provider.program()),
        None => format!("{name} at {} · {state}", escape::for_display(&model.url)),
    }
}

fn hooks_text(hooks: &Hooks) -> String {
    match hooks {
        Hooks::Installed => "installed".to_owned(),
        Hooks::NotInstalled => {
            "not installed here · run `archer init` so commits are reviewed".to_owned()
        }
        Hooks::Unknown(error) => escape::for_display_truncated(error, MAX_ERROR_CHARS).into_owned(),
    }
}

fn queue_text(queue: Option<&Queue>, events_waiting: usize) -> String {
    let jobs = match queue.map(|queue| queue.counts) {
        None | Some(JobCounts { queued: 0, running: 0, failed: 0, .. }) => "empty".to_owned(),
        Some(JobCounts { queued, retrying, running, failed }) => {
            let retrying = match retrying {
                0 => String::new(),
                retrying => format!(" ({retrying} to be tried again)"),
            };
            format!("{running} running, {queued} queued{retrying}, {failed} failed")
        }
    };
    match events_waiting {
        0 => jobs,
        1 => format!("{jobs} · 1 event waits for the engine"),
        waiting => format!("{jobs} · {waiting} events wait for the engine"),
    }
}

fn problem_text(problem: &Problem, engine_running: bool) -> String {
    let mut text = problem.target.short();
    match problem.next {
        NextTry::Never => {}
        NextTry::At(at) if engine_running => {
            text.push_str(", next try at ");
            text.push_str(&at.utc_clock());
        }
        NextTry::Now | NextTry::At(_) => text.push_str(", to be tried again"),
    }
    if let Some(error) = &problem.error {
        text.push_str(": ");
        text.push_str(&escape::for_display_truncated(error, MAX_ERROR_CHARS));
    }
    text
}

fn findings_text(findings: &Findings) -> String {
    match findings {
        Findings::NotInRepository => "not in a repository".to_owned(),
        Findings::NoReviews => "no reviews of this repository yet".to_owned(),
        Findings::Counted { to_act_on, accepted: 0 } => {
            format!("{to_act_on} to act on in this repository")
        }
        Findings::Counted { to_act_on, accepted } => {
            format!("{to_act_on} to act on · {accepted} accepted, not fixed yet")
        }
    }
}

/// The version of what `--json` prints.
const STATUS_VERSION: u32 = 2;

/// The body of what `--json` prints.
fn to_json(status: &Status) -> Value {
    let mut model = json!({
        "name": status.model.name,
        "provider": status.model.provider,
        "url": status.model.provider.is_none().then_some(&status.model.url),
        "ready": status.model_check.is_ok(),
    });
    if let Err(error) = &status.model_check {
        model["detail"] = json!(error.to_string());
    }

    let counts = status
        .queue
        .as_ref()
        .map_or(JobCounts { queued: 0, retrying: 0, running: 0, failed: 0 }, |queue| queue.counts);
    let mut queue = json!({
        "queued": counts.queued,
        "retrying": counts.retrying,
        "running": counts.running,
        "failed": counts.failed,
        "events_waiting": status.events_waiting,
    });
    if let Some(problem) = status.queue.as_ref().and_then(|queue| queue.last_problem.as_ref()) {
        let retry_at = match problem.next {
            NextTry::At(at) => Some(at),
            NextTry::Never | NextTry::Now => None,
        };
        queue["last_problem"] = json!({
            "target": problem.target,
            "error": problem.error,
            "retried": problem.next != NextTry::Never,
            "retry_at": retry_at,
        });
    }

    let findings = match status.findings {
        Findings::NotInRepository => Value::Null,
        Findings::NoReviews => json!({ "to_act_on": 0, "accepted": 0 }),
        Findings::Counted { to_act_on, accepted } => {
            json!({ "to_act_on": to_act_on, "accepted": accepted })
        }
    };

    let hooks = match &status.hooks {
        None => Value::Null,
        Some(Hooks::Installed) => json!({ "installed": true }),
        Some(Hooks::NotInstalled) => json!({ "installed": false }),
        Some(Hooks::Unknown(error)) => json!({ "installed": null, "detail": error }),
    };

    let trust = status.trust.map_or(
        Value::Null,
        |trust| json!({ "trusted": trust.since().is_some(), "since": trust.since() }),
    );

    json!({
        "engine": { "running": status.engine_running },
        "model": model,
        "hooks": hooks,
        "queue": queue,
        "findings": findings,
        "trust": trust,
    })
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use archer_core::config::ModelConfig;
    use archer_core::model::{HostedError, ModelError, Provider};
    use archer_core::queue::{JobCounts, NextTry, Problem, Target};
    use archer_core::time::Timestamp;
    use serde_json::json;

    use super::{
        Envelope, Findings, Hooks, Queue, STATUS_VERSION, Status, Trust, to_json, to_lines,
    };

    const SHA: &str = "9fceb02d0ae598e95dc970b74767f19372d61af8";

    fn model() -> ModelConfig {
        ModelConfig {
            provider: None,
            name: "qwen2.5-coder:14b".to_owned(),
            url: "http://127.0.0.1:11434".to_owned(),
            timeout: Duration::from_secs(300),
            context_tokens: 16_384,
        }
    }

    fn healthy() -> Status {
        Status {
            engine_running: true,
            model: model(),
            model_check: Ok(()),
            hooks: Some(Hooks::Installed),
            queue: Some(Queue {
                counts: JobCounts { queued: 2, retrying: 0, running: 1, failed: 0 },
                last_problem: None,
            }),
            events_waiting: 0,
            findings: Findings::Counted { to_act_on: 3, accepted: 0 },
            trust: Some(Trust::Trusted(Timestamp::from_millis(1_765_532_400_000))),
        }
    }

    fn nothing_set_up() -> Status {
        Status {
            engine_running: false,
            model: model(),
            model_check: Err(ModelError::Unreachable { url: "http://127.0.0.1:11434".to_owned() }),
            hooks: Some(Hooks::NotInstalled),
            queue: None,
            events_waiting: 0,
            findings: Findings::NoReviews,
            trust: Some(Trust::NotTrusted),
        }
    }

    fn problem(error: &str, next: NextTry) -> Problem {
        Problem {
            target: Target::Commit(SHA.parse().unwrap()),
            worktree: "/src/shop".into(),
            at: Timestamp::from_millis(0),
            error: Some(error.to_owned()),
            next,
        }
    }

    #[test]
    fn a_healthy_setup_reads_as_six_aligned_lines() {
        assert_eq!(
            to_lines(&healthy()),
            [
                "engine    running",
                "model     qwen2.5-coder:14b at http://127.0.0.1:11434 · ready",
                "hooks     installed",
                "queue     1 running, 2 queued, 0 failed",
                "findings  3 to act on in this repository",
                "trust     trusted since 2025-12-12",
            ]
        );
    }

    #[test]
    fn nothing_set_up_says_what_to_start() {
        assert_eq!(
            to_lines(&nothing_set_up()),
            [
                "engine    not running · start it with `archer`",
                "model     qwen2.5-coder:14b at http://127.0.0.1:11434 · not reachable · \
                 start Ollama with `ollama serve`",
                "hooks     not installed here · run `archer init` so commits are reviewed",
                "queue     empty",
                "findings  no reviews of this repository yet",
                "trust     not trusted · see `archer trust`",
            ]
        );
    }

    #[test]
    fn a_failure_adds_an_escaped_line_and_every_label_aligns_with_it() {
        let status = Status {
            queue: Some(Queue {
                counts: JobCounts { queued: 0, retrying: 0, running: 0, failed: 1 },
                last_problem: Some(problem("git failed:\n\u{1b}[2Jgone", NextTry::Never)),
            }),
            hooks: None,
            findings: Findings::NotInRepository,
            trust: None,
            ..healthy()
        };

        assert_eq!(
            to_lines(&status),
            [
                "engine        running",
                "model         qwen2.5-coder:14b at http://127.0.0.1:11434 · ready",
                "queue         0 running, 0 queued, 1 failed",
                "last problem  9fceb02: git failed:\\n\\u{001B}[2Jgone",
                "findings      not in a repository",
            ]
        );
    }

    #[test]
    fn a_missing_model_says_how_to_pull_it_and_other_errors_are_shown_escaped() {
        let not_pulled = Status {
            model_check: Err(ModelError::ModelNotFound { model: "qwen2.5-coder:14b".to_owned() }),
            ..healthy()
        };
        let refused = Status {
            model_check: Err(ModelError::Http { status: 500, body: "boom\nagain".to_owned() }),
            ..healthy()
        };

        assert_eq!(
            to_lines(&not_pulled)[1],
            "model     qwen2.5-coder:14b at http://127.0.0.1:11434 · model not pulled · run \
             `ollama pull qwen2.5-coder:14b`"
        );
        assert_eq!(
            to_lines(&refused)[1],
            "model     qwen2.5-coder:14b at http://127.0.0.1:11434 · the model server answered \
             with HTTP status 500: boom\\nagain"
        );
    }

    #[test]
    fn a_hosted_model_has_no_address_and_says_what_to_install() {
        let mut status = healthy();
        status.model = ModelConfig {
            provider: Some(Provider::Codex),
            name: "gpt-6-luna".to_owned(),
            ..model()
        };

        assert_eq!(to_lines(&status)[1], "model     gpt-6-luna through `codex` · ready");
        assert_eq!(
            to_json(&status)["model"],
            json!({ "name": "gpt-6-luna", "provider": "codex", "url": null, "ready": true })
        );

        status.model_check =
            Err(ModelError::Hosted(HostedError::NotFound { provider: Provider::Codex }));
        assert!(
            to_lines(&status)[1].contains("install Codex or the ChatGPT app, or change"),
            "{:?}",
            to_lines(&status)
        );
    }

    #[test]
    fn json_gives_counts_the_model_detail_and_null_findings_outside_a_repository() {
        let mut status = nothing_set_up();
        status.findings = Findings::NotInRepository;
        status.hooks = None;
        status.trust = None;

        assert_eq!(
            serde_json::to_string(&Envelope::new(STATUS_VERSION, to_json(&status))).unwrap(),
            json!({
                "v": 2,
                "engine": { "running": false },
                "model": {
                    "name": "qwen2.5-coder:14b",
                    "provider": null,
                    "url": "http://127.0.0.1:11434",
                    "ready": false,
                    "detail": "cannot connect to the model server at http://127.0.0.1:11434: is \
                               Ollama running? Start it with `ollama serve`",
                },
                "hooks": null,
                "queue": {
                    "queued": 0,
                    "retrying": 0,
                    "running": 0,
                    "failed": 0,
                    "events_waiting": 0,
                },
                "findings": null,
                "trust": null,
            })
            .to_string()
        );
    }

    #[test]
    fn a_review_to_be_tried_again_is_counted_and_says_why_it_failed_and_when_it_runs() {
        let retry_at = Timestamp::from_millis(1_765_532_405_000);
        let retrying = |engine_running| Status {
            engine_running,
            queue: Some(Queue {
                counts: JobCounts { queued: 2, retrying: 1, running: 0, failed: 0 },
                last_problem: Some(problem("HTTP status 500", NextTry::At(retry_at))),
            }),
            ..healthy()
        };

        assert_eq!(
            to_lines(&retrying(true))[3..5],
            [
                "queue         0 running, 2 queued (1 to be tried again), 0 failed",
                "last problem  9fceb02, next try at 09:40:05Z: HTTP status 500",
            ]
        );
        assert_eq!(
            to_lines(&retrying(false))[4],
            "last problem  9fceb02, to be tried again: HTTP status 500"
        );
        assert_eq!(
            to_json(&retrying(true))["queue"],
            json!({
                "queued": 2,
                "retrying": 1,
                "running": 0,
                "failed": 0,
                "events_waiting": 0,
                "last_problem": {
                    "target": SHA,
                    "error": "HTTP status 500",
                    "retried": true,
                    "retry_at": 1_765_532_405_000_i64,
                },
            })
        );
    }

    #[test]
    fn events_the_engine_has_not_taken_yet_are_told_of_beside_the_jobs() {
        let waiting = |queue, events_waiting| {
            to_lines(&Status { queue, events_waiting, ..healthy() })[3].clone()
        };

        assert_eq!(waiting(None, 1), "queue     empty · 1 event waits for the engine");
        assert_eq!(
            waiting(healthy().queue, 2),
            "queue     1 running, 2 queued, 0 failed · 2 events wait for the engine"
        );
        let status = Status { events_waiting: 2, ..healthy() };
        assert_eq!(to_json(&status)["queue"]["events_waiting"], 2);
    }

    #[test]
    fn json_says_whether_the_hooks_are_installed_or_why_that_is_unknown() {
        let hooks = |hooks| to_json(&Status { hooks: Some(hooks), ..healthy() })["hooks"].clone();
        let unknown = || Hooks::Unknown("the manifest is\nbroken".to_owned());

        assert_eq!(hooks(Hooks::Installed), json!({ "installed": true }));
        assert_eq!(hooks(Hooks::NotInstalled), json!({ "installed": false }));
        assert_eq!(
            hooks(unknown()),
            json!({ "installed": null, "detail": "the manifest is\nbroken" })
        );
        let status = Status { hooks: Some(unknown()), ..healthy() };
        assert_eq!(to_lines(&status)[2], "hooks     the manifest is\\nbroken");
    }

    #[test]
    fn accepted_findings_are_counted_until_they_are_fixed() {
        let status =
            Status { findings: Findings::Counted { to_act_on: 1, accepted: 3 }, ..healthy() };

        assert_eq!(to_lines(&status)[4], "findings  1 to act on · 3 accepted, not fixed yet");
        assert_eq!(to_json(&status)["findings"], json!({ "to_act_on": 1, "accepted": 3 }));
    }

    #[test]
    fn json_names_the_last_problem_in_full() {
        let status = Status {
            queue: Some(Queue {
                counts: JobCounts { queued: 0, retrying: 0, running: 0, failed: 1 },
                last_problem: Some(problem("gone", NextTry::Never)),
            }),
            ..healthy()
        };

        let json = to_json(&status);

        assert_eq!(
            json["queue"]["last_problem"],
            json!({ "target": SHA, "error": "gone", "retried": false, "retry_at": null })
        );
        assert_eq!(
            json["model"],
            json!({ "name": "qwen2.5-coder:14b", "provider": null, "url": "http://127.0.0.1:11434", "ready": true })
        );
        assert_eq!(json["findings"], json!({ "to_act_on": 3, "accepted": 0 }));
        assert_eq!(json["trust"], json!({ "trusted": true, "since": 1_765_532_400_000_i64 }));
    }

    #[test]
    fn a_trust_that_no_longer_applies_says_why() {
        let different = Status { trust: Some(Trust::DifferentRepository), ..healthy() };
        let borrowed = Status { trust: Some(Trust::NotItsWorktree), ..healthy() };

        assert_eq!(
            to_lines(&different)[5],
            "trust     not trusted · trusted before, but this is a different repository at the \
             same path; run `archer trust` again"
        );
        assert!(to_lines(&borrowed)[5].contains("is not one of that repository's worktrees"));
        assert_eq!(to_json(&different)["trust"], json!({ "trusted": false, "since": null }));
    }

    #[test]
    fn json_says_an_untrusted_repository_has_no_since() {
        assert_eq!(to_json(&nothing_set_up())["trust"], json!({ "trusted": false, "since": null }));
    }
}
