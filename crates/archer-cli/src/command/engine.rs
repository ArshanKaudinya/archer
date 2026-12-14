//! `archer` with no command: runs the review engine and shows what it does, on the live
//! screen in a terminal, or else as one line per activity.
//!
//! Ctrl-C ends the process without waiting for the engine. That is the designed way to stop
//! at once: the operating system releases the engine lock, the next start replaces the
//! socket, and a review that was cut off runs again.

use std::env;
use std::io;
use std::process::ExitCode;

use archer_core::config::Config;
use archer_core::engine::{self, Activity, Connect, Setup, Start};
use archer_core::escape;
use archer_core::git::Repo;
use archer_core::model::{Backend, Ollama};
use archer_core::paths::Paths;
use archer_core::time::Timestamp;
use serde::Serialize;
use serde_json::json;

use super::context::home_instructions;
use super::ui::terminal::{Attached, Shown, shown};
use super::{current_repo, live};
use crate::output::{Envelope, Failure, Output};

const SECONDS_PER_DAY: i64 = 24 * 60 * 60;

/// The version of the line `--json` prints when the engine is already running.
const ALREADY_RUNNING_VERSION: u32 = 1;

/// One activity as a JSON line.
#[derive(Serialize)]
struct ActivityLine<'a> {
    #[serde(flatten)]
    activity: &'a Activity,
    at: Timestamp,
}

/// Runs the engine until it is stopped, on the live screen or as lines as [`shown`] says,
/// and says what the process exits with.
pub(crate) fn run(out: &mut Output, plain: bool) -> Result<ExitCode, Failure> {
    let paths = Paths::from_env()?;
    let repo = current_repo()?;
    let loaded = Config::load(&paths, repo.as_ref().map(Repo::worktree))?;
    out.config_warnings(&loaded.warnings);
    let model = loaded.config.model;
    let name = escape::for_display(&model.name).into_owned();
    let on_screen = shown(&Attached::now(), out.is_json(), plain) == Shown::Screen;
    let connect: Connect = Box::new(move || {
        Ollama::connect(&model.url, &model.name, model.timeout)
            .map(|ollama| Box::new(ollama) as Box<dyn Backend>)
    });
    let search_path = env::var_os("PATH").unwrap_or_default();
    let setup = Setup {
        connect,
        notifier: engine::desktop_notifier(search_path.clone()),
        search_path,
        home_instructions: home_instructions(),
    };

    let engine = match engine::start(&paths, setup)? {
        Start::Started(engine) => engine,
        Start::AlreadyRunning => {
            if out.is_json() {
                out.json(&Envelope::new(
                    ALREADY_RUNNING_VERSION,
                    json!({ "kind": "already_running" }),
                ))?;
            } else {
                out.line("Archer is already running. See `archer status`.")?;
            }
            return Ok(ExitCode::SUCCESS);
        }
    };

    if on_screen {
        return live::run(engine, &paths, name);
    }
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
        None => Ok(ExitCode::SUCCESS),
    }
}

fn show(out: &mut Output, activity: &Activity, at: Timestamp) -> io::Result<()> {
    if activity.is_progress() {
        Ok(())
    } else if out.is_json() {
        out.json(&Envelope::new(activity.json_version(), ActivityLine { activity, at }))
    } else {
        out.line(format_args!("{} {activity}", clock(at)))
    }
}

/// The time of day of `at` in UTC, as `HH:MM:SSZ`. The standard library cannot read the
/// local time zone, and the `Z` says so rather than pass UTC off as local time.
pub(crate) fn clock(at: Timestamp) -> String {
    let seconds = at.as_millis().div_euclid(1000).rem_euclid(SECONDS_PER_DAY);
    format!("{:02}:{:02}:{:02}Z", seconds / 3600, seconds / 60 % 60, seconds % 60)
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use archer_core::engine::Activity;
    use archer_core::time::Timestamp;

    use super::{ActivityLine, clock};
    use crate::output::Envelope;

    #[test]
    fn the_clock_shows_utc_time_of_day() {
        assert_eq!(clock(Timestamp::from_millis(0)), "00:00:00Z");
        assert_eq!(clock(Timestamp::from_millis(1_765_532_405_999)), "09:40:05Z");
        assert_eq!(clock(Timestamp::from_millis(-1)), "23:59:59Z");
    }

    #[test]
    fn a_json_line_carries_the_version_the_activity_and_its_time() {
        let activity = Activity::Listening { socket: PathBuf::from("/s/archer.sock") };
        let line = ActivityLine { activity: &activity, at: Timestamp::from_millis(7) };

        assert_eq!(
            serde_json::to_string(&Envelope::new(activity.json_version(), line)).unwrap(),
            r#"{"v":1,"kind":"listening","socket":"/s/archer.sock","at":7}"#
        );
    }
}
