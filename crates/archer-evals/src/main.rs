//! `archer-evals`: measures how well Archer reviews, by running the real `archer` binary on
//! small repositories with known bugs, against the local model. See `evals/README.md`.

mod case;
mod compare;
mod report;
mod runner;
mod score;
mod sweep;

use std::os::unix::process::ExitStatusExt;
use std::path::{Path, PathBuf};
use std::process::{ExitCode, ExitStatus};
use std::time::{SystemTime, UNIX_EPOCH};

use clap::builder::{PossibleValue, PossibleValuesParser, TypedValueParser};
use clap::{Parser, Subcommand};
use rustix::process::{Signal, getpid, kill_process};
use serde_json::Value;

use crate::case::Set;
use crate::compare::Comparison;
use crate::report::Report;
use crate::runner::{GUARD_ENGINE, Settings, Stage};
use crate::sweep::Sweep;

/// Measures how well Archer reviews, on the cases in `evals/cases/`.
///
/// Run it from the root of the Archer repository, with the local model server running.
#[derive(Debug, Parser)]
#[command(
    name = "archer-evals",
    long_about = None,
    args_conflicts_with_subcommands = true,
    disable_help_subcommand = true
)]
struct Cli {
    /// The set of cases to run. Tune prompts on `dev` only.
    #[arg(long, default_value_t = Set::Dev, value_parser = set_parser())]
    set: Set,
    /// Run only this case. Repeat it to run several.
    #[arg(long = "case", value_name = "NAME")]
    cases: Vec<String>,
    /// How many times to review each case.
    #[arg(long, default_value_t = 3, value_parser = clap::value_parser!(u32).range(1..=100))]
    runs: u32,
    /// The model to review with, instead of Archer's default.
    #[arg(long)]
    model: Option<String>,
    /// Review with this stage, which Archer leaves off by default, to measure what it adds.
    /// Repeat it for several.
    #[arg(long, value_name = "STAGE", value_parser = stage_parser())]
    with: Vec<Stage>,
    /// A new or empty folder for the repositories and Archer's home, by default
    /// `target/evals/<unix time>`.
    #[arg(long)]
    work: Option<PathBuf>,
    /// Print one JSON object with every run and the totals.
    #[arg(long)]
    json: bool,
    #[command(subcommand)]
    command: Option<Command>,
}

fn set_parser() -> impl TypedValueParser<Value = Set> {
    PossibleValuesParser::new(Set::ALL.map(Set::as_str)).try_map(|text| text.parse::<Set>())
}

fn stage_parser() -> impl TypedValueParser<Value = Stage> {
    let values = Stage::ALL.map(|stage| PossibleValue::new(stage.as_str()).help(stage_help(stage)));
    PossibleValuesParser::new(values).try_map(|text| text.parse::<Stage>())
}

/// What `--help` says each stage does.
fn stage_help(stage: Stage) -> &'static str {
    match stage {
        Stage::Refutation => {
            "The second call that tries to refute each finding that could be delivered"
        }
    }
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Compares two reports that `--json` printed, case by case, and says whether the
    /// difference is more than noise.
    Compare {
        before: PathBuf,
        after: PathBuf,
        /// Print one JSON object.
        #[arg(long)]
        json: bool,
    },
    /// Shows what a report that `--json` printed would have scored at other minimums of
    /// confidence, without asking the model.
    Sweep {
        report: PathBuf,
        /// Print one JSON object.
        #[arg(long)]
        json: bool,
    },
    /// Runs the engine and stops it when the runner ends.
    #[command(name = GUARD_ENGINE, hide = true)]
    GuardEngine { archer: PathBuf },
}

fn main() -> ExitCode {
    let mut cli = Cli::parse();
    let done = match cli.command.take() {
        Some(Command::GuardEngine { archer }) => match runner::guard_engine(&archer) {
            Ok(status) => return ended_as(status),
            Err(error) => Err(error.to_string()),
        },
        Some(Command::Compare { before, after, json }) => compare(&before, &after, json),
        Some(Command::Sweep { report, json }) => sweep(&report, json),
        None => run(cli),
    };
    match done {
        Ok(()) => ExitCode::SUCCESS,
        Err(message) => {
            eprintln!("archer-evals: {message}");
            ExitCode::FAILURE
        }
    }
}

fn compare(before: &Path, after: &Path, json: bool) -> Result<(), String> {
    let before = Report::read(before).map_err(|error| error.to_string())?;
    let after = Report::read(after).map_err(|error| error.to_string())?;
    let comparison = Comparison::of(&before, &after).map_err(|error| error.to_string())?;
    print_as(json, || comparison.json(), || comparison.text());
    Ok(())
}

fn sweep(report: &Path, json: bool) -> Result<(), String> {
    let report = Report::read(report).map_err(|error| error.to_string())?;
    let sweep = Sweep::of(&report).map_err(|error| error.to_string())?;
    print_as(json, || sweep.json(), || sweep.text());
    Ok(())
}

fn print_as(json: bool, as_json: impl Fn() -> Value, as_text: impl Fn() -> String) {
    if json {
        println!("{}", as_json());
    } else {
        print!("{}", as_text());
    }
}

/// Ends as the engine did, by the same signal or with the same code, so that the runner
/// reports how the engine itself ended.
fn ended_as(status: ExitStatus) -> ExitCode {
    if let Some(signal) = status.signal().and_then(Signal::from_named_raw) {
        let _ = kill_process(getpid(), signal);
    }
    status.code().and_then(|code| u8::try_from(code).ok()).map_or(ExitCode::FAILURE, ExitCode::from)
}

fn run(cli: Cli) -> Result<(), String> {
    let cwd = std::env::current_dir()
        .map_err(|error| format!("could not read the current directory: {error}"))?;
    let cases = case::load(&cwd.join("evals/cases"), cli.set, &cli.cases)
        .map_err(|error| error.to_string())?;
    let work = cli.work.unwrap_or_else(|| {
        let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default();
        PathBuf::from("target/evals").join(now.as_secs().to_string())
    });
    let settings =
        Settings { runs: cli.runs, model: cli.model, work: cwd.join(work), with: cli.with };
    let report = runner::run(cli.set, &cases, &settings).map_err(|error| error.to_string())?;
    print_as(cli.json, || report.json(), || report.text());
    Ok(())
}

#[cfg(test)]
mod tests {
    use clap::{CommandFactory, Parser};

    use super::{Cli, Set, Stage};

    #[test]
    fn cli_definition_is_valid() {
        Cli::command().debug_assert();
    }

    #[test]
    fn set_and_stage_take_their_names_and_set_defaults_to_dev() {
        let default = Cli::try_parse_from(["archer-evals"]).unwrap();
        let chosen =
            Cli::try_parse_from(["archer-evals", "--set", "heldout", "--with", "refutation"])
                .unwrap();

        assert_eq!((default.set, default.with), (Set::Dev, Vec::new()));
        assert_eq!((chosen.set, chosen.with), (Set::Heldout, vec![Stage::Refutation]));
        assert!(Cli::try_parse_from(["archer-evals", "--set", "Dev"]).is_err());
    }

    #[test]
    fn help_describes_each_stage() {
        let help = Cli::command().render_long_help().to_string();

        assert!(
            help.contains(
                "- refutation: The second call that tries to refute each finding that could be \
                 delivered"
            ),
            "{help}"
        );
    }
}
