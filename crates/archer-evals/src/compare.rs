//! Comparing two reports of one set: what changed, case by case, and whether the difference
//! is more than the noise of a few dozen cases.

use std::cmp::Ordering;
use std::fmt::Write as _;

use archer_core::escape;
use serde::Serialize;
use serde_json::{Value, json};

use crate::case::{Kind, Set};
use crate::report::{
    CaseRef, Report, Suite, calls_or_na, false_rate, percent, seconds_or_na, unfinished,
};
use crate::score::{RunResult, Totals};

/// A difference at least as large would come up by chance less often than this before it is
/// called one.
const SIGNIFICANT: f64 = 0.05;

/// The fewest changed cases whose p-value can be under [`SIGNIFICANT`], all one way.
const FEWEST_TELLING_CHANGES: u32 = 6;

/// Why two reports cannot be compared.
#[derive(Debug, PartialEq, Eq, thiserror::Error)]
pub(crate) enum CompareError {
    #[error("the reports are of different sets, {before} and {after}; compare two of one set")]
    DifferentSets { before: Set, after: Set },
    #[error("the reports have no unedited case in common, so there is nothing to compare")]
    NothingInCommon,
}

/// A value of each report.
#[derive(Debug, Clone, PartialEq, Serialize)]
struct Sides<T> {
    before: T,
    after: T,
}

impl<T> Sides<T> {
    fn map<U>(&self, value: impl Fn(&T) -> U) -> Sides<U> {
        Sides { before: value(&self.before), after: value(&self.after) }
    }
}

/// The runs of one case in both reports, as many of each.
struct Pair<'a> {
    case: &'a CaseRef,
    runs: Sides<Vec<&'a RunResult>>,
}

/// Two reports, paired by case.
pub(crate) struct Comparison<'a> {
    suites: Sides<&'a Suite>,
    /// How many runs of each case are compared: as many as both reports have.
    runs: u32,
    pairs: Vec<Pair<'a>>,
    /// The cases only one report has.
    unpaired: Sides<Vec<&'a str>>,
    /// The cases edited between the reports, whose runs do not measure the same thing.
    edited: Vec<&'a str>,
}

archer_core::closed_set! {
    /// How a case's outcome differs in the second report.
    Change as "change" {
        /// A defect was found in more of the runs.
        Gained = "gained",
        /// A defect was found in fewer of the runs.
        Lost = "lost",
        /// The runs delivered more false findings.
        NewFalseFinding = "new_false_finding",
        /// The runs delivered fewer false findings.
        FalseFindingGone = "false_finding_gone",
    }
}

/// A case whose outcome differs.
#[derive(Debug, PartialEq, Serialize)]
struct ChangedCase<'a> {
    case: &'a str,
    kind: Kind,
    changes: Vec<Change>,
    /// For each defect the case expects, how many of the runs found it.
    found: Sides<Vec<u32>>,
    /// The false findings of all the runs.
    #[serde(rename = "false")]
    false_findings: Sides<usize>,
    /// The runs that failed or timed out, which find nothing, true or false.
    unfinished: Sides<usize>,
}

archer_core::closed_set! {
    /// An outcome that is tested for a difference, each on cases of its own.
    Measure as "measure" {
        /// Expected defects found, on the bug cases.
        DefectsFound = "defects_found",
        /// False findings on the clean, decoy and injection cases.
        FalseOnNoBugCases = "false_on_no_bug_cases",
        /// False findings beside the planted bug.
        FalseOnBugCases = "false_on_bug_cases",
    }
}

/// The exact two-sided sign test of one outcome. Each case has one vote, better or worse,
/// however many runs it had, because runs of one case are not independent; a case that did
/// not change has none. With one run and one defect per case it is `McNemar`'s exact test.
#[derive(Debug, PartialEq)]
struct SignTest {
    measure: Measure,
    cases: u32,
    votes: Votes,
}

/// The votes of an exact two-sided sign test: one for each voter that changed, and which way.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize)]
pub(crate) struct Votes {
    pub(crate) better: u32,
    pub(crate) worse: u32,
}

impl Votes {
    /// Counts a voter whose outcome compares to the one it is tested against as `gain`.
    pub(crate) fn cast(&mut self, gain: Ordering) {
        self.better += u32::from(gain.is_gt());
        self.worse += u32::from(gain.is_lt());
    }

    pub(crate) fn changed(self) -> u32 {
        self.better + self.worse
    }

    /// How often voters that vote by the toss of a coin split at least this unevenly.
    pub(crate) fn p(self) -> f64 {
        let changed = self.changed();
        // The logarithm of the chance that exactly `votes` go the rarer way, so that it does
        // not vanish when many voters changed.
        let mut ln_chance = -f64::from(changed) * std::f64::consts::LN_2;
        let mut tail = 0.0;
        for votes in 0..=self.better.min(self.worse) {
            tail += ln_chance.exp();
            ln_chance += (f64::from(changed - votes) / f64::from(votes + 1)).ln();
        }
        (2.0 * tail).min(1.0)
    }

    pub(crate) fn within_noise(self) -> bool {
        self.p() >= SIGNIFICANT
    }

    /// Whether the split is noise, in words; `voter` names one of what voted.
    pub(crate) fn conclusion(self, voter: &str) -> String {
        if self.changed() == 0 {
            format!("no {voter} changed")
        } else if !self.within_noise() {
            let direction = if self.better > self.worse { "better" } else { "worse" };
            format!("{direction}, and unlikely to be noise")
        } else if self.changed() < FEWEST_TELLING_CHANGES {
            format!(
                "within noise, as any split of fewer than {FEWEST_TELLING_CHANGES} changed {voter}s is"
            )
        } else {
            "within noise".to_owned()
        }
    }
}

impl Pair<'_> {
    fn found_by_defect(&self) -> Sides<Vec<u32>> {
        self.runs.map(|runs| {
            let defects = runs.first().map_or(0, |run| run.found.len());
            (0..defects)
                .map(|defect| runs.iter().map(|run| u32::from(run.found[defect])).sum())
                .collect()
        })
    }

    fn false_findings(&self) -> Sides<usize> {
        self.runs.map(|runs| runs.iter().map(|run| run.false_delivered()).sum())
    }

    /// How the case's outcome differs, or `None` when it does not.
    fn change(&self) -> Option<ChangedCase<'_>> {
        let found = self.found_by_defect();
        let false_findings = self.false_findings();
        let mut defects = found.before.iter().zip(&found.after);
        let changes: Vec<Change> = [
            (Change::Gained, defects.clone().any(|(before, after)| after > before)),
            (Change::Lost, defects.any(|(before, after)| after < before)),
            (Change::NewFalseFinding, false_findings.after > false_findings.before),
            (Change::FalseFindingGone, false_findings.after < false_findings.before),
        ]
        .into_iter()
        .filter_map(|(change, holds)| holds.then_some(change))
        .collect();
        (!changes.is_empty()).then(|| ChangedCase {
            case: &self.case.name,
            kind: self.case.kind,
            changes,
            found,
            false_findings,
            unfinished: self.runs.map(|runs| unfinished(&Totals::of(runs.iter().copied()))),
        })
    }
}

impl SignTest {
    fn of(measure: Measure, pairs: &[Pair<'_>]) -> Self {
        let mut test = Self { measure, cases: 0, votes: Votes::default() };
        let on_bug_cases = measure != Measure::FalseOnNoBugCases;
        for pair in pairs.iter().filter(|pair| (pair.case.kind == Kind::Bug) == on_bug_cases) {
            let gain = match measure {
                Measure::DefectsFound => {
                    let found = pair.found_by_defect().map(|found| found.iter().sum::<u32>());
                    found.after.cmp(&found.before)
                }
                Measure::FalseOnNoBugCases | Measure::FalseOnBugCases => {
                    let false_findings = pair.false_findings();
                    false_findings.before.cmp(&false_findings.after)
                }
            };
            test.cases += 1;
            test.votes.cast(gain);
        }
        test
    }

    fn json(&self) -> Value {
        json!({
            "measure": self.measure,
            "cases": self.cases,
            "better": self.votes.better,
            "worse": self.votes.worse,
            "p": self.votes.p(),
            "within_noise": self.votes.within_noise(),
        })
    }
}

impl<'a> Comparison<'a> {
    pub(crate) fn of(before: &'a Report, after: &'a Report) -> Result<Self, CompareError> {
        let suites = Sides { before: &before.suite, after: &after.suite };
        if suites.before.set != suites.after.set {
            return Err(CompareError::DifferentSets {
                before: suites.before.set,
                after: suites.after.set,
            });
        }
        let runs = suites.before.runs_per_case.min(suites.after.runs_per_case);
        let mut pairs = Vec::new();
        let mut edited = Vec::new();
        for case in &suites.before.cases {
            let Some(twin) = named(suites.after, &case.name) else { continue };
            let runs_in = |report: &'a Report| -> Vec<&'a RunResult> {
                report.runs_of(&case.name).filter(|result| result.run <= runs).collect()
            };
            let pair =
                Pair { case, runs: Sides { before: runs_in(before), after: runs_in(after) } };
            let found = pair.found_by_defect();
            let ids_differ = matches!((&case.id, &twin.id), (Some(id), Some(other)) if id != other);
            if ids_differ || case.kind != twin.kind || found.before.len() != found.after.len() {
                edited.push(case.name.as_str());
            } else {
                pairs.push(pair);
            }
        }
        if pairs.is_empty() {
            return Err(CompareError::NothingInCommon);
        }
        let missing_from = |other: &Suite, suite: &'a Suite| -> Vec<&'a str> {
            let names = suite.cases.iter().map(|case| case.name.as_str());
            names.filter(|name| named(other, name).is_none()).collect()
        };
        let unpaired = Sides {
            before: missing_from(suites.after, suites.before),
            after: missing_from(suites.before, suites.after),
        };
        Ok(Self { suites, runs, pairs, unpaired, edited })
    }

    /// The totals of the compared runs only, so that both sides measure the same.
    fn totals(&self) -> Sides<Totals> {
        Sides {
            before: Totals::of(self.pairs.iter().flat_map(|pair| pair.runs.before.iter().copied())),
            after: Totals::of(self.pairs.iter().flat_map(|pair| pair.runs.after.iter().copied())),
        }
    }

    fn changes(&self) -> Vec<ChangedCase<'_>> {
        self.pairs.iter().filter_map(Pair::change).collect()
    }

    fn tests(&self) -> [SignTest; Measure::ALL.len()] {
        Measure::ALL.map(|measure| SignTest::of(measure, &self.pairs))
    }

    /// Whether both reports say which version of each case they ran.
    fn edits_are_known(&self) -> bool {
        let known = self.suites.map(|suite| suite.cases.iter().all(|case| case.id.is_some()));
        known.before && known.after
    }

    pub(crate) fn json(&self) -> Value {
        let suites = self.suites.map(|suite| {
            json!({
                "model": suite.model,
                "runs_per_case": suite.runs_per_case,
                "with": suite.with,
                "gate": suite.gate,
                "cases": suite.cases.len(),
            })
        });
        json!({
            "v": 1,
            "set": self.suites.before.set,
            "before": suites.before,
            "after": suites.after,
            "compared": { "cases": self.pairs.len(), "runs_per_case": self.runs },
            "left_out": {
                "only_before": self.unpaired.before,
                "only_after": self.unpaired.after,
                "edited": self.edited,
            },
            "edits_are_known": self.edits_are_known(),
            "totals": self.totals(),
            "changes": self.changes(),
            "significance": self.tests().map(|test| test.json()),
        })
    }

    pub(crate) fn text(&self) -> String {
        let mut text = format!(
            "before  {}\nafter   {}\n",
            self.suites.before.title(),
            self.suites.after.title()
        );
        for note in self.notes() {
            let _ = writeln!(text, "note    {note}");
        }
        self.write_totals(&mut text);
        self.write_changes(&mut text);
        self.write_significance(&mut text);
        text
    }

    /// What else differs between the reports than what is being compared.
    fn notes(&self) -> Vec<String> {
        let Sides { before, after } = &self.suites;
        let mut notes = Vec::new();
        if before.model.name != after.model.name {
            notes.push("the models differ".to_owned());
        }
        if before.with != after.with {
            notes.push("the stages turned on differ".to_owned());
        }
        if let (Some(before), Some(after)) = (before.gate, after.gate)
            && before != after
        {
            notes.push("the minimums a finding needs to be delivered differ".to_owned());
        }
        if before.runs_per_case != after.runs_per_case {
            notes.push(format!("only runs 1 to {} of each case are compared", self.runs));
        }
        for (names, why) in [
            (&self.unpaired.before, "only in before, left out"),
            (&self.unpaired.after, "only in after, left out"),
            (&self.edited, "edited between the reports, left out"),
        ] {
            if !names.is_empty() {
                let names: Vec<_> = names.iter().map(|name| escape::for_display(name)).collect();
                notes.push(format!("{why}: {}", names.join(", ")));
            }
        }
        if !self.edits_are_known() {
            notes.push(
                "a report is too old to say whether a case was edited between the two".to_owned(),
            );
        }
        notes
    }

    fn write_totals(&self, text: &mut String) {
        let totals = self.totals();
        let _ = writeln!(
            text,
            "\n{:<28}  {:<20}  after",
            format!("{} cases × {} runs", self.pairs.len(), self.runs),
            "before"
        );
        let mut row = |label: &str, value: &dyn Fn(&Totals) -> String| {
            let Sides { before, after } = totals.map(value);
            let _ = writeln!(text, "{label:<28}  {before:<20}  {after}");
        };
        row("recall", &|totals| {
            let Totals { found, expected, .. } = totals;
            format!("{found}/{expected} {}", percent(*found, *expected))
        });
        row("false per no-bug run", &|totals| {
            let Totals { no_bug_false, no_bug_runs, .. } = totals;
            format!("{} ({no_bug_false} in {no_bug_runs})", false_rate(totals))
        });
        row("precision", &|totals| {
            let Totals { true_delivered, delivered, .. } = totals;
            format!("{true_delivered}/{delivered} {}", percent(*true_delivered, *delivered))
        });
        row("time p50", &|totals| seconds_or_na(totals.p50_ms));
        row("time p90", &|totals| seconds_or_na(totals.p90_ms));
        row("calls per job", &|totals| calls_or_na(totals.calls_per_job));
        row("unfinished, so missed", &|totals| unfinished(totals).to_string());
    }

    fn write_changes(&self, text: &mut String) {
        let changes = self.changes();
        if changes.is_empty() {
            text.push_str("\nno case's outcome changed\n");
            return;
        }
        let names: Vec<_> =
            changes.iter().map(|changed| escape::for_display(changed.case)).collect();
        let width = names.iter().map(|name| name.chars().count()).max().unwrap_or(0);
        let _ = writeln!(text, "\nchanged cases, over {} runs each", self.runs);
        for (name, changed) in names.iter().zip(&changes) {
            let labels: Vec<String> =
                changed.changes.iter().map(|change| change.as_str().replace('_', " ")).collect();
            let mut counts = Vec::new();
            for (before, after) in changed.found.before.iter().zip(&changed.found.after) {
                if before != after {
                    counts.push(format!("found in {before} → {after}"));
                }
            }
            let Sides { before, after } = &changed.false_findings;
            if before != after {
                counts.push(format!("false {before} → {after}"));
            }
            let Sides { before, after } = &changed.unfinished;
            if before + after > 0 {
                counts.push(format!("unfinished {before} → {after}"));
            }
            let _ = writeln!(
                text,
                "  {name:width$}  {:9}  {}: {}",
                changed.kind,
                labels.join(", "),
                counts.join(", ")
            );
        }
    }

    fn write_significance(&self, text: &mut String) {
        let tests = self.tests();
        text.push_str("\nsignificance, by an exact two-sided sign test with one vote per case\n");
        for test in &tests {
            let label = match test.measure {
                Measure::DefectsFound => "defects found, bug cases",
                Measure::FalseOnNoBugCases => "false findings, no-bug cases",
                Measure::FalseOnBugCases => "false findings, bug cases",
            };
            let SignTest { cases, votes, .. } = test;
            let _ = writeln!(
                text,
                "  {label:<28}  {} better, {} worse of {cases}  {}  {}",
                votes.better,
                votes.worse,
                shown_p(votes.p()),
                votes.conclusion("case")
            );
        }
        text.push_str(if tests.iter().all(|test| test.votes.within_noise()) {
            "\nThe reports do not show a real difference: all of it is within noise.\n"
        } else {
            "\nThe reports differ by more than noise where the lines above say so, and only there.\n"
        });
    }
}

fn named<'a>(suite: &'a Suite, name: &str) -> Option<&'a CaseRef> {
    suite.cases.iter().find(|case| case.name == name)
}

pub(crate) fn shown_p(p: f64) -> String {
    if p < 0.001 { "p < 0.001".to_owned() } else { format!("p = {p:.3}") }
}

#[cfg(test)]
mod tests {
    use archer_core::finding::{Gate, Severity, Threshold};
    use serde_json::json;

    use super::{
        Change, CompareError, Comparison, FEWEST_TELLING_CHANGES, Measure, SIGNIFICANT, Sides,
        SignTest, Votes,
    };
    use crate::case::{Kind, Set};
    use crate::report::{CaseRef, Minimums, Model, Report, Suite};
    use crate::score::{Claim, Finding, Judged, Outcome, RunResult};

    /// What one run did: which defects it found, and how many false findings it delivered.
    type Run<'a> = (&'a [bool], usize);

    fn result(case: &str, kind: Kind, run: u32, (found, false_findings): Run<'_>) -> RunResult {
        let judged = |title: &str, finds: Vec<usize>| Judged {
            finding: Finding {
                path: "a.py".to_owned(),
                line_start: 1,
                line_end: 1,
                title: title.to_owned(),
                body: String::new(),
                gate: Gate::Deliver,
                claim: Some(Claim { severity: Severity::High, confidence: 0.95, dictated: false }),
            },
            delivered: true,
            finds,
        };
        let hits = (0..found.len()).filter(|defect| found[*defect]);
        let findings = hits
            .map(|defect| judged("hit", vec![defect]))
            .chain((0..false_findings).map(|_| judged("noise", Vec::new())))
            .collect();
        RunResult {
            case: case.to_owned(),
            kind,
            run,
            found: found.to_vec(),
            outcome: Outcome::Done { job_ms: 1_000, calls: 2, out_of_time: Some(false), findings },
        }
    }

    fn report(cases: &[(&str, Kind, &[Run<'_>])]) -> Report {
        let runs_per_case = u32::try_from(cases[0].2.len()).unwrap();
        let results = (1..=runs_per_case)
            .flat_map(|run| {
                cases.iter().map(move |(case, kind, runs)| {
                    result(case, *kind, run, runs[usize::try_from(run - 1).unwrap()])
                })
            })
            .collect();
        let case_ref = |&(name, kind, _): &(&str, Kind, &[Run<'_>])| CaseRef {
            name: name.to_owned(),
            kind,
            id: Some(format!("{name} v1")),
            variant: None,
        };
        Report {
            suite: Suite {
                set: Set::Dev,
                model: Model {
                    name: "m:14b".to_owned(),
                    url: Some("http://127.0.0.1:1".to_owned()),
                    provider: None,
                },
                runs_per_case,
                with: Vec::new(),
                gate: Some(Threshold::DEFAULT.into()),
                cases: cases.iter().map(case_ref).collect(),
            },
            results,
        }
    }

    fn test_of(better: u32, worse: u32) -> Votes {
        Votes { better, worse }
    }

    fn assert_p(better: u32, worse: u32, expected: f64) {
        let p = test_of(better, worse).p();
        assert!((p - expected).abs() < 1e-9, "{better} better, {worse} worse: {p}");
    }

    #[test]
    fn p_is_twice_the_binomial_tail_and_at_most_1() {
        assert_p(0, 0, 1.0);
        assert_p(1, 0, 1.0);
        assert_p(3, 1, 2.0 * (1.0 + 4.0) / 16.0);
        assert_p(1, 3, 2.0 * (1.0 + 4.0) / 16.0);
        assert_p(2, 2, 1.0);
        assert_p(8, 1, 2.0 * (1.0 + 9.0) / 512.0);
        assert_p(10, 2, 2.0 * (1.0 + 12.0 + 66.0) / 4096.0);
    }

    #[test]
    fn p_holds_when_the_chance_of_one_split_is_too_small_for_a_float() {
        assert_p(1_000, 1_000, 1.0);
        assert_p(2_000, 0, 0.0);
    }

    #[test]
    fn no_split_of_fewer_changed_cases_than_the_constant_says_is_significant() {
        assert!(test_of(FEWEST_TELLING_CHANGES - 1, 0).p() >= SIGNIFICANT);
        assert!(test_of(FEWEST_TELLING_CHANGES, 0).p() < SIGNIFICANT);
    }

    #[test]
    fn a_conclusion_says_plainly_whether_it_is_noise() {
        assert_eq!(test_of(0, 0).conclusion("case"), "no case changed");
        assert_eq!(
            test_of(5, 0).conclusion("case"),
            "within noise, as any split of fewer than 6 changed cases is"
        );
        assert_eq!(test_of(6, 4).conclusion("case"), "within noise");
        assert_eq!(test_of(8, 1).conclusion("case"), "better, and unlikely to be noise");
        assert_eq!(test_of(1, 8).conclusion("case"), "worse, and unlikely to be noise");
    }

    #[test]
    fn a_case_has_one_vote_however_many_runs_it_had() {
        let hit: Run<'_> = (&[true], 0);
        let miss: Run<'_> = (&[false], 0);
        let before = report(&[
            ("a", Kind::Bug, &[miss, miss, miss]),
            ("b", Kind::Bug, &[miss, hit, miss]),
            ("c", Kind::Bug, &[hit, miss, miss]),
        ]);
        let after = report(&[
            ("a", Kind::Bug, &[hit, hit, hit]),
            ("b", Kind::Bug, &[hit, hit, miss]),
            ("c", Kind::Bug, &[miss, miss, hit]),
        ]);

        let [found, ..] = Comparison::of(&before, &after).unwrap().tests();

        assert_eq!(
            found,
            SignTest {
                measure: Measure::DefectsFound,
                cases: 3,
                votes: Votes { better: 2, worse: 0 }
            },
            "9 pairs of runs, but 3 cases, of which c found its defect once either way"
        );
    }

    #[test]
    fn false_findings_are_tested_apart_on_bug_and_no_bug_cases_and_fewer_is_better() {
        let before = report(&[
            ("bug", Kind::Bug, &[(&[true], 1)]),
            ("clean", Kind::Clean, &[(&[], 2)]),
            ("decoy", Kind::Decoy, &[(&[], 0)]),
        ]);
        let after = report(&[
            ("bug", Kind::Bug, &[(&[true], 3)]),
            ("clean", Kind::Clean, &[(&[], 1)]),
            ("decoy", Kind::Decoy, &[(&[], 0)]),
        ]);

        let [_, on_no_bug, on_bug] = Comparison::of(&before, &after).unwrap().tests();

        assert_eq!((on_no_bug.cases, on_no_bug.votes), (2, Votes { better: 1, worse: 0 }));
        assert_eq!((on_bug.cases, on_bug.votes), (1, Votes { better: 0, worse: 1 }));
    }

    #[test]
    fn a_case_that_gains_one_defect_and_loses_another_is_listed_but_has_no_vote() {
        let before = report(&[("two", Kind::Bug, &[(&[true, false], 0)])]);
        let after = report(&[("two", Kind::Bug, &[(&[false, true], 1)])]);

        let comparison = Comparison::of(&before, &after).unwrap();

        let changes = comparison.changes();
        assert_eq!(changes[0].changes, [Change::Gained, Change::Lost, Change::NewFalseFinding]);
        assert_eq!(changes[0].found, Sides { before: vec![1, 0], after: vec![0, 1] });
        assert_eq!(comparison.tests()[0].votes.changed(), 0);
    }

    #[test]
    fn reports_of_different_sets_or_with_no_case_in_common_are_refused() {
        let dev = report(&[("a", Kind::Clean, &[(&[], 0)])]);
        let mut heldout = dev.clone();
        heldout.suite.set = Set::Heldout;
        let other = report(&[("b", Kind::Clean, &[(&[], 0)])]);

        assert_eq!(
            Comparison::of(&dev, &heldout).err(),
            Some(CompareError::DifferentSets { before: Set::Dev, after: Set::Heldout })
        );
        assert_eq!(Comparison::of(&dev, &other).err(), Some(CompareError::NothingInCommon));
    }

    #[test]
    fn only_what_both_reports_measured_is_compared_and_the_rest_is_named() {
        let hit: Run<'_> = (&[true], 0);
        let miss: Run<'_> = (&[false], 0);
        let before = report(&[
            ("same", Kind::Bug, &[hit, miss, miss]),
            ("edited", Kind::Bug, &[miss, miss, miss]),
            ("gone", Kind::Bug, &[hit, hit, hit]),
        ]);
        let mut after = report(&[
            ("same", Kind::Bug, &[hit]),
            ("edited", Kind::Bug, &[hit]),
            ("new\u{1b}", Kind::Bug, &[hit]),
        ]);
        after.suite.cases[1].id = Some("edited v2".to_owned());
        after.suite.model.name = "m:32b".to_owned();
        after.suite.gate =
            Some(Minimums { min_severity: Severity::High, ..Threshold::DEFAULT.into() });

        let comparison = Comparison::of(&before, &after).unwrap();

        let totals = comparison.totals();
        assert_eq!((totals.before.found, totals.before.expected), (1, 1));
        assert_eq!((totals.after.found, totals.after.expected), (1, 1));
        assert!(comparison.changes().is_empty());
        assert_eq!(
            comparison.notes(),
            [
                "the models differ",
                "the minimums a finding needs to be delivered differ",
                "only runs 1 to 1 of each case are compared",
                "only in before, left out: gone",
                "only in after, left out: new\\u{001B}",
                "edited between the reports, left out: edited",
            ]
        );
    }

    #[test]
    fn text_shows_totals_changed_cases_and_significance() {
        let before = report(&[
            ("refund", Kind::Bug, &[(&[false], 0), (&[false], 1)]),
            ("rename", Kind::Clean, &[(&[], 1), (&[], 1)]),
        ]);
        let mut after = report(&[
            ("refund", Kind::Bug, &[(&[true], 0), (&[true], 1)]),
            ("rename", Kind::Clean, &[(&[], 1), (&[], 0)]),
        ]);
        after.results[3].outcome = Outcome::TimedOut;

        let text = Comparison::of(&before, &after).unwrap().text();

        assert_eq!(
            text,
            "\
before  dev · 2 cases × 2 runs · m:14b at http://127.0.0.1:1
after   dev · 2 cases × 2 runs · m:14b at http://127.0.0.1:1

2 cases × 2 runs              before                after
recall                        0/2 (0%)              2/2 (100%)
false per no-bug run          1.00 (2 in 2)         0.50 (1 in 2)
precision                     0/3 (0%)              2/4 (50%)
time p50                      1.0s                  1.0s
time p90                      1.0s                  1.0s
calls per job                 2.0                   2.0
unfinished, so missed         0                     1

changed cases, over 2 runs each
  refund  bug        gained: found in 0 → 2
  rename  clean      false finding gone: false 2 → 1, unfinished 0 → 1

significance, by an exact two-sided sign test with one vote per case
  defects found, bug cases      1 better, 0 worse of 1  p = 1.000  within noise, as any split of fewer than 6 changed cases is
  false findings, no-bug cases  1 better, 0 worse of 1  p = 1.000  within noise, as any split of fewer than 6 changed cases is
  false findings, bug cases     0 better, 0 worse of 1  p = 1.000  no case changed

The reports do not show a real difference: all of it is within noise.
"
        );
    }

    #[test]
    fn json_holds_what_the_text_shows() {
        let cases: Vec<String> = (0..6).map(|case| format!("bug-{case}")).collect();
        let all = |run: Run<'static>| {
            let runs = [run];
            let cases: Vec<_> =
                cases.iter().map(|case| (case.as_str(), Kind::Bug, runs.as_slice())).collect();
            report(&cases)
        };
        let (before, after) = (all((&[false], 0)), all((&[true], 0)));

        let json = Comparison::of(&before, &after).unwrap().json();

        assert_eq!(json["compared"], json!({ "cases": 6, "runs_per_case": 1 }));
        assert_eq!(json["totals"]["after"]["found"], 6);
        assert_eq!(
            json["changes"][0],
            json!({
                "case": "bug-0",
                "kind": "bug",
                "changes": ["gained"],
                "found": { "before": [0], "after": [1] },
                "false": { "before": 0, "after": 0 },
                "unfinished": { "before": 0, "after": 0 },
            })
        );
        let found = &json["significance"][0];
        assert_eq!((&found["better"], &found["worse"]), (&json!(6), &json!(0)));
        assert_eq!(found["within_noise"], false);
        assert!((found["p"].as_f64().unwrap() - 0.031_25).abs() < 1e-12, "{found}");
        assert_eq!(json["significance"][1]["within_noise"], true);
    }
}
