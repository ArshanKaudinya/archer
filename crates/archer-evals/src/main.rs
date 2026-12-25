//! `archer-evals`: measures how well Archer reviews, by running the real `archer` binary on
//! small repositories with known bugs, against the local model. See `evals/README.md`.

mod case;
mod compare;
mod record;
mod report;
mod runner;
mod score;
mod sweep;
mod variants;

use std::collections::BTreeSet;
use std::os::unix::process::ExitStatusExt;
use std::path::{Path, PathBuf};
use std::process::{ExitCode, ExitStatus};
use std::time::{SystemTime, UNIX_EPOCH};

use archer_core::model::Provider;
use clap::builder::{PossibleValue, PossibleValuesParser, TypedValueParser};
use clap::{Parser, Subcommand};
use rustix::process::{Signal, getpid, kill_process};
use serde_json::Value;

use crate::case::Set;
use crate::compare::Comparison;
use crate::record::Record;
use crate::report::{Report, Suite};
use crate::runner::{ChosenModel, GUARD_ENGINE, Settings, Stage};
use crate::sweep::Sweep;
use crate::variants::Variants;

const DEFAULT_SET: Set = Set::Dev;
const DEFAULT_RUNS: u32 = 3;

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
    /// The set of cases to run, `dev` by default. Tune prompts on `dev` only.
    #[arg(long, value_parser = set_parser())]
    set: Option<Set>,
    /// Run only this case. Repeat it to run several.
    #[arg(long = "case", value_name = "NAME")]
    cases: Vec<String>,
    /// How many times to review each case, 3 by default.
    #[arg(long, value_parser = clap::value_parser!(u32).range(1..=100))]
    runs: Option<u32>,
    /// The model to review with, instead of Archer's default.
    #[arg(long)]
    model: Option<String>,
    /// Review with this provider's hosted model, through its program, which must be signed in
    /// under any home: for `claude`, set `CLAUDE_CODE_OAUTH_TOKEN` to what `claude setup-token`
    /// prints; for `codex`, set `CODEX_HOME` to your own Codex folder.
    #[arg(long, conflicts_with = "model", value_parser = provider_parser())]
    provider: Option<Provider>,
    /// Review with this stage, which Archer leaves off by default, to measure what it adds.
    /// Repeat it for several.
    #[arg(long, value_name = "STAGE", value_parser = stage_parser())]
    with: Vec<Stage>,
    /// A new or empty folder for the repositories and Archer's home, by default
    /// `target/evals/<unix time>`.
    #[arg(long)]
    work: Option<PathBuf>,
    /// Finish the interrupted suite in this work folder, doing only the reviews it has no
    /// result of, and print the report of all of them. The suite's options are read from the
    /// folder; one given again must be the same.
    #[arg(long, value_name = "WORK", conflicts_with = "work")]
    resume: Option<PathBuf>,
    /// Print one JSON object with every run and the totals.
    #[arg(long)]
    json: bool,
    #[command(subcommand)]
    command: Option<Command>,
}

fn set_parser() -> impl TypedValueParser<Value = Set> {
    PossibleValuesParser::new(Set::ALL.map(Set::as_str)).try_map(|text| text.parse::<Set>())
}

fn provider_parser() -> impl TypedValueParser<Value = Provider> {
    PossibleValuesParser::new(Provider::ALL.map(Provider::as_str))
        .try_map(|text| text.parse::<Provider>())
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
    /// Says, from a report of the `paired` set that `--json` printed, how often the same
    /// defect was found beside each kind of companion, and whether the difference is more
    /// than noise.
    Variants {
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
        Some(Command::Variants { report, json }) => variants(&report, json),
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

fn variants(report: &Path, json: bool) -> Result<(), String> {
    let report = Report::read(report).map_err(|error| error.to_string())?;
    let variants = Variants::of(&report).map_err(|error| error.to_string())?;
    print_as(json, || variants.json(), || variants.text());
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
    let all_cases = cwd.join("evals/cases");
    let report = if let Some(work) = &cli.resume {
        let record = Record::open(&cwd.join(work)).map_err(|error| error.to_string())?;
        if let Some(option) = other_option(&cli, record.suite()) {
            return Err(format!(
                "the suite to resume did not begin with that {option}; leave {option} out, or \
                 start a new suite"
            ));
        }
        if record.is_complete() {
            record.into_report()
        } else {
            let suite = record.suite();
            let names: Vec<String> = suite.cases.iter().map(|case| case.name.clone()).collect();
            let cases =
                case::load(&all_cases, suite.set, &names).map_err(|error| error.to_string())?;
            runner::resume(record, &cases).map_err(|error| error.to_string())?
        }
    } else {
        let set = cli.set.unwrap_or(DEFAULT_SET);
        let cases = case::load(&all_cases, set, &cli.cases).map_err(|error| error.to_string())?;
        let work = cli.work.unwrap_or_else(|| {
            let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default();
            PathBuf::from("target/evals").join(now.as_secs().to_string())
        });
        let settings = Settings {
            runs: cli.runs.unwrap_or(DEFAULT_RUNS),
            model: match (cli.provider, cli.model) {
                (Some(provider), _) => ChosenModel::Hosted(provider),
                (None, Some(name)) => ChosenModel::Local(name),
                (None, None) => ChosenModel::Default,
            },
            work: cwd.join(work),
            with: cli.with,
        };
        runner::run(set, &cases, &settings).map_err(|error| error.to_string())?
    };
    print_as(cli.json, || report.json(), || report.text());
    Ok(())
}

/// The first option given that is not what `suite` runs with.
fn other_option(cli: &Cli, suite: &Suite) -> Option<&'static str> {
    let same_cases = || {
        let given: BTreeSet<&str> = cli.cases.iter().map(String::as_str).collect();
        given == suite.cases.iter().map(|case| case.name.as_str()).collect()
    };
    let same_stages = || Stage::ALL.iter().all(|s| cli.with.contains(s) == suite.with.contains(s));
    [
        ("--set", cli.set.is_some_and(|set| set != suite.set)),
        ("--case", !cli.cases.is_empty() && !same_cases()),
        ("--runs", cli.runs.is_some_and(|runs| runs != suite.runs_per_case)),
        ("--model", cli.model.as_ref().is_some_and(|model| *model != suite.model.name)),
        ("--provider", cli.provider.is_some() && cli.provider != suite.model.provider),
        ("--with", !cli.with.is_empty() && !same_stages()),
    ]
    .into_iter()
    .find_map(|(option, differs)| differs.then_some(option))
}

#[cfg(test)]
mod tests {
    use archer_core::model::Provider;
    use clap::{CommandFactory, Parser};

    use super::{Cli, Set, Stage, Suite, other_option};
    use crate::case::Kind;
    use crate::report::{CaseRef, Model};

    #[test]
    fn cli_definition_is_valid() {
        Cli::command().debug_assert();
    }

    #[test]
    fn set_and_stage_take_their_names() {
        let default = Cli::try_parse_from(["archer-evals"]).unwrap();
        let chosen =
            Cli::try_parse_from(["archer-evals", "--set", "heldout", "--with", "refutation"])
                .unwrap();

        assert_eq!((default.set, default.with), (None, Vec::new()));
        assert_eq!((chosen.set, chosen.with), (Some(Set::Heldout), vec![Stage::Refutation]));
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

    #[test]
    fn a_resumed_suite_takes_only_the_options_it_began_with() {
        let case = |name: &str| CaseRef {
            name: name.to_owned(),
            kind: Kind::Clean,
            id: None,
            variant: None,
        };
        let suite = Suite {
            set: Set::Dev,
            model: Model {
                name: "m:14b".to_owned(),
                url: Some("http://127.0.0.1:1".to_owned()),
                provider: None,
            },
            runs_per_case: 3,
            with: vec![Stage::Refutation],
            gate: None,
            cases: vec![case("a"), case("b")],
        };
        let other = |args: &[&str]| {
            let args = ["archer-evals", "--resume", "w"].iter().chain(args);
            other_option(&Cli::try_parse_from(args).unwrap(), &suite)
        };

        assert_eq!(other(&[]), None);
        assert_eq!(
            other(&[
                "--set",
                "dev",
                "--case",
                "b",
                "--case",
                "a",
                "--runs",
                "3",
                "--model",
                "m:14b",
                "--with",
                "refutation"
            ]),
            None
        );
        assert_eq!(other(&["--set", "heldout"]), Some("--set"));
        assert_eq!(other(&["--case", "a"]), Some("--case"));
        assert_eq!(other(&["--runs", "5"]), Some("--runs"));
        assert_eq!(other(&["--model", "m:32b"]), Some("--model"));
        assert_eq!(other(&["--provider", "codex"]), Some("--provider"));
        let hosted_suite = Suite {
            model: Model {
                name: "gpt-6-luna".to_owned(),
                url: None,
                provider: Some(Provider::Codex),
            },
            ..suite.clone()
        };
        let given = |provider| {
            let args = ["archer-evals", "--resume", "w", "--provider", provider];
            other_option(&Cli::try_parse_from(args).unwrap(), &hosted_suite)
        };
        assert_eq!((given("codex"), given("claude")), (None, Some("--provider")));
        let without_stages = Suite { with: Vec::new(), ..suite.clone() };
        let refutation =
            Cli::try_parse_from(["archer-evals", "--resume", "w", "--with", "refutation"]).unwrap();
        assert_eq!(other_option(&refutation, &without_stages), Some("--with"));
    }

    #[test]
    fn a_suite_has_one_model() {
        assert!({
            let args = ["archer-evals", "--provider", "codex", "--model", "m:14b"];
            Cli::try_parse_from(args).is_err()
        });
    }

    #[test]
    fn resume_and_work_are_not_given_together() {
        assert!(Cli::try_parse_from(["archer-evals", "--resume", "w", "--work", "w"]).is_err());
    }
}
