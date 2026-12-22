//! `archer show`: one finding in full.

use std::fmt;

use archer_core::actionable::is_snooze_running;
use archer_core::escape;
use archer_core::finding::{self, Finding, FindingId, Gate, Severity, State, VerdictGiven};
use archer_core::time::Timestamp;
use serde::Serialize;

use super::snippet::{self, CodeLine, Snippet};
use super::{display_worktree, location, no_such_finding, open_existing_store, parse_id};
use crate::output::{Envelope, Failure, Output};

const EVIDENCE_INDENT: &str = "    ";
const TAB_AS_SPACES: &str = "    ";
const DIGEST_PREFIX: &str = "@sha256:";
const SHORT_DIGEST_CHARS: usize = 12;

/// The version of what `--json` prints: the finding's own object.
const SHOWN_VERSION: u32 = 1;

/// Arguments of `archer show`.
#[derive(Debug, Clone, Copy, clap::Args)]
pub(crate) struct Args {
    /// The finding's number: 43 (or '#43').
    #[arg(value_parser = parse_id)]
    id: FindingId,
}

pub(crate) fn run(args: Args, out: &mut Output) -> Result<(), Failure> {
    let id = args.id;
    let Some(store) = open_existing_store()? else { return Err(no_such_finding(id)) };
    let finding = finding::get(&store, id)?.ok_or_else(|| no_such_finding(id))?;
    let last_verdict = finding::last_verdict(&store, id)?;

    if out.is_json() {
        let shown = Json { finding: &finding, last_verdict };
        return Ok(out.json(&Envelope::new(SHOWN_VERSION, &shown))?);
    }
    for line in describe(&finding, snippet::read(&store, &finding).as_ref(), Timestamp::now()) {
        out.line(line)?;
    }
    if let Some(VerdictGiven { verdict, actor, reason, .. }) = last_verdict {
        let mut reason = display_lines(&reason);
        let first = reason.next().unwrap_or_default();
        out.line(format_args!("Marked {verdict} by {actor}: {first}"))?;
        for line in reason {
            out.line(line)?;
        }
    }
    Ok(())
}

/// What `--json` prints.
#[derive(Serialize)]
struct Json<'a> {
    #[serde(flatten)]
    finding: &'a Finding,
    last_verdict: Option<VerdictGiven>,
}

/// One line of a finding in full, by what it says, so that a screen can draw each its way.
pub(super) enum Shown {
    /// The severity, number and title.
    Title { severity: Severity, rest: String },
    /// The file and lines it is about.
    Place(String),
    /// Its explanation, and the blank lines between the parts.
    Body(String),
    Code {
        /// The line's number and what sets it apart from the code.
        gutter: String,
        code: String,
        /// Whether the finding is about this line, rather than one around it.
        of_finding: bool,
    },
    /// Its state, and where it came from.
    About(String),
}

impl fmt::Display for Shown {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Shown::Title { severity, rest } => write!(f, "{severity}{rest}"),
            Shown::Place(text) | Shown::Body(text) | Shown::About(text) => f.write_str(text),
            Shown::Code { gutter, code, .. } => f.write_str(format!("{gutter}{code}").trim_end()),
        }
    }
}

/// What `archer show` prints of `finding` at `now`, one line at a time: what is wrong, where
/// and why, then the code, from `snippet` or else the finding's evidence, and last its state
/// and where it came from.
pub(super) fn describe(finding: &Finding, snippet: Option<&Snippet>, now: Timestamp) -> Vec<Shown> {
    let title = escape::for_display(&finding.title);
    let mut lines = vec![
        Shown::Title { severity: finding.severity, rest: format!("  #{}  {title}", finding.id) },
        Shown::Place(location(finding)),
        Shown::Body(String::new()),
    ];
    lines.extend(display_lines(&finding.body).map(Shown::Body));
    lines.push(Shown::Body(String::new()));
    if let Some(snippet) = snippet {
        lines.extend(numbered(snippet));
    } else {
        lines.push(Shown::Body("Evidence:".to_owned()));
        lines.extend(display_lines(&finding.evidence).map(|code| Shown::Code {
            gutter: EVIDENCE_INDENT.to_owned(),
            code,
            of_finding: true,
        }));
    }
    lines.push(Shown::Body(String::new()));
    lines.extend(about(finding, now).into_iter().map(Shown::About));
    lines
}

/// The lines of `snippet` after their numbers, the finding's own marked with `>`.
fn numbered(snippet: &Snippet) -> impl Iterator<Item = Shown> {
    let digits = snippet.lines.last().map_or(0, |line| line.number.to_string().len());
    snippet.lines.iter().map(move |CodeLine { number, text, of_finding }| Shown::Code {
        gutter: format!("{} {number:>digits$} │ ", if *of_finding { '>' } else { ' ' }),
        code: text.clone(),
        of_finding: *of_finding,
    })
}

fn about(finding: &Finding, now: Timestamp) -> Vec<String> {
    let gate = match finding.gate {
        Gate::Deliver => "",
        Gate::Report => ", report only",
    };
    let mut lines = vec![format!(
        "State {}, confidence {:.2}, category {}{gate}",
        finding.state, finding.confidence, finding.category
    )];
    if finding.dictated {
        lines.push(
            "Not pushed to agents, because text a review read dictated its wording".to_owned(),
        );
    }
    if let (State::Snoozed, Some(until)) = (finding.state, finding.snoozed_until) {
        let verb = if is_snooze_running(finding, now) { "Snoozed until" } else { "Snooze ended" };
        lines.push(format!("{verb} {}", utc(until)));
    }
    let commit = finding.commit.as_ref().map_or_else(
        || "uncommitted changes".to_owned(),
        |commit| format!("commit {}", commit.short()),
    );
    lines.push(format!("Repository {}, {commit}", display_worktree(&finding.worktree)));
    lines.push(format!("Model {}", short_model(&finding.model)));
    lines
}

/// `model` escaped, with its digest cut to the length `ollama list` shows.
fn short_model(model: &str) -> String {
    let (name, digest) = model.rsplit_once(DIGEST_PREFIX).unwrap_or((model, ""));
    if digest.is_empty() {
        return escape::for_display(model).into_owned();
    }
    let digest: String = digest.chars().take(SHORT_DIGEST_CHARS).collect();
    format!("{}@{}", escape::for_display(name), escape::for_display(&digest))
}

/// Each line of multi-line text from a model, escaped on its own so the line breaks stay.
fn display_lines(text: &str) -> impl Iterator<Item = String> {
    text.lines().map(|line| escape::for_display(&line.replace('\t', TAB_AS_SPACES)).into_owned())
}

/// `at` as `YYYY-MM-DD HH:MM UTC`.
fn utc(at: Timestamp) -> String {
    const MS_PER_MINUTE: i64 = 60 * 1000;
    const MINUTES_PER_DAY: i64 = 24 * 60;
    let minute_of_day = at.as_millis().div_euclid(MS_PER_MINUTE).rem_euclid(MINUTES_PER_DAY);
    format!("{} {:02}:{:02} UTC", at.utc_date(), minute_of_day / 60, minute_of_day % 60)
}

#[cfg(test)]
mod tests {
    use archer_core::time::Timestamp;

    use super::{display_lines, short_model, utc};

    #[test]
    fn line_breaks_are_kept_and_control_characters_escaped() {
        let lines: Vec<String> =
            display_lines("first\r\n\tsecond \u{1b}[2J\nthird\rfourth").collect();

        assert_eq!(lines, ["first", "    second \\u{001B}[2J", "third\\rfourth"]);
    }

    #[test]
    fn a_model_s_digest_is_cut_short_and_a_model_without_one_is_kept() {
        let digest = "0a8c266910232fd3291e71e5ba1e058cc5af9d411192cf88b6d30e92b6e73163";

        assert_eq!(
            short_model(&format!("qwen2.5-coder:14b@sha256:{digest}")),
            "qwen2.5-coder:14b@0a8c26691023"
        );
        assert_eq!(short_model("qwen\u{1b}[2J"), "qwen\\u{001B}[2J");
    }

    #[test]
    fn times_are_written_in_utc() {
        let at = |seconds: i64| utc(Timestamp::from_millis(seconds * 1000));

        assert_eq!(at(0), "1970-01-01 00:00 UTC");
        assert_eq!(at(1_765_532_461), "2025-12-12 09:41 UTC");
        assert_eq!(at(951_782_400), "2000-02-29 00:00 UTC");
        assert_eq!(at(-86_400), "1969-12-31 00:00 UTC");
    }
}
