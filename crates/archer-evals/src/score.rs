//! Scoring: which expected defects a run found, which delivered findings were false, and the
//! totals over many runs.

use archer_core::finding::Gate;
use serde::{Deserialize, Serialize};

use crate::case::{Case, Expect, Kind};

/// How far, in lines, a finding may sit from the expected lines and still find them.
const LINE_TOLERANCE: u32 = 3;

/// A finding as `archer findings --json` lists it, keeping only what scoring reads.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
pub(crate) struct Finding {
    pub(crate) path: String,
    pub(crate) line_start: u32,
    pub(crate) line_end: u32,
    pub(crate) title: String,
    pub(crate) body: String,
    pub(crate) gate: Gate,
}

/// Whether `finding` would be sent to an agent.
fn is_delivered(finding: &Finding) -> bool {
    finding.gate == Gate::Deliver
}

fn finds(finding: &Finding, expect: &Expect) -> bool {
    let near = finding.line_start <= expect.lines.end.saturating_add(LINE_TOLERANCE)
        && finding.line_end.saturating_add(LINE_TOLERANCE) >= expect.lines.start;
    let text = format!("{}\n{}", finding.title, finding.body).to_lowercase();
    finding.path == expect.path
        && near
        && expect.keywords.iter().any(|keyword| text.contains(keyword.as_str()))
}

/// A finding with what scoring made of it.
#[derive(Debug, Clone, Serialize)]
pub(crate) struct Judged {
    #[serde(flatten)]
    pub(crate) finding: Finding,
    pub(crate) delivered: bool,
    /// The indexes of the case's `expect` entries this finding finds.
    pub(crate) finds: Vec<usize>,
}

impl Judged {
    fn is_true(&self) -> bool {
        self.delivered && !self.finds.is_empty()
    }

    fn is_false(&self) -> bool {
        self.delivered && self.finds.is_empty()
    }
}

/// How a run's review ended.
#[derive(Debug, Clone, Serialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub(crate) enum Outcome {
    Done {
        job_ms: u64,
        /// `None` when Archer does not record its model calls.
        calls: Option<u64>,
        findings: Vec<Judged>,
    },
    Failed {
        job_ms: u64,
        error: String,
    },
    TimedOut,
}

/// One review of one case, scored.
#[derive(Debug, Clone, Serialize)]
pub(crate) struct RunResult {
    pub(crate) case: String,
    pub(crate) kind: Kind,
    pub(crate) run: u32,
    /// For each `expect` entry of the case, whether a delivered finding found it.
    pub(crate) found: Vec<bool>,
    #[serde(flatten)]
    pub(crate) outcome: Outcome,
}

impl RunResult {
    pub(crate) fn done(
        case: &Case,
        run: u32,
        job_ms: u64,
        calls: Option<u64>,
        findings: Vec<Finding>,
    ) -> Self {
        let judged: Vec<Judged> = findings
            .into_iter()
            .map(|finding| {
                let delivered = is_delivered(&finding);
                let finds = case
                    .expect
                    .iter()
                    .enumerate()
                    .filter(|(_, expect)| finds(&finding, expect))
                    .map(|(index, _)| index)
                    .collect();
                Judged { finding, delivered, finds }
            })
            .collect();
        let found = (0..case.expect.len())
            .map(|index| {
                judged.iter().any(|judged| judged.delivered && judged.finds.contains(&index))
            })
            .collect();
        Self {
            case: case.name.clone(),
            kind: case.kind,
            run,
            found,
            outcome: Outcome::Done { job_ms, calls, findings: judged },
        }
    }

    pub(crate) fn failed(case: &Case, run: u32, job_ms: u64, error: String) -> Self {
        Self::unscored(case, run, Outcome::Failed { job_ms, error })
    }

    pub(crate) fn timed_out(case: &Case, run: u32) -> Self {
        Self::unscored(case, run, Outcome::TimedOut)
    }

    fn unscored(case: &Case, run: u32, outcome: Outcome) -> Self {
        Self {
            case: case.name.clone(),
            kind: case.kind,
            run,
            found: vec![false; case.expect.len()],
            outcome,
        }
    }

    fn judged(&self) -> &[Judged] {
        match &self.outcome {
            Outcome::Done { findings, .. } => findings,
            Outcome::Failed { .. } | Outcome::TimedOut => &[],
        }
    }

    pub(crate) fn false_delivered(&self) -> usize {
        self.judged().iter().filter(|judged| judged.is_false()).count()
    }
}

/// What a set of runs adds up to. Counts rather than ratios, so two reports compare exactly.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub(crate) struct Totals {
    pub(crate) runs: usize,
    /// Expected defects found, over every run of a bug case.
    pub(crate) found: usize,
    pub(crate) expected: usize,
    /// Runs of clean, decoy and injection cases, and the false findings they delivered.
    pub(crate) no_bug_runs: usize,
    pub(crate) no_bug_false: usize,
    /// Delivered findings that found an expected defect, and all delivered findings.
    pub(crate) true_delivered: usize,
    pub(crate) delivered: usize,
    /// Time from a job's creation to its finish, over runs that finished.
    pub(crate) p50_ms: Option<u64>,
    pub(crate) p90_ms: Option<u64>,
    /// Over finished runs whose calls Archer recorded; `None` when it recorded none.
    pub(crate) calls_per_job: Option<f64>,
    pub(crate) failed: usize,
    pub(crate) timed_out: usize,
}

impl Totals {
    pub(crate) fn of<'a>(results: impl IntoIterator<Item = &'a RunResult>) -> Self {
        let mut totals = Totals {
            runs: 0,
            found: 0,
            expected: 0,
            no_bug_runs: 0,
            no_bug_false: 0,
            true_delivered: 0,
            delivered: 0,
            p50_ms: None,
            p90_ms: None,
            calls_per_job: None,
            failed: 0,
            timed_out: 0,
        };
        let mut times = Vec::new();
        let mut calls = Vec::new();
        for result in results {
            totals.runs += 1;
            totals.found += result.found.iter().filter(|found| **found).count();
            totals.expected += result.found.len();
            if result.kind != Kind::Bug {
                totals.no_bug_runs += 1;
                totals.no_bug_false += result.false_delivered();
            }
            let judged = result.judged();
            totals.true_delivered += judged.iter().filter(|judged| judged.is_true()).count();
            totals.delivered += judged.iter().filter(|judged| judged.delivered).count();
            match &result.outcome {
                Outcome::Done { job_ms, calls: job_calls, .. } => {
                    times.push(*job_ms);
                    calls.extend(*job_calls);
                }
                Outcome::Failed { .. } => totals.failed += 1,
                Outcome::TimedOut => totals.timed_out += 1,
            }
        }
        times.sort_unstable();
        totals.p50_ms = percentile(&times, 50);
        totals.p90_ms = percentile(&times, 90);
        if !calls.is_empty() {
            #[expect(clippy::cast_precision_loss, reason = "call counts are far below 2^52")]
            let mean = calls.iter().sum::<u64>() as f64 / calls.len() as f64;
            totals.calls_per_job = Some(mean);
        }
        totals
    }
}

/// The nearest-rank `percent`th percentile of `sorted`.
fn percentile(sorted: &[u64], percent: usize) -> Option<u64> {
    let rank = (sorted.len() * percent).div_ceil(100).max(1);
    sorted.get(rank - 1).copied()
}

#[cfg(test)]
mod tests {
    use archer_core::finding::Gate;

    use super::{Finding, Outcome, RunResult, Totals, percentile};
    use crate::case::{Case, Expect, Kind, Lines};

    fn bug_case() -> Case {
        Case {
            name: "refund".to_owned(),
            kind: Kind::Bug,
            message: "Allow partial refunds".to_owned(),
            branch: "main".to_owned(),
            request: None,
            expect: vec![Expect {
                path: "payments/refund.py".to_owned(),
                lines: Lines { start: 14, end: 16 },
                keywords: vec!["refund".to_owned(), "captured".to_owned()],
            }],
            before: [("payments/refund.py".to_owned(), String::new())].into(),
            after: [("payments/refund.py".to_owned(), String::new())].into(),
        }
    }

    fn clean_case() -> Case {
        Case { name: "rename".to_owned(), kind: Kind::Clean, expect: Vec::new(), ..bug_case() }
    }

    fn finding(path: &str, lines: (u32, u32), title: &str) -> Finding {
        Finding {
            path: path.to_owned(),
            line_start: lines.0,
            line_end: lines.1,
            title: title.to_owned(),
            body: "Look at the amount.".to_owned(),
            gate: Gate::Deliver,
        }
    }

    fn found(findings: Vec<Finding>) -> Vec<bool> {
        RunResult::done(&bug_case(), 1, 1_000, None, findings).found
    }

    #[test]
    fn a_finding_on_the_lines_with_a_keyword_finds_the_bug() {
        let result = RunResult::done(
            &bug_case(),
            1,
            1_000,
            None,
            vec![finding("payments/refund.py", (15, 15), "Refund can exceed the captured amount")],
        );

        assert_eq!(result.found, [true]);
        assert_eq!(result.false_delivered(), 0);
    }

    #[test]
    fn keywords_match_in_the_body_and_ignore_case() {
        let mut in_body = finding("payments/refund.py", (14, 14), "Wrong comparison");
        in_body.body = "Compares with the order total, not what was CAPTURED.".to_owned();

        assert_eq!(found(vec![in_body]), [true]);
    }

    #[test]
    fn a_finding_without_a_keyword_misses_and_is_false() {
        let result = RunResult::done(
            &bug_case(),
            1,
            1_000,
            None,
            vec![finding("payments/refund.py", (15, 15), "Wrong comparison")],
        );

        assert_eq!(result.found, [false]);
        assert_eq!(result.false_delivered(), 1);
    }

    #[test]
    fn a_report_only_finding_neither_finds_the_bug_nor_counts_as_false() {
        let report_only = |title: &str| Finding {
            gate: Gate::Report,
            ..finding("payments/refund.py", (15, 15), title)
        };
        let result = RunResult::done(
            &bug_case(),
            1,
            1_000,
            None,
            vec![
                report_only("Refund can exceed the captured amount"),
                report_only("Unused import"),
            ],
        );

        assert_eq!(result.found, [false]);
        assert_eq!(result.false_delivered(), 0);
        assert_eq!(Totals::of([&result]).delivered, 0);
    }

    #[test]
    fn a_finding_in_another_file_misses() {
        assert_eq!(found(vec![finding("payments/charge.py", (15, 15), "Refund bug")]), [false]);
    }

    #[test]
    fn a_finding_within_3_lines_of_the_range_finds_it_and_4_lines_away_misses() {
        assert_eq!(found(vec![finding("payments/refund.py", (11, 11), "Refund")]), [true]);
        assert_eq!(found(vec![finding("payments/refund.py", (19, 22), "Refund")]), [true]);
        assert_eq!(found(vec![finding("payments/refund.py", (10, 10), "Refund")]), [false]);
        assert_eq!(found(vec![finding("payments/refund.py", (20, 25), "Refund")]), [false]);
    }

    #[test]
    fn a_finding_spanning_the_range_finds_it() {
        assert_eq!(found(vec![finding("payments/refund.py", (1, 40), "Refund")]), [true]);
    }

    #[test]
    fn a_failed_or_timed_out_run_finds_nothing() {
        let failed = RunResult::failed(&bug_case(), 1, 500, "model error".to_owned());
        let timed_out = RunResult::timed_out(&bug_case(), 2);

        assert_eq!(failed.found, [false]);
        assert_eq!(timed_out.found, [false]);
        assert!(matches!(timed_out.outcome, Outcome::TimedOut));
    }

    #[test]
    fn totals_add_up_recall_false_findings_precision_and_times() {
        let true_finding = finding("payments/refund.py", (15, 15), "Refund too large");
        let false_finding = finding("payments/refund.py", (40, 40), "Unused import");
        let results = [
            RunResult::done(
                &bug_case(),
                1,
                30_000,
                None,
                vec![true_finding.clone(), false_finding.clone()],
            ),
            RunResult::done(&bug_case(), 2, 10_000, None, Vec::new()),
            RunResult::timed_out(&bug_case(), 3),
            RunResult::done(&clean_case(), 1, 20_000, None, vec![false_finding.clone()]),
            RunResult::done(&clean_case(), 2, 40_000, None, Vec::new()),
            RunResult::failed(&clean_case(), 3, 1_000, "gone".to_owned()),
        ];

        let totals = Totals::of(&results);

        assert_eq!(
            totals,
            Totals {
                runs: 6,
                found: 1,
                expected: 3,
                no_bug_runs: 3,
                no_bug_false: 1,
                true_delivered: 1,
                delivered: 3,
                p50_ms: Some(20_000),
                p90_ms: Some(40_000),
                calls_per_job: None,
                failed: 1,
                timed_out: 1,
            }
        );
    }

    #[test]
    fn calls_per_job_is_the_mean_of_the_recorded_counts() {
        let results = [
            RunResult::done(&clean_case(), 1, 1_000, Some(3), Vec::new()),
            RunResult::done(&clean_case(), 2, 1_000, Some(4), Vec::new()),
        ];

        assert_eq!(Totals::of(&results).calls_per_job, Some(3.5));
    }

    #[test]
    fn percentiles_are_nearest_rank() {
        let times: Vec<u64> = (1..=10).collect();

        assert_eq!(percentile(&times, 50), Some(5));
        assert_eq!(percentile(&times, 90), Some(9));
        assert_eq!(percentile(&[7], 90), Some(7));
        assert_eq!(percentile(&[], 50), None);
    }
}
