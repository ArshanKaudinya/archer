//! `archer reviewer`: shows or chooses who reviews your commits.

use std::env;

use archer_core::config::{self, Config, ModelConfig};
use archer_core::escape;
use archer_core::model::{self, Provider};
use archer_core::paths::Paths;
use clap::builder::PossibleValuesParser;
use serde::Serialize;

use super::current_repo;
use crate::output::{Envelope, Failure, Output};

const LOCAL: &str = "local";

/// Arguments of `archer reviewer`.
#[derive(Debug, clap::Args)]
pub(crate) struct Args {
    /// Who reviews from the next commit on: a model on this computer, or the hosted model of a
    /// provider whose program you signed in to. Left out, shows who does now.
    #[arg(value_parser = PossibleValuesParser::new(
        [LOCAL].into_iter().chain(Provider::ALL.map(Provider::as_str))
    ))]
    reviewer: Option<String>,
}

/// The version of [`Report`].
const REPORT_VERSION: u32 = 1;

/// What `--json` prints.
#[derive(Serialize)]
struct Report<'a> {
    provider: Option<Provider>,
    model: &'a str,
    changed: bool,
}

pub(crate) fn run(args: &Args, out: &mut Output) -> Result<(), Failure> {
    let paths = Paths::from_env()?;
    let changed = match args.reviewer.as_deref() {
        None => false,
        Some(LOCAL) => config::choose_reviewer(&paths, None)?,
        Some(name) => {
            let provider = name.parse::<Provider>()?;
            let current = Config::load(&paths, None)?.config.model;
            let asked = ModelConfig { provider: Some(provider), ..current };
            let repo = current_repo()?;
            let folders = repo.as_ref().map(|repo| repo.own_folders()).unwrap_or_default();
            let search_path = env::var_os("PATH").unwrap_or_default();
            model::connect(&asked, &search_path, &folders, paths.cache_dir())?;
            config::choose_reviewer(&paths, Some(provider))?
        }
    };
    let ModelConfig { provider, name, .. } = Config::load(&paths, None)?.config.model;
    if out.is_json() {
        let report = Report { provider, model: &name, changed };
        return Ok(out.json(&Envelope::new(REPORT_VERSION, report))?);
    }
    let name = escape::for_display(&name);
    Ok(out.line(match provider {
        None => format!("The local model {name} reviews your commits."),
        Some(provider) => format!(
            "{name} reviews your commits, through `{provider}`. It is sent each change with its \
             context, and can read the project's committed files, without those Archer leaves out \
             of review. Undo with `archer reviewer {LOCAL}`."
        ),
    })?)
}
