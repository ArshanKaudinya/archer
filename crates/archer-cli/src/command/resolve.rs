//! `archer resolve`: marks a finding accepted, rejected or fixed.

use archer_core::agent::Agent;
use archer_core::finding::{self, Actor, FindingError, FindingId, Resolution, State, Verdict};
use archer_core::time::Timestamp;
use clap::builder::{PossibleValue, PossibleValuesParser, TypedValueParser};
use serde::Serialize;

use archer_core::store::Store;

use super::{finding_failure, no_such_finding, open_existing_store, parse_id};
use crate::output::{Envelope, Failure, Message, Output};

/// Recorded for an accepted or fixed verdict given without a reason.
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
    #[arg(long, hide = true, value_name = "AGENT", value_parser = agent_parser())]
    agent: Option<Agent>,
}

/// The version of [`Resolved`].
const RESOLVED_VERSION: u32 = 1;

/// What `--json` prints.
#[derive(Serialize)]
struct Resolved {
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
    let resolution = record(&mut store, id, verdict, reason.as_deref(), actor).map_err(
        |refusal| match refusal {
            Refusal::NoReason => Box::new(Message(reason_needed(id, "add --reason <text>"))),
            Refusal::Failed(failure) => failure,
        },
    )?;

    if out.is_json() {
        let changed = resolution == Resolution::Changed;
        return Ok(out.json(&Envelope::new(
            RESOLVED_VERSION,
            Resolved { id, state: verdict.state(), changed },
        ))?);
    }
    Ok(out.line(summary(id, verdict, resolution))?)
}

/// Why a verdict was not recorded.
pub(crate) enum Refusal {
    /// A rejection without a reason, of a finding that is not rejected already.
    NoReason,
    /// Any other refusal or failure, in the user's words.
    Failed(Failure),
}

/// Records `verdict` on finding `id` as `actor`'s, by the rules of `archer resolve`: a blank
/// reason counts as none, and a rejection needs one unless the finding is rejected already.
pub(crate) fn record(
    store: &mut Store,
    id: FindingId,
    verdict: Verdict,
    reason: Option<&str>,
    actor: Actor,
) -> Result<Resolution, Refusal> {
    let reason = reason.filter(|reason| !reason.trim().is_empty());
    if let (None, Verdict::Rejected) = (reason, verdict) {
        return already_rejected(store, id);
    }
    finding::resolve(store, id, verdict, reason.unwrap_or(NO_REASON), actor, None, Timestamp::now())
        .map_err(|error| {
            Refusal::Failed(match error {
                FindingError::OnlyUserMayOverride { id } if matches!(actor, Actor::Agent(_)) => {
                    Box::new(Message(format!(
                        "#{id} was rejected, and only the user can accept it again."
                    )))
                }
                error => finding_failure(error),
            })
        })
}

/// What a recorded verdict is reported as: `Rejected #43.`, or `#43 is already rejected.` An
/// accepted finding leaves the list with its bug still in the code, so its report says so.
pub(crate) fn summary(id: FindingId, verdict: Verdict, resolution: Resolution) -> String {
    match (resolution, verdict) {
        (Resolution::Unchanged, _) => format!("#{id} is already {}.", verdict.state()),
        (Resolution::Changed, Verdict::Accepted) => {
            format!("Accepted #{id} as a real bug. It stays under \"accepted\" until it is fixed.")
        }
        (Resolution::Changed, Verdict::Rejected) => format!("Rejected #{id}."),
        (Resolution::Changed, Verdict::Fixed) => format!("Marked #{id} as fixed."),
    }
}

/// The refusal of a rejection of `id` without a reason, ending with `how_to_give_one`.
pub(crate) fn reason_needed(id: FindingId, how_to_give_one: &str) -> String {
    format!(
        "rejecting #{id} needs a reason, so that the same finding is not raised again; \
         {how_to_give_one}"
    )
}

/// A rejection without a reason changes nothing if the finding is already rejected, and
/// is refused otherwise: the reason is what keeps the same finding from being raised again.
fn already_rejected(store: &Store, id: FindingId) -> Result<Resolution, Refusal> {
    match finding::get(store, id) {
        Ok(Some(finding)) if finding.state == State::Rejected => Ok(Resolution::Unchanged),
        Ok(Some(_)) => Err(Refusal::NoReason),
        Ok(None) => Err(Refusal::Failed(no_such_finding(id))),
        Err(error) => Err(Refusal::Failed(finding_failure(error))),
    }
}

/// The verb a user may type instead of the verdict's name.
fn verb(verdict: Verdict) -> &'static str {
    match verdict {
        Verdict::Accepted => "accept",
        Verdict::Rejected => "reject",
        Verdict::Fixed => "fix",
    }
}

/// Parses `--agent`, so that `--help` lists every agent Archer supports.
pub(super) fn agent_parser() -> impl TypedValueParser<Value = Agent> {
    PossibleValuesParser::new(Agent::ALL.map(Agent::as_str)).try_map(|text| text.parse::<Agent>())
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

#[cfg(test)]
mod tests {
    use clap::{Arg, Command};

    use super::*;

    #[test]
    fn agent_parser_lists_and_takes_every_agent_and_nothing_else() {
        let command = Command::new("resolve")
            .arg(Arg::new("agent").long("agent").value_parser(agent_parser()));
        let listed: Vec<String> = command
            .get_arguments()
            .flat_map(Arg::get_possible_values)
            .map(|value| value.get_name().to_owned())
            .collect();

        assert_eq!(listed, ["claude", "codex", "cursor", "gemini"]);
        for agent in Agent::ALL {
            let matches = command
                .clone()
                .try_get_matches_from(["resolve", "--agent", agent.as_str()])
                .unwrap();
            assert_eq!(matches.get_one::<Agent>("agent"), Some(&agent));
        }
        assert!(command.try_get_matches_from(["resolve", "--agent", "Claude"]).is_err());
    }
}
