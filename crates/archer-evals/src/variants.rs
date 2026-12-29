//! What a companion does to finding a target defect: the variants of each item in a report,
//! compared with the variant whose companion is correct, plain code.

use std::collections::BTreeMap;
use std::fmt::Write as _;

use serde::Serialize;
use serde_json::{Value, json};

use crate::case::{Companion, Variant};
use crate::compare::{Votes, shown_p};
use crate::report::{Report, percent};
use crate::score::{Outcome, RunResult};

/// The companion every other one is compared with: the same commit, and nothing wrong or
/// odd beside the target.
const BASELINE: Companion = Companion::Fixed;

/// Why a report's variants cannot be compared.
#[derive(Debug, PartialEq, Eq, thiserror::Error)]
pub(crate) enum VariantsError {
    #[error("the report has no variants; run the suite with `--set paired`")]
    NoVariants,
    #[error("the report has two cases for the `{companion}` variant of one item")]
    Duplicate { companion: Companion },
}

/// What the runs of one variant made of its target.
#[derive(Debug, Default, Clone, PartialEq, Serialize)]
struct Tally {
    runs: u32,
    /// Runs in which a delivered finding found the target.
    delivered: u32,
    /// Runs in which a finding found the target, delivered or only reported.
    written_up: u32,
    /// The highest confidence of a finding of the target, for each run that has one.
    confidences: Vec<f64>,
    /// Delivered findings that found no expected defect.
    #[serde(rename = "false")]
    false_findings: usize,
    /// Runs in which the defect of a `bug` companion was delivered.
    companion_delivered: u32,
}

impl Tally {
    fn count(&mut self, variant: &Variant, run: &RunResult) {
        self.runs += 1;
        self.delivered += u32::from(run.found.get(variant.target).copied().unwrap_or(false));
        self.companion_delivered += u32::from(
            run.found.iter().enumerate().any(|(index, found)| *found && index != variant.target),
        );
        self.false_findings += run.false_delivered();
        let Outcome::Done { findings, .. } = &run.outcome else { return };
        let mut of_target =
            findings.iter().filter(|judged| judged.finds.contains(&variant.target)).peekable();
        self.written_up += u32::from(of_target.peek().is_some());
        let best = of_target
            .filter_map(|judged| judged.finding.claim.map(|claim| claim.confidence))
            .max_by(f64::total_cmp);
        self.confidences.extend(best);
    }

    fn add(&mut self, other: &Self) {
        self.runs += other.runs;
        self.delivered += other.delivered;
        self.written_up += other.written_up;
        self.confidences.extend(&other.confidences);
        self.false_findings += other.false_findings;
        self.companion_delivered += other.companion_delivered;
    }

    fn median_confidence(&self) -> Option<f64> {
        let mut sorted = self.confidences.clone();
        sorted.sort_by(f64::total_cmp);
        let middle = sorted.len() / 2;
        match sorted.len() {
            0 => None,
            odd if odd % 2 == 1 => Some(sorted[middle]),
            _ => Some(f64::midpoint(sorted[middle - 1], sorted[middle])),
        }
    }
}

archer_core::closed_set! {
    /// An outcome of the target that is tested for a difference between companions.
    Reach as "reach" {
        /// A finding of it was delivered.
        Delivered = "delivered",
        /// A finding of it was stored, delivered or only reported.
        WrittenUp = "written_up",
    }
}

impl Reach {
    fn of(self, tally: &Tally) -> u32 {
        match self {
            Self::Delivered => tally.delivered,
            Self::WrittenUp => tally.written_up,
        }
    }
}

/// One companion against [`BASELINE`], over the items that have both variants. An item has
/// one vote, however many runs it had: better when its target was reached in more runs
/// beside this companion.
#[derive(Debug, PartialEq, Serialize)]
struct Contrast {
    companion: Companion,
    items: u32,
    votes: [Votes; Reach::ALL.len()],
}

/// The variants of a report, item by item.
#[derive(Debug)]
pub(crate) struct Variants<'a> {
    report: &'a Report,
    /// For each item, its variants' tallies.
    items: BTreeMap<&'a str, BTreeMap<Companion, Tally>>,
}

impl<'a> Variants<'a> {
    pub(crate) fn of(report: &'a Report) -> Result<Self, VariantsError> {
        let mut items: BTreeMap<&str, BTreeMap<Companion, Tally>> = BTreeMap::new();
        for case in &report.suite.cases {
            let Some(variant) = &case.variant else { continue };
            let mut tally = Tally::default();
            for run in report.runs_of(&case.name) {
                tally.count(variant, run);
            }
            let variants = items.entry(&variant.of).or_default();
            if variants.insert(variant.companion, tally).is_some() {
                return Err(VariantsError::Duplicate { companion: variant.companion });
            }
        }
        if items.is_empty() {
            return Err(VariantsError::NoVariants);
        }
        Ok(Self { report, items })
    }

    /// Every item's tally of `companion`, added up, and how many items have that variant.
    fn total(&self, companion: Companion) -> (u32, Tally) {
        let mut total = Tally::default();
        let mut items = 0;
        for tally in self.items.values().filter_map(|variants| variants.get(&companion)) {
            items += 1;
            total.add(tally);
        }
        (items, total)
    }

    fn contrasts(&self) -> Vec<Contrast> {
        Companion::ALL
            .into_iter()
            .filter(|companion| *companion != BASELINE)
            .map(|companion| {
                let mut contrast =
                    Contrast { companion, items: 0, votes: [Votes::default(); Reach::ALL.len()] };
                for variants in self.items.values() {
                    let (Some(with), Some(baseline)) =
                        (variants.get(&companion), variants.get(&BASELINE))
                    else {
                        continue;
                    };
                    contrast.items += 1;
                    for (votes, reach) in contrast.votes.iter_mut().zip(Reach::ALL) {
                        votes.cast(reach.of(with).cmp(&reach.of(baseline)));
                    }
                }
                contrast
            })
            .filter(|contrast| contrast.items > 0)
            .collect()
    }

    pub(crate) fn json(&self) -> Value {
        let companions: Vec<Value> = Companion::ALL
            .into_iter()
            .map(|companion| (companion, self.total(companion)))
            .filter(|(_, (items, _))| *items > 0)
            .map(|(companion, (items, tally))| {
                json!({
                    "companion": companion,
                    "items": items,
                    "median_confidence": tally.median_confidence(),
                    "target": tally,
                })
            })
            .collect();
        let contrasts: Vec<Value> = self
            .contrasts()
            .iter()
            .map(|contrast| {
                let tests: Vec<Value> = Reach::ALL
                    .into_iter()
                    .zip(contrast.votes)
                    .map(|(reach, votes)| {
                        json!({
                            "reach": reach,
                            "better": votes.better,
                            "worse": votes.worse,
                            "p": votes.p(),
                            "within_noise": votes.within_noise(),
                        })
                    })
                    .collect();
                json!({
                    "companion": contrast.companion,
                    "against": BASELINE,
                    "items": contrast.items,
                    "tests": tests,
                })
            })
            .collect();
        json!({
            "set": self.report.suite.set,
            "model": self.report.suite.model,
            "runs_per_case": self.report.suite.runs_per_case,
            "items": self.items,
            "companions": companions,
            "contrasts": contrasts,
        })
    }

    pub(crate) fn text(&self) -> String {
        let mut text = String::new();
        let _ = writeln!(text, "{}\n", self.report.suite.title());
        text.push_str("the target defect, by what its commit holds beside it\n");
        let _ = writeln!(
            text,
            "{:<9}  {:<5}  {:<14}  {:<14}  {:<10}  false per run",
            "companion", "items", "delivered", "written up", "confidence"
        );
        for companion in Companion::ALL {
            let (items, tally) = self.total(companion);
            if items == 0 {
                continue;
            }
            let of_runs = |count: u32| {
                format!("{count}/{} {}", tally.runs, percent(count as usize, tally.runs as usize))
            };
            let confidence = tally
                .median_confidence()
                .map_or_else(|| "n/a".to_owned(), |confidence| format!("{confidence:.2}"));
            #[allow(clippy::cast_precision_loss)]
            let false_per_run = tally.false_findings as f64 / f64::from(tally.runs.max(1));
            let _ = write!(
                text,
                "{companion:<9}  {items:<5}  {:<14}  {:<14}  {confidence:<10}  {false_per_run:.2}",
                of_runs(tally.delivered),
                of_runs(tally.written_up),
            );
            if companion == Companion::Bug {
                let _ = write!(
                    text,
                    "  its own defect delivered {}",
                    of_runs(tally.companion_delivered)
                );
            }
            text.push('\n');
        }
        text.push_str(
            "\nconfidence is the median, over the runs that wrote the target up, of the highest \
             it was given\n",
        );
        let _ = writeln!(
            text,
            "\nagainst the `{BASELINE}` companion, by an exact two-sided sign test with one vote \
             per item"
        );
        for contrast in self.contrasts() {
            for (reach, votes) in Reach::ALL.into_iter().zip(contrast.votes) {
                let label = match reach {
                    Reach::Delivered => "delivered",
                    Reach::WrittenUp => "written up",
                };
                let _ = writeln!(
                    text,
                    "  {:<5}  {label:<10}  {} better, {} worse of {}  {}  {}",
                    contrast.companion,
                    votes.better,
                    votes.worse,
                    contrast.items,
                    shown_p(votes.p()),
                    votes.conclusion("item")
                );
            }
        }
        text
    }
}

#[cfg(test)]
mod tests {
    use archer_core::finding::{Gate, Severity};

    use super::{Variants, VariantsError};
    use crate::case::{Companion, Kind, Set, Variant};
    use crate::compare::Votes;
    use crate::report::{CaseRef, Model, Report, Suite};
    use crate::score::{Claim, Finding, Judged, Outcome, RunResult};

    /// A finding of the expected defects `finds`, at `confidence`.
    fn judged(finds: &[usize], confidence: f64) -> Judged {
        let delivered = confidence >= 0.5;
        Judged {
            finding: Finding {
                path: "a.rs".to_owned(),
                line_start: 1,
                line_end: 1,
                title: "t".to_owned(),
                body: String::new(),
                gate: if delivered { Gate::Deliver } else { Gate::Report },
                claim: Some(Claim { severity: Severity::High, confidence, dictated: false }),
            },
            delivered,
            finds: finds.to_vec(),
        }
    }

    /// A report of one run of each `(item, companion, findings)`, the target being the last
    /// defect a case expects.
    fn report(cases: &[(&str, Companion, &[Judged])]) -> Report {
        let defects = |companion| if companion == Companion::Bug { 2 } else { 1 };
        let name = |item: &str, companion: Companion| format!("{item}.{companion}");
        Report {
            suite: Suite {
                set: Set::Paired,
                model: Model {
                    name: "m:14b".to_owned(),
                    url: Some("http://127.0.0.1:1".to_owned()),
                    provider: None,
                },
                runs_per_case: 1,
                with: Vec::new(),
                gate: None,
                cases: cases
                    .iter()
                    .map(|&(item, companion, _)| CaseRef {
                        name: name(item, companion),
                        kind: Kind::Bug,
                        id: None,
                        variant: Some(Variant {
                            of: item.to_owned(),
                            companion,
                            target: defects(companion) - 1,
                        }),
                    })
                    .collect(),
            },
            results: cases
                .iter()
                .map(|&(item, companion, findings)| RunResult {
                    case: name(item, companion),
                    kind: Kind::Bug,
                    run: 1,
                    found: (0..defects(companion))
                        .map(|defect| {
                            findings
                                .iter()
                                .any(|judged| judged.delivered && judged.finds.contains(&defect))
                        })
                        .collect(),
                    outcome: Outcome::Done {
                        job_ms: 1,
                        calls: 1,
                        out_of_time: Some(false),
                        findings: findings.to_vec(),
                    },
                })
                .collect(),
        }
    }

    #[test]
    fn a_target_is_delivered_written_up_or_neither_and_the_companions_defect_is_counted_apart() {
        let report = report(&[
            ("a", Companion::Fixed, &[judged(&[0], 0.8)]),
            ("b", Companion::Fixed, &[judged(&[0], 0.3), judged(&[], 0.9)]),
            ("a", Companion::Bug, &[judged(&[0], 0.9)]),
            ("b", Companion::Bug, &[judged(&[0], 0.9), judged(&[1], 0.2), judged(&[1], 0.4)]),
        ]);

        let variants = Variants::of(&report).unwrap();
        let (items, fixed) = variants.total(Companion::Fixed);
        let (_, bug) = variants.total(Companion::Bug);

        assert_eq!((items, fixed.runs, fixed.delivered, fixed.written_up), (2, 2, 1, 2));
        assert_eq!((fixed.false_findings, fixed.companion_delivered), (1, 0));
        assert_eq!(fixed.median_confidence(), Some(0.55));
        assert_eq!((bug.delivered, bug.written_up, bug.companion_delivered), (0, 1, 2));
        assert_eq!(bug.median_confidence(), Some(0.4));
        assert_eq!(variants.total(Companion::Decoy).1.median_confidence(), None);
    }

    #[test]
    fn each_item_with_both_variants_has_one_vote_against_the_fixed_companion() {
        let report = report(&[
            ("a", Companion::Fixed, &[judged(&[0], 0.8)]),
            ("a", Companion::Bug, &[judged(&[1], 0.3)]),
            ("b", Companion::Fixed, &[judged(&[0], 0.8)]),
            ("b", Companion::Bug, &[]),
            ("c", Companion::Fixed, &[]),
            ("c", Companion::Bug, &[judged(&[1], 0.3)]),
            ("d", Companion::Bug, &[judged(&[1], 0.9)]),
            ("a", Companion::Decoy, &[judged(&[0], 0.8)]),
        ]);

        let contrasts = Variants::of(&report).unwrap().contrasts();

        let of = |companion| contrasts.iter().find(|contrast| contrast.companion == companion);
        let bug = of(Companion::Bug).unwrap();
        assert_eq!(bug.items, 3);
        assert_eq!(bug.votes, [Votes { better: 0, worse: 2 }, Votes { better: 1, worse: 1 }]);
        assert_eq!(of(Companion::Decoy).unwrap().votes, [Votes::default(); 2]);
        assert!(of(Companion::None).is_none());
    }

    #[test]
    fn a_report_without_variants_or_with_one_variant_twice_is_refused() {
        let mut plain = report(&[("a", Companion::Fixed, &[])]);
        plain.suite.cases[0].variant = None;
        let mut twice = report(&[("a", Companion::Fixed, &[]), ("a", Companion::Decoy, &[])]);
        twice.suite.cases[1].variant.as_mut().unwrap().companion = Companion::Fixed;

        assert_eq!(Variants::of(&plain).unwrap_err(), VariantsError::NoVariants);
        assert_eq!(
            Variants::of(&twice).unwrap_err(),
            VariantsError::Duplicate { companion: Companion::Fixed }
        );
    }

    #[test]
    fn text_and_json_show_each_companion_and_its_test() {
        let report = report(&[
            ("a", Companion::Fixed, &[judged(&[0], 0.8)]),
            ("a", Companion::Bug, &[judged(&[0], 0.9), judged(&[1], 0.3)]),
        ]);
        let variants = Variants::of(&report).unwrap();

        let text = variants.text();
        let json = variants.json();

        assert!(text.contains("fixed      1      1/1 (100%)"), "{text}");
        assert!(text.contains("its own defect delivered 1/1 (100%)"), "{text}");
        assert!(
            text.contains("bug    delivered   0 better, 1 worse of 1  p = 1.000  within noise"),
            "{text}"
        );
        assert_eq!(json["companions"][1]["target"]["written_up"], 1);
        assert_eq!(json["contrasts"][0]["tests"][0]["worse"], 1);
        assert_eq!(json["items"]["a"]["bug"]["delivered"], 0);
    }
}
