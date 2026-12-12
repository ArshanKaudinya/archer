//! `archer` with no command: runs the review engine and shows what it does.
//!
//! Ctrl-C ends the process without a signal handler. That is the designed way to stop: the
//! operating system releases the engine lock, the next start replaces the socket, and a
//! review that was cut off runs again.

use std::io::{self, Write};

use archer_core::config::{Config, ConfigWarning};
use archer_core::engine::{self, Activity, Connect, Start};
use archer_core::git::{GitError, Repo};
use archer_core::model::{Backend, Ollama};
use archer_core::paths::Paths;
use archer_core::review::Budget;
use archer_core::time::Timestamp;
use serde::Serialize;
use serde_json::json;

use crate::output::{Failure, Message, Output};

const SECONDS_PER_DAY: i64 = 24 * 60 * 60;

/// Arguments of `archer`.
#[derive(Debug, clap::Args)]
pub(crate) struct Args {}

/// One activity as a JSON line.
#[derive(Serialize)]
struct ActivityLine<'a> {
    v: u32,
    #[serde(flatten)]
    activity: &'a Activity,
    at: Timestamp,
}

pub(crate) fn run(_args: Args, out: &mut Output) -> Result<(), Failure> {
    let paths = Paths::from_env()?;
    let repo = current_repo()?;
    let loaded = Config::load(&paths, repo.as_ref().map(Repo::worktree))?;
    for warning in &loaded.warnings {
        warn(out, warning)?;
    }
    let model = loaded.config.model;
    let budget = Budget { context_tokens: model.context_tokens };
    let name = model.name.clone();
    let connect: Connect = Box::new(move || {
        Ollama::connect(&model.url, &model.name, model.timeout)
            .map(|ollama| Box::new(ollama) as Box<dyn Backend>)
    });

    let engine = match engine::start(&paths, connect, budget)? {
        Start::Started(engine) => engine,
        Start::AlreadyRunning => {
            if out.is_json() {
                out.json(&json!({ "v": 1, "kind": "already_running" }))?;
            } else {
                out.line("Archer is already running. See `archer status`.")?;
            }
            return Ok(());
        }
    };

    if !out.is_json() {
        out.line(format_args!(
            "archer {} · model {name} · watching for commits (Ctrl-C to stop)",
            archer_core::VERSION
        ))?;
    }
    let stop = engine.stop_handle();
    let mut write_failure = None;
    let ran = engine.run(|activity| {
        if write_failure.is_some() {
            return;
        }
        if let Err(error) = show(out, activity, Timestamp::now()) {
            write_failure = Some(error);
            stop.stop();
        }
    });
    ran?;
    match write_failure {
        Some(error) => Err(error.into()),
        None => Ok(()),
    }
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

fn warn(out: &mut Output, warning: &ConfigWarning) -> io::Result<()> {
    if out.is_json() {
        out.json(&json!({ "v": 1, "kind": "warning", "message": warning.to_string() }))
    } else {
        writeln!(io::stderr().lock(), "warning: {warning}")
    }
}

fn show(out: &mut Output, activity: &Activity, at: Timestamp) -> io::Result<()> {
    if out.is_json() {
        out.json(&ActivityLine { v: 1, activity, at })
    } else {
        out.line(format_args!("{} {activity}", clock(at)))
    }
}

/// The time of day of `at` in UTC, as `HH:MM:SSZ`. The standard library cannot read the
/// local time zone, and the `Z` says so rather than pass UTC off as local time.
fn clock(at: Timestamp) -> String {
    let seconds = at.as_millis().div_euclid(1000).rem_euclid(SECONDS_PER_DAY);
    format!("{:02}:{:02}:{:02}Z", seconds / 3600, seconds / 60 % 60, seconds % 60)
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use archer_core::engine::Activity;
    use archer_core::time::Timestamp;

    use super::{ActivityLine, clock};

    #[test]
    fn the_clock_shows_utc_time_of_day() {
        assert_eq!(clock(Timestamp::from_millis(0)), "00:00:00Z");
        assert_eq!(clock(Timestamp::from_millis(1_765_532_405_999)), "09:40:05Z");
        assert_eq!(clock(Timestamp::from_millis(-1)), "23:59:59Z");
    }

    #[test]
    fn a_json_line_carries_the_version_the_activity_and_its_time() {
        let activity = Activity::Listening { socket: PathBuf::from("/s/archer.sock") };
        let line = ActivityLine { v: 1, activity: &activity, at: Timestamp::from_millis(7) };

        assert_eq!(
            serde_json::to_string(&line).unwrap(),
            r#"{"v":1,"kind":"listening","socket":"/s/archer.sock","at":7}"#
        );
    }
}
