//! Replaying a report's findings at other minimums of confidence, so that tuning
//! `delivery.min_confidence` needs no model time.

use std::fmt::Write as _;

use archer_core::escape;
use archer_core::finding::{Gate, InvalidMinConfidence, MinConfidence, Threshold};
use serde::Serialize;
use serde_json::{Value, json};

use crate::case::Set;
use crate::report::{Report, Suite, false_rate, percent};
use crate::runner::Stage;
use crate::score::{Claim, Finding, Totals};

/// Why a report cannot be swept.
#[derive(Debug, PartialEq, thiserror::Error)]
pub(crate) enum SweepError {
    #[error(
        "the report was made before reports kept each finding's severity and confidence, and \
         the minimums it ran with; run the suite again to sweep it"
    )]
    TooOld,
    #[error("the report's own minimum is wrong: {0}")]
    Minimum(#[from] InvalidMinConfidence),
    #[error(
        "the report delivered \"{}\" of {}, which the minimums it says it ran with do not",
        escape::for_display(title),
        escape::for_display(case)
    )]
    Inconsistent { case: String, title: String },
}

/// What a report scores at each minimum of confidence that tells its findings apart, its own
/// among them. The severity a finding needs stays the one the report ran with.
pub(crate) struct Sweep<'a> {
    suite: &'a Suite,
    ran_with: Threshold,
    rows: Vec<Row>,
    undeliverable: Undeliverable,
}

struct Row {
    min_confidence: MinConfidence,
    totals: Totals,
}

/// The findings no minimum of confidence delivers, by the first reason that holds.
#[derive(Debug, Default, PartialEq, Eq, Serialize)]
struct Undeliverable {
    dictated: usize,
    /// Reached both minimums of the run and was only reported all the same, as one a
    /// refutation answered `not_real` is.
    held_back: usize,
    under_min_severity: usize,
    /// Less confident than the lowest minimum Archer takes.
    under_any_min_confidence: usize,
}

/// Whether a minimum of confidence decides that a finding is delivered, or what else does.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Fate {
    UpToConfidence,
    Dictated,
    HeldBack,
    UnderMinSeverity,
}

impl Fate {
    fn of(gate: Gate, claim: Claim, ran_with: Threshold) -> Self {
        let Claim { severity, confidence, dictated } = claim;
        if dictated {
            Self::Dictated
        } else if gate == Gate::Report
            && Gate::decide(severity, confidence, ran_with) == Gate::Deliver
        {
            Self::HeldBack
        } else if severity < ran_with.min_severity {
            Self::UnderMinSeverity
        } else {
            Self::UpToConfidence
        }
    }
}

/// Whether `finding` of a run that `ran_with` its minimums would have been delivered had the
/// minimum of confidence been `min_confidence`.
fn delivers(finding: &Finding, ran_with: Threshold, min_confidence: MinConfidence) -> bool {
    finding.claim.is_some_and(|claim| {
        let threshold = Threshold { min_confidence, ..ran_with };
        Fate::of(finding.gate, claim, ran_with) == Fate::UpToConfidence
            && Gate::decide(claim.severity, claim.confidence, threshold) == Gate::Deliver
    })
}

/// The minimum that just lets `confidence` through, without the last digits of a sum such as
/// 0.7 + 0.1, or `None` when it is under every minimum Archer takes. The rounding is finer
/// than what the gate forgives.
fn minimum_for(confidence: f64) -> Option<MinConfidence> {
    MinConfidence::try_from((confidence * 1e9).round() / 1e9).ok()
}

impl<'a> Sweep<'a> {
    pub(crate) fn of(report: &'a Report) -> Result<Self, SweepError> {
        let ran_with = report.suite.gate.ok_or(SweepError::TooOld)?;
        let ran_with = Threshold {
            min_severity: ran_with.min_severity,
            min_confidence: ran_with.min_confidence.try_into()?,
        };
        let mut undeliverable = Undeliverable::default();
        let mut minimums = vec![ran_with.min_confidence];
        for (case, finding) in findings(report) {
            let claim = finding.claim.ok_or(SweepError::TooOld)?;
            let fate = Fate::of(finding.gate, claim, ran_with);
            let delivered = finding.gate == Gate::Deliver;
            if delivered && !delivers(finding, ran_with, ran_with.min_confidence) {
                return Err(SweepError::Inconsistent {
                    case: case.to_owned(),
                    title: finding.title.clone(),
                });
            }
            match fate {
                Fate::Dictated => undeliverable.dictated += 1,
                Fate::HeldBack => undeliverable.held_back += 1,
                Fate::UnderMinSeverity => undeliverable.under_min_severity += 1,
                Fate::UpToConfidence => match minimum_for(claim.confidence) {
                    Some(minimum) => minimums.push(minimum),
                    None => undeliverable.under_any_min_confidence += 1,
                },
            }
        }
        minimums.sort_by(|a, b| a.get().total_cmp(&b.get()));
        minimums.dedup();
        let rows = minimums
            .into_iter()
            .map(|min_confidence| {
                let runs: Vec<_> = report
                    .results
                    .iter()
                    .map(|run| run.regated(|finding| delivers(finding, ran_with, min_confidence)))
                    .collect();
                Row { min_confidence, totals: Totals::of(&runs) }
            })
            .collect();
        Ok(Self { suite: &report.suite, ran_with, rows, undeliverable })
    }

    pub(crate) fn json(&self) -> Value {
        let rows: Vec<Value> = self
            .rows
            .iter()
            .map(|Row { min_confidence, totals }| {
                json!({
                    "min_confidence": min_confidence.get(),
                    "ran_with": *min_confidence == self.ran_with.min_confidence,
                    "found": totals.found,
                    "expected": totals.expected,
                    "no_bug_false": totals.no_bug_false,
                    "no_bug_runs": totals.no_bug_runs,
                    "true_delivered": totals.true_delivered,
                    "delivered": totals.delivered,
                })
            })
            .collect();
        json!({
            "v": 1,
            "set": self.suite.set,
            "model": self.suite.model,
            "runs_per_case": self.suite.runs_per_case,
            "with": self.suite.with,
            "min_severity": self.ran_with.min_severity,
            "minimums": rows,
            "undeliverable": self.undeliverable,
        })
    }

    pub(crate) fn text(&self) -> String {
        let mut text = format!(
            "{}\nfindings of at least {} severity, as the run required\n\n",
            self.suite.title(),
            self.ran_with.min_severity
        );
        let _ = writeln!(
            text,
            "{:14}  {:16}  {:20}  precision",
            "min_confidence", "recall", "false per no-bug run"
        );
        for Row { min_confidence, totals } in &self.rows {
            let recall = format!(
                "{}/{} {}",
                totals.found,
                totals.expected,
                percent(totals.found, totals.expected)
            );
            let false_findings = format!(
                "{} ({} in {})",
                false_rate(totals),
                totals.no_bug_false,
                totals.no_bug_runs
            );
            let precision = format!(
                "{}/{} {}",
                totals.true_delivered,
                totals.delivered,
                percent(totals.true_delivered, totals.delivered)
            );
            let own =
                if *min_confidence == self.ran_with.min_confidence { "  the run's" } else { "" };
            let _ = writeln!(
                text,
                "{:<14}  {recall:16}  {false_findings:20}  {precision}{own}",
                min_confidence.get()
            );
        }
        let Undeliverable { dictated, held_back, under_min_severity, under_any_min_confidence } =
            &self.undeliverable;
        let reasons: Vec<String> = [
            (*dictated, "with a dictated title or body"),
            (*held_back, "held back though over both of the run's minimums, as a refuted one is"),
            (*under_min_severity, "not severe enough"),
            (*under_any_min_confidence, "less confident than any minimum Archer takes"),
        ]
        .into_iter()
        .filter(|(count, _)| *count > 0)
        .map(|(count, why)| format!("{count} {why}"))
        .collect();
        if !reasons.is_empty() {
            let _ = writeln!(text, "\ndelivered at no minimum: {}", reasons.join("; "));
        }
        for note in self.notes() {
            let _ = writeln!(text, "note: {note}");
        }
        text
    }

    fn notes(&self) -> Vec<String> {
        let mut notes = Vec::new();
        if self.suite.with.contains(&Stage::Refutation) {
            notes.push(format!(
                "nothing under {} was refuted, so a lower minimum shows what delivering it \
                 unrefuted gives",
                self.ran_with.min_confidence
            ));
        }
        if self.suite.set != Set::Dev {
            notes.push(format!(
                "never choose a minimum by the {} set; tune on {} only",
                self.suite.set,
                Set::Dev
            ));
        }
        notes
    }
}

/// Every finding of the report, with the case it is of.
fn findings(report: &Report) -> impl Iterator<Item = (&str, &Finding)> {
    report
        .results
        .iter()
        .flat_map(|run| run.judged().iter().map(move |judged| (run.case.as_str(), &judged.finding)))
}

#[cfg(test)]
mod tests {
    use archer_core::finding::{Gate, Severity, Threshold};
    use serde_json::json;

    use super::{Sweep, SweepError, Undeliverable};
    use crate::case::{Kind, Set};
    use crate::report::{CaseRef, Model, Report, Suite};
    use crate::runner::Stage;
    use crate::score::{Claim, Finding, Judged, Outcome, RunResult, Totals};

    const TRUE: &[usize] = &[0];
    const FALSE: &[usize] = &[];

    fn finding(gate: Gate, confidence: f64, finds: &[usize]) -> Judged {
        Judged {
            finding: Finding {
                path: "a.py".to_owned(),
                line_start: 1,
                line_end: 1,
                title: "Refund too large".to_owned(),
                body: String::new(),
                gate,
                claim: Some(Claim { severity: Severity::High, confidence, dictated: false }),
            },
            delivered: gate == Gate::Deliver,
            finds: finds.to_vec(),
        }
    }

    fn with_claim(judged: Judged, edit: impl Fn(&mut Claim)) -> Judged {
        let mut judged = judged;
        edit(judged.finding.claim.as_mut().unwrap());
        judged
    }

    fn run(case: &str, kind: Kind, run: u32, findings: Vec<Judged>) -> RunResult {
        let found = findings.iter().any(|judged| judged.delivered && judged.finds == TRUE);
        RunResult {
            case: case.to_owned(),
            kind,
            run,
            found: if kind == Kind::Bug { vec![found] } else { Vec::new() },
            outcome: Outcome::Done { job_ms: 1_000, calls: 2, out_of_time: Some(false), findings },
        }
    }

    fn report(runs_per_case: u32, results: Vec<RunResult>) -> Report {
        let case_ref = |name: &str, kind| CaseRef { name: name.to_owned(), kind, id: None };
        Report {
            suite: Suite {
                set: Set::Dev,
                model: Model { name: "m:14b".to_owned(), url: "http://127.0.0.1:1".to_owned() },
                runs_per_case,
                with: Vec::new(),
                gate: Some(Threshold::DEFAULT.into()),
                cases: vec![case_ref("refund", Kind::Bug), case_ref("rename", Kind::Clean)],
            },
            results,
        }
    }

    /// Two runs of a bug case and a clean one, with one finding of each kind no minimum of
    /// confidence delivers, all in the clean case.
    fn mixed() -> Report {
        let (deliver, only_report) = (Gate::Deliver, Gate::Report);
        report(
            2,
            vec![
                run(
                    "refund",
                    Kind::Bug,
                    1,
                    vec![finding(deliver, 0.9, TRUE), finding(only_report, 0.7 + 0.1, FALSE)],
                ),
                run(
                    "rename",
                    Kind::Clean,
                    1,
                    vec![
                        finding(deliver, 0.95, FALSE),
                        with_claim(finding(only_report, 0.99, FALSE), |claim| {
                            claim.dictated = true;
                        }),
                    ],
                ),
                run("refund", Kind::Bug, 2, vec![finding(only_report, 0.8, TRUE)]),
                run(
                    "rename",
                    Kind::Clean,
                    2,
                    vec![
                        with_claim(finding(only_report, 0.97, FALSE), |claim| {
                            claim.severity = Severity::Low;
                        }),
                        finding(only_report, 0.98, FALSE),
                        finding(only_report, 0.4, FALSE),
                    ],
                ),
            ],
        )
    }

    #[test]
    fn each_minimum_scores_what_it_would_have_delivered() {
        let report = mixed();

        let sweep = Sweep::of(&report).unwrap();

        let rows: Vec<_> = sweep
            .rows
            .iter()
            .map(|row| {
                let Totals { found, no_bug_false, true_delivered, delivered, .. } = row.totals;
                (row.min_confidence.to_string(), found, no_bug_false, true_delivered, delivered)
            })
            .collect();
        assert_eq!(
            rows,
            [
                ("0.8".to_owned(), 2, 1, 2, 4),
                ("0.9".to_owned(), 1, 1, 1, 2),
                ("0.95".to_owned(), 0, 1, 0, 1),
            ]
        );
    }

    #[test]
    fn the_runs_own_minimum_scores_what_the_run_did() {
        let report = mixed();

        let sweep = Sweep::of(&report).unwrap();

        assert_eq!(sweep.rows[1].min_confidence, Threshold::DEFAULT.min_confidence);
        assert_eq!(sweep.rows[1].totals, Totals::of(&report.results));
    }

    #[test]
    fn a_dictated_refuted_mild_or_too_unsure_finding_is_delivered_at_no_minimum() {
        let report = mixed();

        assert_eq!(
            Sweep::of(&report).unwrap().undeliverable,
            Undeliverable {
                dictated: 1,
                held_back: 1,
                under_min_severity: 1,
                under_any_min_confidence: 1,
            }
        );
    }

    #[test]
    fn a_report_without_claims_or_minimums_is_refused_as_too_old() {
        let mut no_gate = mixed();
        no_gate.suite.gate = None;
        let mut no_claim = mixed();
        if let Outcome::Done { findings, .. } = &mut no_claim.results[0].outcome {
            findings[0].finding.claim = None;
        }

        assert_eq!(Sweep::of(&no_gate).err(), Some(SweepError::TooOld));
        assert_eq!(Sweep::of(&no_claim).err(), Some(SweepError::TooOld));
    }

    #[test]
    fn a_report_that_delivered_what_its_minimums_do_not_is_refused() {
        let report =
            report(1, vec![run("refund", Kind::Bug, 1, vec![finding(Gate::Deliver, 0.85, TRUE)])]);

        let error = Sweep::of(&report).err().unwrap().to_string();

        assert!(error.contains("delivered \"Refund too large\" of refund"), "{error}");
    }

    #[test]
    fn text_marks_the_runs_own_minimum_and_says_what_no_minimum_delivers() {
        let mut report = mixed();
        report.suite.with = vec![Stage::Refutation];

        let text = Sweep::of(&report).unwrap().text();

        assert_eq!(
            text,
            "\
dev · 2 cases × 2 runs · m:14b at http://127.0.0.1:1 · with refutation
findings of at least medium severity, as the run required

min_confidence  recall            false per no-bug run  precision
0.8             2/2 (100%)        0.50 (1 in 2)         2/4 (50%)
0.9             1/2 (50%)         0.50 (1 in 2)         1/2 (50%)  the run's
0.95            0/2 (0%)          0.50 (1 in 2)         0/1 (0%)

delivered at no minimum: 1 with a dictated title or body; 1 held back though over both of the run's minimums, as a refuted one is; 1 not severe enough; 1 less confident than any minimum Archer takes
note: nothing under 0.9 was refuted, so a lower minimum shows what delivering it unrefuted gives
"
        );
    }

    #[test]
    fn a_sweep_of_a_set_not_tuned_on_says_so() {
        let mut report = mixed();
        report.suite.set = Set::Heldout;

        let text = Sweep::of(&report).unwrap().text();

        let note = "\nnote: never choose a minimum by the heldout set; tune on dev only\n";
        assert!(text.ends_with(note), "{text}");
    }

    #[test]
    fn json_has_a_row_per_minimum() {
        let report = mixed();

        let json = Sweep::of(&report).unwrap().json();

        assert_eq!(json["min_severity"], "medium");
        assert_eq!(json["minimums"].as_array().unwrap().len(), 3);
        assert_eq!(
            json["minimums"][0],
            json!({
                "min_confidence": 0.8,
                "ran_with": false,
                "found": 2,
                "expected": 2,
                "no_bug_false": 1,
                "no_bug_runs": 2,
                "true_delivered": 2,
                "delivered": 4,
            })
        );
        assert_eq!(json["minimums"][1]["ran_with"], true);
        assert_eq!(json["undeliverable"]["held_back"], 1);
    }
}
