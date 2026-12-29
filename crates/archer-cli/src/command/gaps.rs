//! `archer gaps`: lists and dismisses what the request check found.

use archer_core::config::Config;
use archer_core::escape::for_display;
use archer_core::paths::Paths;
use archer_core::queue;
use archer_core::request_check::{self, Gap, GapId, InvalidGapId, LastCheck};
use archer_core::time::Timestamp;
use serde::Serialize;

use super::{open_existing_store, required_repo};
use crate::output::{Envelope, Failure, Message, Output};

const SHORT_ID_CHARS: usize = 7;

/// Arguments of `archer gaps`.
#[derive(Debug, clap::Args)]
pub(crate) struct Args {
    #[command(subcommand)]
    action: Option<Action>,
}

#[derive(Debug, clap::Subcommand)]
enum Action {
    /// Remove a gap from the list, because it is wrong or no longer matters.
    Dismiss {
        /// The gap's number: 7 (or '#7').
        #[arg(value_parser = parse_id)]
        id: GapId,
    },
}

fn parse_id(text: &str) -> Result<GapId, InvalidGapId> {
    text.strip_prefix('#').unwrap_or(text).parse()
}

/// The version of [`Listing`].
const LISTING_VERSION: u32 = 1;

/// What `archer gaps --json` prints.
#[derive(Serialize)]
struct Listing {
    /// Whether finished turns are checked now.
    enabled: bool,
    last_check: Option<LastCheck>,
    gaps: Vec<Gap>,
}

/// The version of [`Dismissal`].
const DISMISSAL_VERSION: u32 = 1;

/// What `archer gaps dismiss --json` prints.
#[derive(Serialize)]
struct Dismissal {
    id: GapId,
    changed: bool,
}

pub(crate) fn run(args: &Args, out: &mut Output) -> Result<(), Failure> {
    match args.action {
        None => list(out),
        Some(Action::Dismiss { id }) => dismiss(id, out),
    }
}

fn list(out: &mut Output) -> Result<(), Failure> {
    let repo = required_repo()?;
    let loaded = Config::load(&Paths::from_env()?, None)?;
    out.config_warnings(&loaded.warnings);
    let enabled = loaded.config.request_check.enabled;
    let mut listing = Listing { enabled, last_check: None, gaps: Vec::new() };
    if let Some(store) = open_existing_store()?
        && let Some(id) = queue::find_repo(&store, repo.common_dir())?
    {
        listing.last_check = request_check::last_check(&store, id)?;
        listing.gaps = request_check::gaps(&store, id)?;
    }
    if out.is_json() {
        return Ok(out.json(&Envelope::new(LISTING_VERSION, listing))?);
    }
    for line in lines(&listing) {
        out.line(line)?;
    }
    Ok(())
}

fn lines(listing: &Listing) -> Vec<String> {
    let mut lines = Vec::new();
    for gap in &listing.gaps {
        lines.push(format!("#{}  You asked: \"{}\"", gap.id, for_display(&gap.asked)));
        lines.push(format!("    What you got: {}", for_display(&gap.got)));
        lines.push(format!("    What goes wrong: {}", for_display(&gap.consequence)));
        lines.push(format!(
            "    In commits {}..{}, found {}",
            short(&gap.base_commit),
            short(&gap.head_commit),
            gap.found_at.utc_date()
        ));
        lines.push(String::new());
    }
    if listing.gaps.is_empty() {
        lines.push("No gaps.".to_owned());
    } else {
        lines.push(
            "A hosted model found these, so check them. `archer gaps dismiss <number>` removes one."
                .to_owned(),
        );
    }
    match &listing.last_check {
        Some(LastCheck { finished_at, error: Some(error) }) => lines.push(format!(
            "The last turn could not be checked ({} {}): {}",
            finished_at.utc_date(),
            finished_at.utc_clock(),
            for_display(error)
        )),
        Some(LastCheck { finished_at, error: None }) => lines.push(format!(
            "Last checked: {} {}.",
            finished_at.utc_date(),
            finished_at.utc_clock()
        )),
        None if listing.enabled => lines.push("No turn has been checked here yet.".to_owned()),
        None => {}
    }
    if !listing.enabled {
        lines.push(
            "The request check is off. To turn it on, set `enabled = true` under `[request_check]` \
             in your global config; it sends your requests and commits to a hosted model, \
             through your `claude` or, with `provider = \"codex\"`, your `codex`."
                .to_owned(),
        );
    }
    lines
}

fn short(commit: &str) -> &str {
    commit.get(..SHORT_ID_CHARS).unwrap_or(commit)
}

fn dismiss(id: GapId, out: &mut Output) -> Result<(), Failure> {
    let dismissed = match open_existing_store()? {
        Some(mut store) => request_check::dismiss(&mut store, id, Timestamp::now())?,
        None => None,
    };
    let Some(changed) = dismissed else {
        return Err(Box::new(Message(format!("there is no gap #{id}"))));
    };
    if out.is_json() {
        return Ok(out.json(&Envelope::new(DISMISSAL_VERSION, Dismissal { id, changed }))?);
    }
    Ok(out.line(if changed {
        format!("Dismissed #{id}.")
    } else {
        format!("#{id} was already dismissed.")
    })?)
}
