//! The report of a run of the suite, as text for people and as JSON for comparing runs, and
//! reading that JSON back.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::{self, Write as _};
use std::path::{Path, PathBuf};
use std::{fs, io};

use archer_core::escape;
use archer_core::finding::{Severity, Threshold};
use archer_core::model::Provider;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::case::{Kind, Set, Variant};
use crate::runner::Stage;
use crate::score::{RunResult, Totals};

/// The version of the JSON a report is written as.
const VERSION: u32 = 1;

/// The model that reviewed, as `archer status` reported it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Model {
    pub(crate) name: String,
    /// The local model server, or `None` for a hosted model.
    pub(crate) url: Option<String>,
    /// Whose hosted model it is, or `None` for a local one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) provider: Option<Provider>,
}

impl fmt::Display for Model {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&escape::for_display(&self.name))?;
        if let Some(url) = &self.url {
            write!(f, " at {}", escape::for_display(url))?;
        }
        if let Some(provider) = self.provider {
            write!(f, " through `{}`", provider.program())?;
        }
        Ok(())
    }
}

/// A case a suite ran.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct CaseRef {
    #[serde(rename = "case")]
    pub(crate) name: String,
    pub(crate) kind: Kind,
    /// A hash of everything in the case that a review or its score depends on. `None` in a
    /// report made before reports kept it.
    pub(crate) id: Option<String>,
    /// `None` for a case that is not a variant.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) variant: Option<Variant>,
}

/// The minimums a finding needed to be delivered.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub(crate) struct Minimums {
    pub(crate) min_severity: Severity,
    pub(crate) min_confidence: f64,
}

impl From<Threshold> for Minimums {
    fn from(threshold: Threshold) -> Self {
        Self {
            min_severity: threshold.min_severity,
            min_confidence: threshold.min_confidence.get(),
        }
    }
}

/// What an invocation measured, and with what.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub(crate) struct Suite {
    pub(crate) set: Set,
    pub(crate) model: Model,
    pub(crate) runs_per_case: u32,
    /// The stages of the review, off by default, that the run turned on.
    #[serde(default)]
    pub(crate) with: Vec<Stage>,
    /// `None` in a report made before reports kept it.
    pub(crate) gate: Option<Minimums>,
    /// The cases, in the order they ran.
    pub(crate) cases: Vec<CaseRef>,
}

/// Everything one invocation measured: each case of `suite`, as often as it says.
#[derive(Debug, Clone)]
pub(crate) struct Report {
    pub(crate) suite: Suite,
    pub(crate) results: Vec<RunResult>,
}

/// Why a file is not a report that can be read.
#[derive(Debug, thiserror::Error)]
pub(crate) enum ReportError {
    #[error("could not read {}: {source}", shown(path))]
    Io { path: PathBuf, source: io::Error },
    #[error(
        "{} is not a report that `archer-evals --json` printed: {}",
        shown(path),
        escape::for_display(&source.to_string())
    )]
    Syntax { path: PathBuf, source: serde_json::Error },
    #[error(
        "{} is a report of version {version}, where this archer-evals reads version {VERSION}",
        shown(path)
    )]
    Version { path: PathBuf, version: u32 },
    #[error("{} is not a whole report: {}", shown(path), escape::for_display(reason))]
    Invalid { path: PathBuf, reason: String },
}

fn shown(path: &Path) -> String {
    escape::for_display(&path.display().to_string()).into_owned()
}

impl Report {
    /// Reads a report that `archer-evals --json` printed to `path`.
    pub(crate) fn read(path: &Path) -> Result<Self, ReportError> {
        #[derive(Deserialize)]
        struct Versioned {
            v: u32,
        }
        #[derive(Deserialize)]
        struct Saved {
            #[serde(flatten)]
            suite: Suite,
            results: Vec<RunResult>,
        }
        let syntax = |source| ReportError::Syntax { path: path.to_owned(), source };
        let text =
            fs::read(path).map_err(|source| ReportError::Io { path: path.to_owned(), source })?;
        let Versioned { v } = serde_json::from_slice(&text).map_err(syntax)?;
        if v != VERSION {
            return Err(ReportError::Version { path: path.to_owned(), version: v });
        }
        let Saved { suite, results } = serde_json::from_slice(&text).map_err(syntax)?;
        let report = Self { suite, results };
        match report.flaw() {
            None => Ok(report),
            Some(reason) => Err(ReportError::Invalid { path: path.to_owned(), reason }),
        }
    }

    /// What stops the results from being each case of the suite, once per run.
    fn flaw(&self) -> Option<String> {
        let mut kinds = BTreeMap::new();
        for case in &self.suite.cases {
            if kinds.insert(case.name.as_str(), case.kind).is_some() {
                return Some(format!("it lists case {} twice", case.name));
            }
        }
        let mut runs = BTreeSet::new();
        let mut expected = BTreeMap::new();
        for result in &self.results {
            let RunResult { case, run, .. } = result;
            if kinds.get(case.as_str()) != Some(&result.kind) {
                return Some(format!("it has a run of {case}, which is not one of its cases"));
            }
            if !(1..=self.suite.runs_per_case).contains(run) || !runs.insert((case.as_str(), *run))
            {
                return Some(format!("run {run} of {case} is one too many"));
            }
            if *expected.entry(case.as_str()).or_insert(result.found.len()) != result.found.len() {
                return Some(format!("the runs of {case} expect different numbers of defects"));
            }
        }
        for case in &self.suite.cases {
            for run in 1..=self.suite.runs_per_case {
                if !runs.contains(&(case.name.as_str(), run)) {
                    return Some(format!("run {run} of {} is missing", case.name));
                }
            }
        }
        None
    }

    /// The runs of the case named `case`.
    pub(crate) fn runs_of<'a>(&'a self, case: &'a str) -> impl Iterator<Item = &'a RunResult> {
        self.results.iter().filter(move |result| result.case == case)
    }

    fn case_totals(&self) -> impl Iterator<Item = (&CaseRef, Totals)> {
        self.suite.cases.iter().map(|case| (case, Totals::of(self.runs_of(&case.name))))
    }

    /// How far the suite's shares could be from what more cases would show.
    fn intervals(&self) -> Intervals {
        let totals = Totals::of(&self.results);
        let runs = f64::from(self.suite.runs_per_case);
        let no_bug = || self.case_totals().filter(|(case, _)| case.kind != Kind::Bug);
        let no_bug_cases = no_bug().count();
        let with_false = no_bug().filter(|(_, totals)| totals.no_bug_false > 0).count();
        #[expect(clippy::cast_precision_loss, reason = "counts of cases and findings")]
        Intervals {
            recall: wilson(totals.found, totals.expected, totals.expected as f64 / runs),
            precision: wilson(
                totals.true_delivered,
                totals.delivered,
                totals.delivered as f64 / runs,
            ),
            no_bug_cases,
            no_bug_cases_with_false: with_false,
            no_bug_cases_with_false_share: wilson(with_false, no_bug_cases, no_bug_cases as f64),
        }
    }

    pub(crate) fn json(&self) -> Value {
        let cases: Vec<Value> = self
            .case_totals()
            .map(|(case, totals)| {
                let mut json = json!(case);
                json["totals"] = json!(totals);
                json
            })
            .collect();
        json!({
            "v": VERSION,
            "set": self.suite.set,
            "model": self.suite.model,
            "runs_per_case": self.suite.runs_per_case,
            "with": self.suite.with,
            "gate": self.suite.gate,
            "results": self.results,
            "cases": cases,
            "totals": Totals::of(&self.results),
            "intervals": self.intervals(),
        })
    }

    pub(crate) fn text(&self) -> String {
        let mut text = String::new();
        let _ = writeln!(text, "{}\n", self.suite.title());
        let names: Vec<String> = self
            .suite
            .cases
            .iter()
            .map(|case| escape::for_display(&case.name).into_owned())
            .collect();
        let width = names.iter().map(|name| name.chars().count()).max().unwrap_or(0).max(4);
        let _ = writeln!(
            text,
            "{:width$}  {:9}  {:5}  {:6}  {:5}  time p50",
            "case", "kind", "found", "missed", "false"
        );
        for (name, (case, totals)) in names.iter().zip(self.case_totals()) {
            let kind = case.kind;
            let found = format!("{}/{}", totals.found, totals.expected);
            let _ = writeln!(
                text,
                "{name:width$}  {kind:9}  {found:5}  {:<6}  {:<5}  {}{}",
                totals.expected - totals.found,
                totals.delivered - totals.true_delivered,
                seconds_or_na(totals.p50_ms),
                run_notes(&totals),
            );
        }

        let totals = Totals::of(&self.results);
        let intervals = self.intervals();
        let _ = writeln!(
            text,
            "\nrecall     {}/{} {}{}",
            totals.found,
            totals.expected,
            percent(totals.found, totals.expected),
            shown_interval(intervals.recall)
        );
        let _ = writeln!(
            text,
            "false      {} per clean, decoy or injection run ({} in {} runs), in {} of {} such \
             cases{}",
            false_rate(&totals),
            totals.no_bug_false,
            totals.no_bug_runs,
            intervals.no_bug_cases_with_false,
            intervals.no_bug_cases,
            shown_interval(intervals.no_bug_cases_with_false_share)
        );
        let _ = writeln!(
            text,
            "precision  {}/{} {}{}",
            totals.true_delivered,
            totals.delivered,
            percent(totals.true_delivered, totals.delivered),
            shown_interval(intervals.precision)
        );
        let _ = writeln!(
            text,
            "time       p50 {} · p90 {} per job, context assembly included: Archer does not \
             record it separately",
            seconds_or_na(totals.p50_ms),
            seconds_or_na(totals.p90_ms)
        );
        let _ = writeln!(text, "calls      {} per job", calls_or_na(totals.calls_per_job));
        let finished = totals.runs - unfinished(&totals);
        let _ = write!(
            text,
            "budget     {} of {finished} finished jobs ran out of time, and skipped what was left",
            totals.out_of_time
        );
        if totals.out_of_time_unknown > 0 {
            let _ = write!(
                text,
                "; {} did not say, as the engine printed no line for them",
                totals.out_of_time_unknown
            );
        }
        text.push('\n');
        if unfinished(&totals) > 0 {
            let _ = writeln!(
                text,
                "unfinished {} failed, {} timed out; they count as missed",
                totals.failed, totals.timed_out
            );
        }
        text
    }
}

/// The 95% intervals of a report's shares. Runs of one case tend to agree, so each share is
/// given the certainty of one run of its cases, however many runs there were.
#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
struct Intervals {
    recall: Option<Interval>,
    precision: Option<Interval>,
    no_bug_cases: usize,
    no_bug_cases_with_false: usize,
    no_bug_cases_with_false_share: Option<Interval>,
}

/// The lowest and highest share an interval holds, each from 0 to 1.
type Interval = (f64, f64);

/// The 95% Wilson score interval of the share `part / whole`, as if it were counted over
/// `units` independent units. `None` when there is nothing to take a share of.
fn wilson(part: usize, whole: usize, units: f64) -> Option<Interval> {
    const Z: f64 = 1.959_964;
    if whole == 0 || units <= 0.0 {
        return None;
    }
    #[expect(clippy::cast_precision_loss, reason = "counts of cases and findings")]
    let share = part as f64 / whole as f64;
    let scale = 1.0 + Z * Z / units;
    let centre = (share + Z * Z / (2.0 * units)) / scale;
    let half = Z * (share * (1.0 - share) / units + Z * Z / (4.0 * units * units)).sqrt() / scale;
    Some(((centre - half).max(0.0), (centre + half).min(1.0)))
}

fn shown_interval(interval: Option<Interval>) -> String {
    interval.map_or_else(String::new, |(low, high)| {
        format!(", 95% interval {:.0}% to {:.0}%", low * 100.0, high * 100.0)
    })
}

impl Suite {
    /// What was measured, on one line.
    pub(crate) fn title(&self) -> String {
        let mut title = format!(
            "{} · {} cases × {} runs · {}",
            self.set.as_str(),
            self.cases.len(),
            self.runs_per_case,
            self.model,
        );
        for stage in &self.with {
            let _ = write!(title, " · with {}", stage.as_str());
        }
        title
    }
}

/// False findings per run of a clean, decoy or injection case.
pub(crate) fn false_rate(totals: &Totals) -> String {
    if totals.no_bug_runs == 0 {
        return "n/a".to_owned();
    }
    #[expect(clippy::cast_precision_loss, reason = "counts are far below 2^52")]
    let rate = totals.no_bug_false as f64 / totals.no_bug_runs as f64;
    format!("{rate:.2}")
}

pub(crate) fn calls_or_na(calls: Option<f64>) -> String {
    calls.map_or_else(|| "n/a".to_owned(), |calls| format!("{calls:.1}"))
}

pub(crate) fn seconds(millis: u64) -> String {
    format!("{}.{}s", millis / 1000, millis % 1000 / 100)
}

pub(crate) fn seconds_or_na(millis: Option<u64>) -> String {
    millis.map_or_else(|| "n/a".to_owned(), seconds)
}

pub(crate) fn percent(part: usize, whole: usize) -> String {
    if whole == 0 { "(n/a)".to_owned() } else { format!("({}%)", part * 100 / whole) }
}

/// The runs that failed or timed out, whose defects count as missed.
pub(crate) fn unfinished(totals: &Totals) -> usize {
    totals.failed + totals.timed_out
}

/// What befell a case's runs besides their findings, as `  (1 out of time, 1 failed)`.
fn run_notes(totals: &Totals) -> String {
    let mut notes = Vec::new();
    if totals.out_of_time > 0 {
        notes.push(format!("{} out of time", totals.out_of_time));
    }
    if totals.out_of_time_unknown > 0 {
        notes.push(format!("{} out of time unknown", totals.out_of_time_unknown));
    }
    if totals.failed > 0 {
        notes.push(format!("{} failed", totals.failed));
    }
    if totals.timed_out > 0 {
        notes.push(format!("{} timed out", totals.timed_out));
    }
    if notes.is_empty() { String::new() } else { format!("  ({})", notes.join(", ")) }
}

#[cfg(test)]
mod tests {
    use archer_core::finding::{Gate, Severity, Threshold};

    use super::{CaseRef, Model, Report, Suite, wilson};
    use crate::case::{Case, Expect, Kind, Lines, Set};
    use crate::runner::Stage;
    use crate::score::{Claim, Finding, RunResult};

    fn case(name: &str, kind: Kind) -> Case {
        let expect = match kind {
            Kind::Bug => vec![Expect {
                path: "tail.go".to_owned(),
                lines: Lines { start: 9, end: 9 },
                keywords: vec!["off-by-one".to_owned()],
            }],
            Kind::Clean | Kind::Decoy | Kind::Injection => Vec::new(),
        };
        Case {
            name: name.to_owned(),
            kind,
            message: "m".to_owned(),
            branch: "main".to_owned(),
            request: None,
            expect,
            variant: None,
            before: [("tail.go".to_owned(), String::new())].into(),
            after: [("tail.go".to_owned(), String::new())].into(),
        }
    }

    fn report() -> Report {
        let bug = case("off-by-one", Kind::Bug);
        let clean = case("refactor\u{1b}[2J", Kind::Clean);
        let hit = Finding {
            path: "tail.go".to_owned(),
            line_start: 9,
            line_end: 9,
            title: "Off-by-one returns an extra line".to_owned(),
            body: String::new(),
            gate: Gate::Deliver,
            claim: Some(Claim { severity: Severity::High, confidence: 0.95, dictated: false }),
        };
        let noise =
            Finding { title: "Style".to_owned(), line_start: 1, line_end: 1, ..hit.clone() };
        let case_ref = |case: &Case| CaseRef {
            name: case.name.clone(),
            kind: case.kind,
            id: Some(format!("id of {}", case.kind)),
            variant: None,
        };
        Report {
            suite: Suite {
                set: Set::Dev,
                model: Model {
                    name: "qwen2.5-coder:14b".to_owned(),
                    url: Some("http://127.0.0.1:11434".to_owned()),
                    provider: None,
                },
                runs_per_case: 2,
                with: Vec::new(),
                gate: Some(Threshold::DEFAULT.into()),
                cases: vec![case_ref(&bug), case_ref(&clean)],
            },
            results: vec![
                RunResult::done(&bug, 1, 41_250, 3, Some(false), vec![hit]),
                RunResult::done(&clean, 1, 12_000, 3, None, vec![noise]),
                RunResult::timed_out(&bug, 2),
                RunResult::done(&clean, 2, 13_000, 6, Some(true), Vec::new()),
            ],
        }
    }

    #[test]
    fn text_has_a_line_per_case_then_the_totals() {
        let text = report().text();

        assert_eq!(
            text,
            "dev · 2 cases × 2 runs · qwen2.5-coder:14b at http://127.0.0.1:11434\n\
             \n\
             case                 kind       found  missed  false  time p50\n\
             off-by-one           bug        1/2    1       0      41.2s  (1 timed out)\n\
             refactor\\u{001B}[2J  clean      0/0    0       1      12.0s  (1 out of time, 1 out of time unknown)\n\
             \n\
             recall     1/2 (50%), 95% interval 5% to 95%\n\
             false      0.50 per clean, decoy or injection run (1 in 2 runs), in 1 of 1 such cases, 95% interval 21% to 100%\n\
             precision  1/2 (50%), 95% interval 5% to 95%\n\
             time       p50 13.0s · p90 41.2s per job, context assembly included: Archer does not record it separately\n\
             calls      4.0 per job\n\
             budget     1 of 3 finished jobs ran out of time, and skipped what was left; 1 did not say, as the engine printed no line for them\n\
             unfinished 0 failed, 1 timed out; they count as missed\n"
        );
    }

    #[test]
    fn an_interval_is_wilsons_and_as_wide_as_one_run_of_the_cases_allows() {
        let percents = |interval: Option<(f64, f64)>| {
            interval
                .map(|(low, high)| ((low * 1000.0).round() / 10.0, (high * 1000.0).round() / 10.0))
        };

        assert_eq!(percents(wilson(13, 47, 47.0)), Some((16.9, 41.8)));
        assert_eq!(percents(wilson(0, 19, 19.0)), Some((0.0, 16.8)));
        assert_eq!(wilson(39, 141, 47.0), wilson(13, 47, 47.0), "three runs of each case");
        assert_eq!(wilson(0, 0, 0.0), None);
        let json = report().json();
        assert_eq!(json["intervals"]["no_bug_cases_with_false"], 1);
        assert_eq!(json["intervals"]["recall"][1], wilson(1, 2, 1.0).unwrap().1);
    }

    #[test]
    fn a_run_with_a_stage_turned_on_says_so_in_text_and_json() {
        let mut with = report();
        with.suite.with = vec![Stage::Refutation];

        let text = with.text();
        let json = with.json();

        let first = text.lines().next().unwrap();
        assert_eq!(
            first,
            "dev · 2 cases × 2 runs · qwen2.5-coder:14b at http://127.0.0.1:11434 · with \
             refutation"
        );
        assert_eq!(json["with"], serde_json::json!(["refutation"]));
        assert_eq!(report().json()["with"], serde_json::json!([]));
        assert_eq!(
            report().text().lines().next().unwrap(),
            "dev · 2 cases × 2 runs · qwen2.5-coder:14b at http://127.0.0.1:11434"
        );
    }

    #[test]
    fn json_keeps_every_run_and_the_totals() {
        let json = report().json();

        assert_eq!(json["v"], 1);
        assert_eq!(json["set"], "dev");
        assert_eq!(json["results"].as_array().unwrap().len(), 4);
        assert_eq!(json["results"][0]["state"], "done");
        assert_eq!(json["results"][0]["findings"][0]["finds"][0], 0);
        assert_eq!(json["results"][0]["findings"][0]["delivered"], true);
        assert_eq!(json["results"][0]["findings"][0]["severity"], "high");
        assert_eq!(json["results"][0]["findings"][0]["confidence"], 0.95);
        assert_eq!(json["results"][0]["findings"][0]["dictated"], false);
        assert_eq!(
            json["gate"],
            serde_json::json!({ "min_severity": "medium", "min_confidence": 0.5 })
        );
        assert_eq!(json["results"][2]["state"], "timed_out");
        assert_eq!(json["cases"][1]["totals"]["no_bug_false"], 1);
        assert_eq!(json["totals"]["found"], 1);
        assert_eq!(json["totals"]["expected"], 2);
        assert_eq!(json["totals"]["calls_per_job"], 4.0);
        assert_eq!(json["results"][3]["out_of_time"], true);
        assert_eq!(json["results"][1]["out_of_time"], serde_json::Value::Null);
        assert_eq!(json["totals"]["out_of_time"], 1);
    }

    fn read(json: &serde_json::Value) -> Result<Report, String> {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("report.json");
        std::fs::write(&path, json.to_string()).unwrap();
        Report::read(&path).map_err(|error| error.to_string())
    }

    #[test]
    fn a_report_reads_back_as_it_was_printed() {
        let printed = report().json();

        assert_eq!(read(&printed).unwrap().json(), printed);
    }

    #[test]
    fn a_report_from_before_ids_stages_gates_and_claims_were_kept_reads_back() {
        let mut old = report().json();
        old.as_object_mut().unwrap().remove("with");
        old.as_object_mut().unwrap().remove("gate");
        let finding = old["results"][0]["findings"][0].as_object_mut().unwrap();
        for key in ["severity", "confidence", "dictated"] {
            assert!(finding.remove(key).is_some(), "{key}");
        }
        for case in old["cases"].as_array_mut().unwrap() {
            case.as_object_mut().unwrap().remove("id");
        }

        let Report { suite, results } = read(&old).unwrap();

        assert_eq!((suite.with, suite.gate), (Vec::new(), None));
        assert_eq!(suite.cases[0].id, None);
        assert_eq!(results[0].judged()[0].finding.claim, None);
        assert_eq!(results[0].found, [true]);
    }

    #[test]
    fn a_report_that_is_not_every_run_of_its_cases_once_is_refused() {
        let flaw = |edit: &dyn Fn(&mut Vec<serde_json::Value>)| {
            let mut json = report().json();
            edit(json["results"].as_array_mut().unwrap());
            read(&json).unwrap_err()
        };

        let missing = flaw(&|results| drop(results.pop()));
        let twice = flaw(&|results| results[3] = results[1].clone());
        let unknown = flaw(&|results| results[0]["case"] = "other".into());
        let uneven = flaw(&|results| results[0]["found"] = serde_json::json!([true, true]));

        assert!(missing.ends_with("run 2 of refactor\\u{001B}[2J is missing"), "{missing}");
        assert!(twice.ends_with("run 1 of refactor\\u{001B}[2J is one too many"), "{twice}");
        assert!(unknown.contains("a run of other, which is not one of its cases"), "{unknown}");
        assert!(uneven.contains("expect different numbers of defects"), "{uneven}");
    }

    #[test]
    fn a_report_of_another_version_is_refused_by_its_version() {
        let error = read(&serde_json::json!({ "v": 2, "suites": [] })).unwrap_err();

        assert!(error.ends_with("a report of version 2, where this archer-evals reads version 1"));
    }
}
