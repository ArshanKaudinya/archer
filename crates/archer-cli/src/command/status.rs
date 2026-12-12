//! `archer status`: whether the engine runs, what is queued, and the model's state.
//!
//! Status reports problems rather than failing on them, so it exits 0 unless it cannot
//! look at all. It starts nothing, pulls no model and creates no database or lock file.

use std::fmt::Write as _;
use std::path::Path;
use std::time::Duration;

use archer_core::config::{Config, ModelConfig};
use archer_core::finding::{self, Filter, State};
use archer_core::git::{CommitId, GitError, Repo};
use archer_core::ipc::EngineLock;
use archer_core::model::{ModelError, Ollama};
use archer_core::paths::Paths;
use archer_core::queue::{self, JobCounts, Target};
use archer_core::store::Store;
use serde_json::{Value, json};

use crate::output::{Failure, Message, Output};

/// Long enough for a local server to answer, short enough not to keep a person waiting.
const MODEL_TIMEOUT: Duration = Duration::from_secs(2);

/// An error shown on a status line is cut to this many characters.
const MAX_ERROR_CHARS: usize = 120;

const SHORT_ID_CHARS: usize = 7;

/// Findings someone still has to act on.
const OPEN_STATES: [State; 3] = [State::Open, State::Delivered, State::Snoozed];

/// Arguments of `archer status`.
#[derive(Debug, clap::Args)]
pub(crate) struct Args {}

/// Everything `archer status` reports.
struct Status {
    engine_running: bool,
    model: ModelConfig,
    model_check: Result<(), ModelError>,
    /// `None` until the engine has created the database.
    queue: Option<Queue>,
    findings: Findings,
}

struct Queue {
    counts: JobCounts,
    last_failure: Option<LastFailure>,
}

/// The job that failed most recently.
struct LastFailure {
    target: Target,
    error: Option<String>,
}

enum Findings {
    NotInRepository,
    NoDatabase,
    Open(usize),
}

pub(crate) fn run(_args: Args, out: &mut Output) -> Result<(), Failure> {
    let paths = Paths::from_env()?;
    let repo = current_repo()?;
    let model = Config::load(&paths, repo.as_ref().map(Repo::worktree))?.config.model;
    let engine_running = engine_running(&paths)?;
    let model_check = Ollama::connect(&model.url, &model.name, MODEL_TIMEOUT).map(drop);

    let database = paths.database();
    let store = if exists(&database)? { Some(Store::open(&database)?) } else { None };
    let queue = match &store {
        Some(store) => {
            let last_failure = queue::last_failed(store)?
                .map(|job| LastFailure { target: job.target, error: job.error });
            Some(Queue { counts: queue::counts(store)?, last_failure })
        }
        None => None,
    };
    let findings = match (&repo, &store) {
        (None, _) => Findings::NotInRepository,
        (Some(_), None) => Findings::NoDatabase,
        (Some(repo), Some(store)) => Findings::Open(open_findings(store, repo.worktree())?),
    };

    let status = Status { engine_running, model, model_check, queue, findings };
    if out.is_json() {
        out.json(&to_json(&status))?;
    } else {
        for line in to_lines(&status) {
            out.line(line)?;
        }
    }
    Ok(())
}

/// The repository the current directory is in, if it is in one.
fn current_repo() -> Result<Option<Repo>, Failure> {
    let cwd = std::env::current_dir()
        .map_err(|error| Message(format!("could not read the current directory: {error}")))?;
    match Repo::discover(&cwd) {
        Ok(repo) => Ok(Some(repo)),
        Err(GitError::NotARepository { .. }) => Ok(None),
        Err(error) => Err(error.into()),
    }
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

/// How many findings that still need acting on came from this worktree.
//
// Findings belong to the repository, which every worktree of a clone shares. Until the
// queue can look a repository up by its git directory, this counts by worktree instead,
// so findings made in another worktree of the same clone are left out.
fn open_findings(store: &Store, worktree: &Path) -> Result<usize, finding::FindingError> {
    let filter = Filter { repo: None, states: OPEN_STATES.to_vec(), limit: None };
    let found = finding::list(store, &filter)?;
    Ok(found.iter().filter(|finding| finding.worktree == worktree).count())
}

fn to_lines(status: &Status) -> Vec<String> {
    let mut rows = vec![
        ("engine", engine_text(status.engine_running)),
        ("model", model_text(&status.model, status.model_check.as_ref().err())),
        ("queue", queue_text(status.queue.as_ref())),
    ];
    if let Some(failure) = status.queue.as_ref().and_then(|queue| queue.last_failure.as_ref()) {
        rows.push(("last failure", failure_text(failure)));
    }
    rows.push(("findings", findings_text(&status.findings)));

    let width = rows.iter().map(|(label, _)| label.len()).max().unwrap_or(0) + 2;
    rows.into_iter().map(|(label, value)| format!("{label:<width$}{value}")).collect()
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
            format!("model not pulled · run `ollama pull {}`", one_line(&model.name, usize::MAX))
        }
        Some(error) => one_line(&error.to_string(), MAX_ERROR_CHARS),
    };
    format!(
        "{} at {} · {state}",
        one_line(&model.name, usize::MAX),
        one_line(&model.url, usize::MAX)
    )
}

fn queue_text(queue: Option<&Queue>) -> String {
    match queue.map(|queue| queue.counts) {
        None | Some(JobCounts { queued: 0, running: 0, failed: 0 }) => "empty".to_owned(),
        Some(JobCounts { queued, running, failed }) => {
            format!("{running} running, {queued} queued, {failed} failed")
        }
    }
}

fn failure_text(failure: &LastFailure) -> String {
    let target = short(&failure.target);
    match &failure.error {
        Some(error) => format!("{target}: {}", one_line(error, MAX_ERROR_CHARS)),
        None => target,
    }
}

fn findings_text(findings: &Findings) -> String {
    match findings {
        Findings::NotInRepository => "not in a repository".to_owned(),
        Findings::NoDatabase => "none yet".to_owned(),
        Findings::Open(count) => format!("{count} open in this repository"),
    }
}

fn to_json(status: &Status) -> Value {
    let mut model = json!({
        "name": status.model.name,
        "url": status.model.url,
        "ready": status.model_check.is_ok(),
    });
    if let Err(error) = &status.model_check {
        model["detail"] = json!(error.to_string());
    }

    let counts = status
        .queue
        .as_ref()
        .map_or(JobCounts { queued: 0, running: 0, failed: 0 }, |queue| queue.counts);
    let mut queue = json!({
        "queued": counts.queued,
        "running": counts.running,
        "failed": counts.failed,
    });
    if let Some(failure) = status.queue.as_ref().and_then(|queue| queue.last_failure.as_ref()) {
        queue["last_failure"] = json!({ "target": failure.target, "error": failure.error });
    }

    let findings = match status.findings {
        Findings::NotInRepository => Value::Null,
        Findings::NoDatabase => json!({ "open": 0 }),
        Findings::Open(count) => json!({ "open": count }),
    };

    json!({
        "v": 1,
        "engine": { "running": status.engine_running },
        "model": model,
        "queue": queue,
        "findings": findings,
    })
}

fn short(target: &Target) -> String {
    let id = |commit: &CommitId| {
        commit.as_str().get(..SHORT_ID_CHARS).unwrap_or(commit.as_str()).to_owned()
    };
    match target {
        Target::Commit(commit) => id(commit),
        Target::Range { base, head } => format!("{}..{}", id(base), id(head)),
        Target::Snapshot(snapshot) => match &snapshot.base {
            Some(base) => format!("uncommitted changes on {}", id(base)),
            None => "uncommitted changes".to_owned(),
        },
    }
}

/// `text` on one line, cut to `max_chars` characters with `…`, with every character that
/// could break or disguise the line escaped as `archer-core` escapes them, whose escaper is
/// private to it.
fn one_line(text: &str, max_chars: usize) -> String {
    let mut line = String::with_capacity(text.len());
    for (index, c) in text.chars().enumerate() {
        if index == max_chars {
            line.push('…');
            break;
        }
        match c {
            '\n' => line.push_str("\\n"),
            '\r' => line.push_str("\\r"),
            '\t' => line.push_str("\\t"),
            c if needs_escape(c) => {
                let _ = write!(line, "\\u{{{:04X}}}", u32::from(c));
            }
            c => line.push(c),
        }
    }
    line
}

fn needs_escape(c: char) -> bool {
    c.is_control()
        || matches!(
            c,
            '\u{2028}'
                | '\u{2029}'
                | '\u{061C}'
                | '\u{200E}'
                | '\u{200F}'
                | '\u{202A}'..='\u{202E}'
                | '\u{2066}'..='\u{2069}'
        )
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use archer_core::config::ModelConfig;
    use archer_core::model::ModelError;
    use archer_core::queue::{JobCounts, Target};
    use serde_json::json;

    use super::{Findings, LastFailure, Queue, Status, one_line, to_json, to_lines};

    const SHA: &str = "9fceb02d0ae598e95dc970b74767f19372d61af8";

    fn model() -> ModelConfig {
        ModelConfig {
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
            queue: Some(Queue {
                counts: JobCounts { queued: 2, running: 1, failed: 0 },
                last_failure: None,
            }),
            findings: Findings::Open(3),
        }
    }

    fn nothing_set_up() -> Status {
        Status {
            engine_running: false,
            model: model(),
            model_check: Err(ModelError::Unreachable { url: "http://127.0.0.1:11434".to_owned() }),
            queue: None,
            findings: Findings::NoDatabase,
        }
    }

    #[test]
    fn a_healthy_setup_reads_as_four_aligned_lines() {
        assert_eq!(
            to_lines(&healthy()),
            [
                "engine    running",
                "model     qwen2.5-coder:14b at http://127.0.0.1:11434 · ready",
                "queue     1 running, 2 queued, 0 failed",
                "findings  3 open in this repository",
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
                "queue     empty",
                "findings  none yet",
            ]
        );
    }

    #[test]
    fn a_failure_adds_an_escaped_line_and_every_label_aligns_with_it() {
        let status = Status {
            queue: Some(Queue {
                counts: JobCounts { queued: 0, running: 0, failed: 1 },
                last_failure: Some(LastFailure {
                    target: Target::Commit(SHA.parse().unwrap()),
                    error: Some("git failed:\n\u{1b}[2Jgone".to_owned()),
                }),
            }),
            findings: Findings::NotInRepository,
            ..healthy()
        };

        assert_eq!(
            to_lines(&status),
            [
                "engine        running",
                "model         qwen2.5-coder:14b at http://127.0.0.1:11434 · ready",
                "queue         0 running, 0 queued, 1 failed",
                "last failure  9fceb02: git failed:\\n\\u{001B}[2Jgone",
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
    fn json_gives_counts_the_model_detail_and_null_findings_outside_a_repository() {
        let mut status = nothing_set_up();
        status.findings = Findings::NotInRepository;

        assert_eq!(
            to_json(&status),
            json!({
                "v": 1,
                "engine": { "running": false },
                "model": {
                    "name": "qwen2.5-coder:14b",
                    "url": "http://127.0.0.1:11434",
                    "ready": false,
                    "detail": "cannot connect to the model server at http://127.0.0.1:11434: is \
                               Ollama running? Start it with `ollama serve`",
                },
                "queue": { "queued": 0, "running": 0, "failed": 0 },
                "findings": null,
            })
        );
    }

    #[test]
    fn json_names_the_last_failure_in_full() {
        let status = Status {
            queue: Some(Queue {
                counts: JobCounts { queued: 0, running: 0, failed: 1 },
                last_failure: Some(LastFailure {
                    target: Target::Commit(SHA.parse().unwrap()),
                    error: Some("gone".to_owned()),
                }),
            }),
            ..healthy()
        };

        let json = to_json(&status);

        assert_eq!(json["queue"]["last_failure"], json!({ "target": SHA, "error": "gone" }));
        assert_eq!(
            json["model"],
            json!({ "name": "qwen2.5-coder:14b", "url": "http://127.0.0.1:11434", "ready": true })
        );
        assert_eq!(json["findings"], json!({ "open": 3 }));
    }

    #[test]
    fn one_line_escapes_and_cuts_by_characters() {
        assert_eq!(one_line("a\u{202E}b\tc", usize::MAX), "a\\u{202E}b\\tc");
        assert_eq!(one_line("naïve text", 5), "naïve…");
        assert_eq!(one_line("short", 5), "short");
    }
}
