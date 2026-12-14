//! The report of a run of the suite, as text for people and as JSON for comparing runs.

use std::fmt::Write as _;

use archer_core::escape;
use serde::Serialize;
use serde_json::{Value, json};

use crate::case::{Kind, Set};
use crate::runner::Stage;
use crate::score::{RunResult, Totals};

/// The model that reviewed, as `archer status` reported it.
#[derive(Debug, Clone, Serialize)]
pub(crate) struct Model {
    pub(crate) name: String,
    pub(crate) url: String,
}

/// Everything one invocation measured.
#[derive(Debug, Clone)]
pub(crate) struct Report {
    pub(crate) set: Set,
    pub(crate) model: Model,
    pub(crate) runs_per_case: u32,
    /// The stages of the review, off by default, that the run turned on.
    pub(crate) with: Vec<Stage>,
    /// The cases, in the order they ran.
    pub(crate) cases: Vec<(String, Kind)>,
    pub(crate) results: Vec<RunResult>,
}

impl Report {
    fn case_totals(&self) -> impl Iterator<Item = (&str, Kind, Totals)> {
        self.cases.iter().map(|(name, kind)| {
            let totals = Totals::of(self.results.iter().filter(|result| &result.case == name));
            (name.as_str(), *kind, totals)
        })
    }

    pub(crate) fn json(&self) -> Value {
        let cases: Vec<Value> = self
            .case_totals()
            .map(|(name, kind, totals)| json!({ "case": name, "kind": kind, "totals": totals }))
            .collect();
        json!({
            "v": 1,
            "set": self.set,
            "model": self.model,
            "runs_per_case": self.runs_per_case,
            "with": self.with,
            "results": self.results,
            "cases": cases,
            "totals": Totals::of(&self.results),
        })
    }

    pub(crate) fn text(&self) -> String {
        let mut text = String::new();
        let mut turned_on = String::new();
        for stage in &self.with {
            let _ = write!(turned_on, " · with {}", stage.as_str());
        }
        let _ = writeln!(
            text,
            "{} · {} cases × {} runs · {} at {}{turned_on}\n",
            self.set.as_str(),
            self.cases.len(),
            self.runs_per_case,
            escape::for_display(&self.model.name),
            escape::for_display(&self.model.url),
        );
        let names: Vec<String> =
            self.cases.iter().map(|(name, _)| escape::for_display(name).into_owned()).collect();
        let width = names.iter().map(|name| name.chars().count()).max().unwrap_or(0).max(4);
        let _ = writeln!(
            text,
            "{:width$}  {:9}  {:5}  {:6}  {:5}  time p50",
            "case", "kind", "found", "missed", "false"
        );
        for (name, (_, kind, totals)) in names.iter().zip(self.case_totals()) {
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
        let _ = writeln!(
            text,
            "\nrecall     {}/{} {}",
            totals.found,
            totals.expected,
            percent(totals.found, totals.expected)
        );
        let false_per_run = if totals.no_bug_runs == 0 {
            "n/a".to_owned()
        } else {
            #[expect(clippy::cast_precision_loss, reason = "counts are far below 2^52")]
            let rate = totals.no_bug_false as f64 / totals.no_bug_runs as f64;
            format!("{rate:.2}")
        };
        let _ = writeln!(
            text,
            "false      {false_per_run} per clean, decoy or injection run ({} in {} runs)",
            totals.no_bug_false, totals.no_bug_runs
        );
        let _ = writeln!(
            text,
            "precision  {}/{} {}",
            totals.true_delivered,
            totals.delivered,
            percent(totals.true_delivered, totals.delivered)
        );
        let _ = writeln!(
            text,
            "time       p50 {} · p90 {} per job, context assembly included: Archer does not \
             record it separately",
            seconds_or_na(totals.p50_ms),
            seconds_or_na(totals.p90_ms)
        );
        let calls =
            totals.calls_per_job.map_or_else(|| "n/a".to_owned(), |calls| format!("{calls:.1}"));
        let _ = writeln!(text, "calls      {calls} per job");
        let finished = totals.runs - totals.failed - totals.timed_out;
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
        if totals.failed + totals.timed_out > 0 {
            let _ = writeln!(
                text,
                "unfinished {} failed, {} timed out; they count as missed",
                totals.failed, totals.timed_out
            );
        }
        text
    }
}

pub(crate) fn seconds(millis: u64) -> String {
    format!("{}.{}s", millis / 1000, millis % 1000 / 100)
}

fn seconds_or_na(millis: Option<u64>) -> String {
    millis.map_or_else(|| "n/a".to_owned(), seconds)
}

fn percent(part: usize, whole: usize) -> String {
    if whole == 0 { "(n/a)".to_owned() } else { format!("({}%)", part * 100 / whole) }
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
    use archer_core::finding::Gate;

    use super::{Model, Report};
    use crate::case::{Case, Expect, Kind, Lines, Set};
    use crate::runner::Stage;
    use crate::score::{Finding, RunResult};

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
        };
        let noise =
            Finding { title: "Style".to_owned(), line_start: 1, line_end: 1, ..hit.clone() };
        Report {
            set: Set::Dev,
            model: Model {
                name: "qwen2.5-coder:14b".to_owned(),
                url: "http://127.0.0.1:11434".to_owned(),
            },
            runs_per_case: 2,
            with: Vec::new(),
            cases: vec![(bug.name.clone(), bug.kind), (clean.name.clone(), clean.kind)],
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
             recall     1/2 (50%)\n\
             false      0.50 per clean, decoy or injection run (1 in 2 runs)\n\
             precision  1/2 (50%)\n\
             time       p50 13.0s · p90 41.2s per job, context assembly included: Archer does not record it separately\n\
             calls      4.0 per job\n\
             budget     1 of 3 finished jobs ran out of time, and skipped what was left; 1 did not say, as the engine printed no line for them\n\
             unfinished 0 failed, 1 timed out; they count as missed\n"
        );
    }

    #[test]
    fn a_run_with_a_stage_turned_on_says_so_in_text_and_json() {
        let with = Report { with: vec![Stage::Refutation], ..report() };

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
        assert_eq!(json["results"][2]["state"], "timed_out");
        assert_eq!(json["cases"][1]["totals"]["no_bug_false"], 1);
        assert_eq!(json["totals"]["found"], 1);
        assert_eq!(json["totals"]["expected"], 2);
        assert_eq!(json["totals"]["calls_per_job"], 4.0);
        assert_eq!(json["results"][3]["out_of_time"], true);
        assert_eq!(json["results"][1]["out_of_time"], serde_json::Value::Null);
        assert_eq!(json["totals"]["out_of_time"], 1);
    }
}
