//! `archer show`: one finding in full.

use archer_core::actionable::is_snooze_running;
use archer_core::escape;
use archer_core::finding::{self, Finding, FindingId, Gate, State};
use archer_core::time::Timestamp;
use serde::Serialize;

use super::{
    civil_date, display_worktree, location, no_such_finding, open_existing_store, parse_id,
    short_commit,
};
use crate::output::{Failure, Output};

const EVIDENCE_INDENT: &str = "    ";
const TAB_AS_SPACES: &str = "    ";

/// What `--json` prints: the finding's own object, with the version.
#[derive(Serialize)]
struct Shown<'a> {
    v: u32,
    #[serde(flatten)]
    finding: &'a Finding,
}

/// Arguments of `archer show`.
#[derive(Debug, Clone, Copy, clap::Args)]
pub(crate) struct Args {
    /// The finding's number: 43 (or '#43').
    #[arg(value_parser = parse_id)]
    id: FindingId,
}

pub(crate) fn run(args: Args, out: &mut Output) -> Result<(), Failure> {
    let id = args.id;
    let found = match open_existing_store()? {
        None => None,
        Some(store) => finding::get(&store, id)?,
    };
    let finding = found.ok_or_else(|| no_such_finding(id))?;

    if out.is_json() {
        return Ok(out.json(&Shown { v: 1, finding: &finding })?);
    }
    for line in describe(&finding, Timestamp::now()) {
        out.line(line)?;
    }
    Ok(())
}

fn describe(finding: &Finding, now: Timestamp) -> Vec<String> {
    let commit = finding.commit.as_ref().map_or_else(
        || "Uncommitted changes".to_owned(),
        |commit| format!("Commit {}", short_commit(commit.as_str())),
    );
    let mut lines = vec![
        format!("#{} {}", finding.id, escape::for_display(&finding.title)),
        location(finding),
        format!("Repository {}", display_worktree(&finding.worktree)),
        format!(
            "Severity {}, confidence {:.2}, category {}, state {}{}",
            finding.severity,
            finding.confidence,
            finding.category,
            finding.state,
            match finding.gate {
                Gate::Deliver => "",
                Gate::Report => ", report only",
            }
        ),
    ];
    if finding.dictated {
        lines
            .push("Not pushed to agents, because text a review read dictated its title".to_owned());
    }
    if let (State::Snoozed, Some(until)) = (finding.state, finding.snoozed_until) {
        let verb = if is_snooze_running(finding, now) { "Snoozed until" } else { "Snooze ended" };
        lines.push(format!("{verb} {}", utc(until)));
    }
    lines.push(format!("{commit}, model {}", escape::for_display(&finding.model)));
    lines.push(String::new());
    lines.extend(display_lines(&finding.body));
    lines.push(String::new());
    lines.push("Evidence:".to_owned());
    lines.extend(display_lines(&finding.evidence).map(|line| format!("{EVIDENCE_INDENT}{line}")));
    lines
}

/// Each line of multi-line text from a model, escaped on its own so the line breaks stay.
fn display_lines(text: &str) -> impl Iterator<Item = String> {
    text.lines().map(|line| escape::for_display(&line.replace('\t', TAB_AS_SPACES)).into_owned())
}

/// `at` as `YYYY-MM-DD HH:MM UTC`.
fn utc(at: Timestamp) -> String {
    const MS_PER_MINUTE: i64 = 60 * 1000;
    const MINUTES_PER_DAY: i64 = 24 * 60;
    let minutes = at.as_millis().div_euclid(MS_PER_MINUTE);
    let (days, minute_of_day) =
        (minutes.div_euclid(MINUTES_PER_DAY), minutes.rem_euclid(MINUTES_PER_DAY));
    let (year, month, day) = civil_date(days);
    format!("{year:04}-{month:02}-{day:02} {:02}:{:02} UTC", minute_of_day / 60, minute_of_day % 60)
}

#[cfg(test)]
mod tests {
    use archer_core::time::Timestamp;

    use super::{display_lines, utc};

    #[test]
    fn line_breaks_are_kept_and_control_characters_escaped() {
        let lines: Vec<String> =
            display_lines("first\r\n\tsecond \u{1b}[2J\nthird\rfourth").collect();

        assert_eq!(lines, ["first", "    second \\u{001B}[2J", "third\\rfourth"]);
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
