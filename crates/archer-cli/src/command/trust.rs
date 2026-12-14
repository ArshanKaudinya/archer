//! `archer trust`: lets Archer run this repository's own tools, or stops it.

use std::path::Path;

use archer_core::context::analyzers::Analyzer;
use archer_core::git::Repo;
use archer_core::paths::Paths;
use archer_core::queue;
use archer_core::store::Store;
use archer_core::time::Timestamp;
use archer_core::trust;
use serde::Serialize;

use super::{open_existing_store, repository_code_analyzers, utc_day};
use crate::output::{Envelope, Failure, Message, Output};

/// Arguments of `archer trust`.
#[derive(Debug, Clone, Copy, clap::Args)]
pub(crate) struct Args {
    /// Stop trusting this repository.
    #[arg(long)]
    revoke: bool,
}

/// What this run found or did.
enum Outcome {
    Granted(Timestamp),
    AlreadyTrusted(Timestamp),
    Revoked,
    WasNotTrusted,
}

/// The version of [`Report`].
const REPORT_VERSION: u32 = 1;

/// What `--json` prints.
#[derive(Serialize)]
struct Report<'a> {
    git_dir: &'a Path,
    trusted: bool,
    since: Option<Timestamp>,
    changed: bool,
}

pub(crate) fn run(args: Args, out: &mut Output) -> Result<(), Failure> {
    let cwd = std::env::current_dir()
        .map_err(|error| Message(format!("could not read the current directory: {error}")))?;
    let repo = Repo::discover(&cwd)?;
    let outcome = if args.revoke { revoke(&repo)? } else { grant(&repo, Timestamp::now())? };

    if out.is_json() {
        let (trusted, since, changed) = match outcome {
            Outcome::Granted(since) => (true, Some(since), true),
            Outcome::AlreadyTrusted(since) => (true, Some(since), false),
            Outcome::Revoked => (false, None, true),
            Outcome::WasNotTrusted => (false, None, false),
        };
        let report = Report { git_dir: repo.common_dir(), trusted, since, changed };
        return Ok(out.json(&Envelope::new(REPORT_VERSION, report))?);
    }
    let message = match outcome {
        Outcome::Granted(_) => format!(
            "Archer will run this repository's own tools ({}) when it builds review context. \
             They run code from the repository. Undo with `archer trust --revoke`.",
            repository_code_analyzers().map(Analyzer::as_str).collect::<Vec<_>>().join(", ")
        ),
        Outcome::AlreadyTrusted(since) => {
            format!("This repository is already trusted, since {}.", utc_day(since))
        }
        Outcome::Revoked => "Archer will no longer run this repository's own tools.".to_owned(),
        Outcome::WasNotTrusted => "This repository was not trusted.".to_owned(),
    };
    Ok(out.line(message)?)
}

fn grant(repo: &Repo, now: Timestamp) -> Result<Outcome, Failure> {
    let paths = Paths::from_env()?;
    paths.create_data_dir()?;
    let mut store = Store::open(&paths.database())?;
    let id = queue::register_repo(&mut store, repo.common_dir(), now)?;
    Ok(match trust::grant(&mut store, id, repo, now)? {
        Some(since) => Outcome::AlreadyTrusted(since),
        None => Outcome::Granted(now),
    })
}

/// Creates no database and registers no repository: one that is not there is not trusted.
fn revoke(repo: &Repo) -> Result<Outcome, Failure> {
    let Some(mut store) = open_existing_store()? else {
        return Ok(Outcome::WasNotTrusted);
    };
    let Some(id) = queue::find_repo(&store, repo.common_dir())? else {
        return Ok(Outcome::WasNotTrusted);
    };
    Ok(match trust::revoke(&mut store, id)? {
        Some(_) => Outcome::Revoked,
        None => Outcome::WasNotTrusted,
    })
}
