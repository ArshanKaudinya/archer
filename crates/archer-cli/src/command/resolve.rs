//! `archer resolve`: marks a finding accepted, rejected or fixed.

use archer_core::agent::Agent;
use archer_core::finding::{self, Actor, FindingError, FindingId, Resolution, State, Verdict};
use archer_core::time::Timestamp;
use clap::builder::{PossibleValue, PossibleValuesParser, TypedValueParser};
use serde::Serialize;

use archer_core::store::Store;

use super::{finding_failure, no_such_finding, open_existing_store, parse_id};
use crate::output::{Failure, Message, Output};

/// Recorded for an accepted or fixed verdict given without `--reason`.
const NO_REASON: &str = "no reason given";

/// Arguments of `archer resolve`.
#[derive(Debug, clap::Args)]
pub(crate) struct Args {
    /// The finding's number: 43 (or '#43').
    #[arg(value_parser = parse_id)]
    id: FindingId,

    /// What the finding turned out to be. `accept`, `reject` and `fix` work too.
    #[arg(value_name = "VERDICT", value_parser = verdict_parser())]
    verdict: Verdict,

    /// Why. Needed to reject a finding, so that it is not raised again.
    #[arg(long, value_name = "TEXT")]
    reason: Option<String>,

    /// The coding agent giving the verdict, for agents resolving the findings delivered to
    /// them.
    #[arg(long, hide = true, value_name = "AGENT")]
    agent: Option<Agent>,
}

/// What `--json` prints.
#[derive(Serialize)]
struct Resolved {
    v: u32,
    id: FindingId,
    state: State,
    changed: bool,
}

pub(crate) fn run(args: Args, out: &mut Output) -> Result<(), Failure> {
    let Args { id, verdict, reason, agent } = args;
    let actor = agent.map_or(Actor::User, Actor::Agent);
    let Some(mut store) = open_existing_store()? else {
        return Err(no_such_finding(id));
    };
    let reason = reason.filter(|reason| !reason.trim().is_empty());
    let resolution = match (reason.as_deref(), verdict) {
        (None, Verdict::Rejected) => already_rejected(&store, id)?,
        (reason, _) => finding::resolve(
            &mut store,
            id,
            verdict,
            reason.unwrap_or(NO_REASON),
            actor,
            None,
            Timestamp::now(),
        )
        .map_err(|error| match error {
            FindingError::OnlyUserMayOverride { id } if agent.is_some() => Box::new(Message(
                format!("#{id} was rejected, and only the user can accept it again."),
            )),
            error => finding_failure(error),
        })?,
    };

    let state = verdict.state();
    let changed = resolution == Resolution::Changed;
    if out.is_json() {
        return Ok(out.json(&Resolved { v: 1, id, state, changed })?);
    }
    let message = match (changed, verdict) {
        (false, _) => format!("#{id} is already {state}."),
        (true, Verdict::Accepted) => format!("Accepted #{id}."),
        (true, Verdict::Rejected) => format!("Rejected #{id}."),
        (true, Verdict::Fixed) => format!("Marked #{id} as fixed."),
    };
    Ok(out.line(message)?)
}

/// A rejection without a reason changes nothing if the finding is already rejected, and
/// is refused otherwise: the reason is what keeps the same finding from being raised again.
fn already_rejected(store: &Store, id: FindingId) -> Result<Resolution, Failure> {
    let finding = finding::get(store, id)?.ok_or_else(|| no_such_finding(id))?;
    if finding.state == State::Rejected {
        return Ok(Resolution::Unchanged);
    }
    Err(Box::new(Message(format!(
        "rejecting #{id} needs a reason, so that the same finding is not raised again; add \
         --reason <text>"
    ))))
}

/// The verb a user may type instead of the verdict's name.
fn verb(verdict: Verdict) -> &'static str {
    match verdict {
        Verdict::Accepted => "accept",
        Verdict::Rejected => "reject",
        Verdict::Fixed => "fix",
    }
}

fn verdict_parser() -> impl TypedValueParser<Value = Verdict> {
    let values =
        Verdict::ALL.map(|verdict| PossibleValue::new(verdict.as_str()).alias(verb(verdict)));
    PossibleValuesParser::new(values).try_map(|text| {
        Verdict::ALL
            .into_iter()
            .find(|&verdict| verb(verdict) == text)
            .map_or_else(|| text.parse::<Verdict>(), Ok)
    })
}
