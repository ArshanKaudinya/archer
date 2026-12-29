//! Screening: one yes or no question per kind of defect, about one call of the plan. The
//! answers say which kinds are worth investigating.

use super::kinds::Kind;
use super::{
    Asking, Cut, Judged, Review, ReviewError, Stage, ask_yes_no, calibration, delimited_task,
};

pub(super) const INSTRUCTIONS: &str = include_str!("../../prompts/screening.md");

/// The end of the user message that asks about `kind`.
pub(super) fn task(kind: Kind) -> String {
    delimited_task("question", &kind.named_in(INSTRUCTIONS))
}

/// What screening one call found.
pub(super) enum Screened {
    /// Every kind was asked about: those the model answered, each with its suspicion, the most
    /// suspicious first, and those it answered with neither yes nor no.
    Ranked { suspicious_first: Vec<(Kind, f64)>, unanswered: Vec<Kind> },
    /// A prompt may have been cut.
    Cut(Cut),
    /// The time ran out before every kind was asked about.
    OutOfTime,
}

/// Asks about each of `kinds`, one after another, so that the model server reads
/// `user_start` once.
pub(super) fn screen(
    asking: &Asking<'_>,
    chunk: u32,
    user_start: &str,
    kinds: &[Kind],
    review: &mut Review,
) -> Result<Screened, ReviewError> {
    let mut suspicious_first: Vec<(Kind, f64)> = Vec::with_capacity(kinds.len());
    let mut unanswered = Vec::new();
    for &kind in kinds {
        let user = format!("{user_start}{}", task(kind));
        match ask_yes_no(asking, Stage::Screening { kind, chunk }, &user, review)? {
            Judged::Probability(yes) => {
                suspicious_first.push((kind, calibration::suspicion(kind, yes)));
            }
            Judged::Neither => unanswered.push(kind),
            Judged::Cut(cut) => return Ok(Screened::Cut(cut)),
            Judged::OutOfTime => return Ok(Screened::OutOfTime),
        }
    }
    // A stable sort, so equally suspicious kinds stay in the order asked.
    suspicious_first.sort_by(|(_, a), (_, b)| b.total_cmp(a));
    Ok(Screened::Ranked { suspicious_first, unanswered })
}
