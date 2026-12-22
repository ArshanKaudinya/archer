//! Every number measured on the development set for the default model: what a kind's question
//! is usually answered, how many kinds are worth investigating, and how a verification's
//! probability and the suspicion of its kind become a confidence. `docs/review.md`
//! ("Tuning") says how to measure them again, which every change to a prompt they were
//! measured with needs.

use super::kinds::Kind;
use crate::finding::MinConfidence;
use crate::model::Probability;

/// How many kinds of a call are investigated, the most suspicious first.
pub(super) const INVESTIGATED_KINDS: usize = 3;

/// How the model usually answers the screening question of a kind: the mean and the standard
/// deviation of the [`log_odds`] of yes over the development set.
struct UsualAnswer {
    mean: f64,
    deviation: f64,
}

const fn usual_answer(kind: Kind) -> UsualAnswer {
    let (mean, deviation) = match kind {
        Kind::Condition => (-2.9822, 0.5679),
        Kind::Value => (-1.5433, 0.6189),
        Kind::Units => (-3.3473, 1.0095),
        Kind::Swallowed => (-1.2550, 0.5776),
        Kind::Cleanup => (-3.5899, 1.0146),
        Kind::Race => (-3.7693, 1.0686),
        Kind::Repeat => (-2.6970, 0.7015),
        Kind::State => (-2.9060, 0.9151),
        Kind::Contract => (-1.0050, 0.6486),
        Kind::Injection => (-3.4031, 1.3594),
        Kind::Access => (-3.2879, 0.9672),
        Kind::Secret => (-4.5031, 1.0202),
        Kind::Intent => (-1.3164, 0.4904),
    };
    UsualAnswer { mean, deviation }
}

/// The logistic regression of whether a finding was real on the [`log_odds`] of its
/// verification's yes and on the [`suspicion`] of its kind.
const VERIFICATION_WEIGHT: f64 = 1.354;
const SUSPICION_WEIGHT: f64 = 0.72;
const INTERCEPT: f64 = -0.322;

/// The most a suspicion counts for in a confidence, either way. The screening alone, which
/// text in the change may sway, never outvotes a verification that says no.
const SUSPICION_LIMIT: f64 = 3.0;

/// The suspicion of a finding whose kind was never screened: the average of those that were.
pub(super) const UNSCREENED: f64 = 0.0;

/// The least confidence worth keeping. Of the findings under it, 11 of 95 were real on the
/// development and validation sets.
const LEAST_KEPT: f64 = 0.2;

/// Keeps the log odds of a probability of 0 or 1 finite. The numbers above were measured
/// with it.
const SMOOTHING: f64 = 1e-4;

/// The natural logarithm of the odds of `probability`.
fn log_odds(probability: Probability) -> f64 {
    let yes = probability.get();
    ((yes + SMOOTHING) / (1.0 - yes + SMOOTHING)).ln()
}

/// How far the `probability` of yes to the screening question of `kind` is above what the
/// model usually answers, in standard deviations, so that kinds can be compared.
pub(super) fn suspicion(kind: Kind, probability: Probability) -> f64 {
    let UsualAnswer { mean, deviation } = usual_answer(kind);
    (log_odds(probability) - mean) / deviation
}

/// What `suspicion` adds to the log odds that a finding is real.
fn suspicion_term(suspicion: f64) -> f64 {
    SUSPICION_WEIGHT * suspicion.clamp(-SUSPICION_LIMIT, SUSPICION_LIMIT)
}

/// How likely a finding is to be real, from 0 to 1, when its verification found yes as
/// probable as `verified` and the screening of its call found its kind as suspicious as
/// `suspicion`. It is rounded to thousandths, finer than it was measured.
pub(super) fn confidence(verified: Probability, suspicion: f64) -> f64 {
    let exponent = VERIFICATION_WEIGHT * log_odds(verified) + suspicion_term(suspicion) + INTERCEPT;
    let share = 1.0 / (1.0 + (-exponent).exp());
    (share * 1000.0).round() / 1000.0
}

/// Whether a finding of `confidence` is too unlikely to be real to be kept as one. What
/// `min_confidence` lets through never is.
pub(crate) fn is_unlikely(confidence: f64, min_confidence: MinConfidence) -> bool {
    confidence < LEAST_KEPT.min(min_confidence.get())
}

/// The probability whose [`log_odds`] are `log_odds`.
#[cfg(test)]
fn probability_of(log_odds: f64) -> Probability {
    let odds = log_odds.exp();
    let yes = (odds * (1.0 + SMOOTHING) - SMOOTHING) / (1.0 + odds);
    Probability::new(yes.clamp(0.0, 1.0)).unwrap()
}

/// The probability of yes that makes `kind` suspicious by `deviations`.
#[cfg(test)]
pub(super) fn probability_at(kind: Kind, deviations: f64) -> Probability {
    let UsualAnswer { mean, deviation } = usual_answer(kind);
    probability_of(mean + deviations * deviation)
}

/// The probability of yes that gives a finding of a kind as suspicious as `suspicion` the
/// confidence `confidence`.
#[cfg(test)]
pub(super) fn probability_for(confidence: f64, suspicion: f64) -> Probability {
    let share = confidence.clamp(0.001, 0.999);
    let exponent = (share / (1.0 - share)).ln();
    probability_of((exponent - INTERCEPT - suspicion_term(suspicion)) / VERIFICATION_WEIGHT)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::review::pins;

    /// The hash of the prompts the numbers of this module were measured with.
    const MEASURED_WITH: &str = "eb61a5b9a7650e9c86e837c6ce283b5b11a87574ca57bc05daac2341e0d7b0f6";

    #[test]
    fn the_prompts_are_those_the_numbers_were_measured_with() {
        let actual = pins::kinds_hash();
        assert!(
            actual == MEASURED_WITH,
            "a prompt of screening, investigation or verification changed, so the numbers in \
             review/calibration.rs no longer describe its answers: measure them again as \
             docs/review.md (\"Tuning\") says, then pin {actual} in MEASURED_WITH"
        );
    }

    fn probability(yes: f64) -> Probability {
        Probability::new(yes).unwrap()
    }

    #[test]
    fn suspicion_counts_deviations_from_what_the_kind_is_usually_answered() {
        for kind in Kind::ALL {
            for deviations in [-1.0, 0.0, 2.5] {
                let suspicion = suspicion(kind, probability_at(kind, deviations));
                assert!((suspicion - deviations).abs() < 1e-9, "{kind}: {suspicion}");
            }
        }
        let same = probability(0.2);
        assert!(suspicion(Kind::Secret, same) > suspicion(Kind::Contract, same));
    }

    #[test]
    fn a_confidence_is_the_logistic_of_both_answers_and_grows_with_each() {
        let of = |yes, suspicion| confidence(probability(yes), suspicion);

        // Even odds have log odds of 0, which leaves the intercept and the suspicion.
        assert!((of(0.5, UNSCREENED) - 1.0 / (1.0 + 0.322_f64.exp())).abs() < 1e-3);
        assert!((of(0.5, 2.0) - 1.0 / (1.0 + (-1.118_f64).exp())).abs() < 1e-3);
        assert!(of(0.1, 1.0) < of(0.5, 1.0) && of(0.5, 1.0) < of(0.9, 1.0));
        assert!(of(0.5, -1.0) < of(0.5, 0.0) && of(0.5, 0.0) < of(0.5, 3.0));
        for (yes, suspicion) in [(0.0, -9.0), (1.0, 9.0)] {
            assert!((0.0..=1.0).contains(&of(yes, suspicion)));
        }
    }

    #[test]
    fn a_verification_that_says_no_is_not_delivered_however_suspicious_the_kind_is() {
        for suspicion in [3.0, 9.0, 1e6] {
            let refused = confidence(probability(0.02), suspicion);
            assert!(refused < MinConfidence::DEFAULT.get(), "{refused} at {suspicion}");
        }
        for kind in Kind::ALL {
            let certain = suspicion(kind, probability(1.0));
            let refused = confidence(probability(0.02), certain);
            assert!(refused < MinConfidence::DEFAULT.get(), "{kind}: {refused} at {certain}");
        }
    }

    #[test]
    fn the_probability_for_a_confidence_gives_it_back() {
        for suspicion in [UNSCREENED, 3.0] {
            for wanted in [0.1, 0.5, 0.95] {
                let given = confidence(probability_for(wanted, suspicion), suspicion);
                assert!((given - wanted).abs() < 1e-9, "{wanted} at {suspicion}: {given}");
            }
        }
    }

    #[test]
    fn a_probability_of_0_or_1_has_a_finite_suspicion() {
        for kind in Kind::ALL {
            assert!(suspicion(kind, probability(0.0)).is_finite());
            assert!(suspicion(kind, probability(1.0)).is_finite());
        }
    }
}
