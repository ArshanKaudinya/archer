//! `archer-evals`: measures how well Archer reviews, by running the real `archer` binary on
//! small repositories with known bugs, against the local model. See `evals/README.md`.

mod case;
mod report;
mod runner;
mod score;

use std::path::PathBuf;
use std::process::ExitCode;
use std::time::{SystemTime, UNIX_EPOCH};

use clap::Parser;

use crate::case::Set;
use crate::runner::{Settings, Stage};

/// Measures how well Archer reviews, on the cases in `evals/cases/`.
///
/// Run it from the root of the Archer repository, with the local model server running.
#[derive(Debug, Parser)]
#[command(name = "archer-evals", long_about = None)]
struct Cli {
    /// The set of cases to run. Tune prompts on `dev` only.
    #[arg(long, value_enum, default_value_t = Set::Dev)]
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
    /// Review without this stage, to measure what it adds. Repeat it for several.
    #[arg(long, value_enum, value_name = "STAGE")]
    without: Vec<Stage>,
    /// A new or empty folder for the repositories and Archer's home
    /// [default: target/evals/<unix time>].
    #[arg(long)]
    work: Option<PathBuf>,
    /// Print one JSON object with every run and the totals.
    #[arg(long)]
    json: bool,
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    match run(cli) {
        Ok(()) => ExitCode::SUCCESS,
        Err(message) => {
            eprintln!("archer-evals: {message}");
            ExitCode::FAILURE
        }
    }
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
        Settings { runs: cli.runs, model: cli.model, work: cwd.join(work), without: cli.without };
    let report = runner::run(cli.set, &cases, &settings).map_err(|error| error.to_string())?;
    if cli.json {
        println!("{}", report.json());
    } else {
        print!("{}", report.text());
    }
    Ok(())
}
