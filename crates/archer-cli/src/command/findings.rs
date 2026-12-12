//! `archer findings`: lists findings in this repository.

use std::env;

use archer_core::escape;
use archer_core::finding::{self, Filter, Finding, Severity, State};
use archer_core::git::{GitError, Repo};
use archer_core::queue::{self, RepoId};
use archer_core::time::Timestamp;
use clap::builder::{PossibleValuesParser, TypedValueParser};
use serde::Serialize;

use super::{display_worktree, line_suffix, open_existing_store};
use crate::output::{Failure, Message, Output};

/// The states a finding can still be acted on in. A snoozed one counts only once its
/// snooze has ended.
const ACTIONABLE: [State; 3] = [State::Open, State::Delivered, State::Snoozed];

/// The widest the location column gets. Longer paths are shortened in the middle.
const MAX_LOCATION_CHARS: usize = 40;

/// How far each finding is indented under its repository's header.
const GROUPED_INDENT: &str = "  ";

/// Arguments of `archer findings`.
#[derive(Debug, clap::Args)]
pub(crate) struct Args {
    /// Only findings in STATE; repeatable. Default: open and delivered findings, and snoozes
    /// that have ended.
    #[arg(
        long = "state",
        value_name = "STATE",
        value_parser = state_parser(),
        conflicts_with = "all"
    )]
    states: Vec<State>,

    /// List findings in every state, including resolved and snoozed ones.
    #[arg(long)]
    all: bool,

    /// List the findings of every repository, grouped by repository.
    #[arg(long)]
    all_repos: bool,

    /// List at most this many findings.
    #[arg(long, value_name = "N", value_parser = clap::value_parser!(u32).range(1..))]
    limit: Option<u32>,
}

/// What `--json` prints: a versioned object, so later versions can add fields.
#[derive(Serialize)]
struct Listing<'a> {
    v: u32,
    findings: &'a [Finding],
}

pub(crate) fn run(args: Args, out: &mut Output) -> Result<(), Failure> {
    let default_states = args.states.is_empty() && !args.all;
    let grouped = args.all_repos;
    let now = Timestamp::now();
    let findings = load(args, now)?;

    if out.is_json() {
        return Ok(out.json(&Listing { v: 1, findings: &findings })?);
    }
    if findings.is_empty() {
        let message = if default_states { "No open findings." } else { "No findings." };
        return Ok(out.line(message)?);
    }
    let rows = table(&findings, now);
    if !grouped {
        for row in rows {
            out.line(row)?;
        }
        return Ok(());
    }
    for (i, (header, rows)) in by_repository(&findings, rows).into_iter().enumerate() {
        if i > 0 {
            out.line("")?;
        }
        out.line(header)?;
        for row in rows {
            out.line(format!("{GROUPED_INDENT}{row}"))?;
        }
    }
    Ok(())
}

fn load(args: Args, now: Timestamp) -> Result<Vec<Finding>, Failure> {
    let Args { states, all, all_repos, limit } = args;
    let only_repo = if all_repos { None } else { Some(current_repo()?) };
    let Some(store) = open_existing_store()? else {
        return Ok(Vec::new());
    };
    let repo = match only_repo {
        None => None,
        Some(repo) => {
            let Some(id) = queue::find_repo(&store, repo.common_dir())? else {
                return Ok(Vec::new());
            };
            Some(id)
        }
    };
    if all || !states.is_empty() {
        let states = if all { State::ALL.to_vec() } else { states };
        return Ok(finding::list(&store, &Filter { repo, states, limit })?);
    }
    // A snooze that is still running hides its finding, and the store cannot filter on
    // that, so the limit is applied after filtering.
    let filter = Filter { repo, states: ACTIONABLE.to_vec(), limit: None };
    let mut findings = finding::list(&store, &filter)?;
    findings.retain(|finding| !is_snooze_running(finding, now));
    if let Some(limit) = limit {
        findings.truncate(usize::try_from(limit).unwrap_or(usize::MAX));
    }
    Ok(findings)
}

fn is_snooze_running(finding: &Finding, now: Timestamp) -> bool {
    finding.state == State::Snoozed && finding.snoozed_until.is_some_and(|until| until > now)
}

fn current_repo() -> Result<Repo, Failure> {
    let cwd = env::current_dir().map_err(|error| {
        Message(format!("could not read the current directory ({error}); cd into a repository"))
    })?;
    Repo::discover(&cwd).map_err(|error| match error {
        GitError::NotARepository { .. } => Box::new(Message(format!(
            "{error}, or add --all-repos to list the findings of every repository"
        ))) as Failure,
        other => Box::new(other),
    })
}

/// One line per finding, with the id, severity and location columns aligned.
fn table(findings: &[Finding], now: Timestamp) -> Vec<String> {
    let ids: Vec<String> = findings.iter().map(|finding| format!("#{}", finding.id)).collect();
    let locations: Vec<String> = findings.iter().map(short_location).collect();
    let id_width = ids.iter().map(|id| id.chars().count()).max().unwrap_or(0);
    let location_width = locations.iter().map(|loc| loc.chars().count()).max().unwrap_or(0);

    findings
        .iter()
        .zip(ids)
        .zip(locations)
        .map(|((finding, id), location)| {
            let severity = severity_label(finding.severity);
            let title = escape::for_display(&finding.title);
            let state = match finding.state {
                State::Open => String::new(),
                State::Snoozed if !is_snooze_running(finding, now) => " (snooze ended)".to_owned(),
                other => format!(" ({other})"),
            };
            format!("{id:<id_width$}  {severity:<4}  {location:<location_width$}  {title}{state}")
        })
        .collect()
}

/// The rows under one header per repository, in the order the repositories first appear.
fn by_repository(findings: &[Finding], rows: Vec<String>) -> Vec<(String, Vec<String>)> {
    let mut groups: Vec<(RepoId, String, Vec<String>)> = Vec::new();
    for (finding, row) in findings.iter().zip(rows) {
        match groups.iter_mut().find(|(repo, _, _)| *repo == finding.repo) {
            Some((_, _, rows)) => rows.push(row),
            None => groups.push((finding.repo, display_worktree(&finding.worktree), vec![row])),
        }
    }
    groups.into_iter().map(|(_, header, rows)| (header, rows)).collect()
}

fn severity_label(severity: Severity) -> &'static str {
    match severity {
        Severity::Critical => "crit",
        Severity::High => "high",
        Severity::Medium => "med",
        Severity::Low => "low",
    }
}

/// The location in at most [`MAX_LOCATION_CHARS`] characters.
fn short_location(finding: &Finding) -> String {
    let lines = line_suffix(finding);
    let room = MAX_LOCATION_CHARS.saturating_sub(lines.chars().count()).max(2);
    format!("{}{lines}", shorten_middle(&escape::for_display(&finding.path), room))
}

/// `path` in at most `max_chars` characters, with its middle replaced by `…`. The file name
/// is kept whole when it fits.
fn shorten_middle(path: &str, max_chars: usize) -> String {
    let chars: Vec<char> = path.chars().collect();
    if chars.len() <= max_chars {
        return path.to_owned();
    }
    let kept = max_chars.saturating_sub(1);
    let file_name = path.rfind('/').map_or(chars.len(), |slash| path[slash..].chars().count());
    let tail = if file_name <= kept { file_name } else { kept - kept / 2 };
    let head = kept - tail;
    let head: String = chars[..head].iter().collect();
    let tail: String = chars[chars.len() - tail..].iter().collect();
    format!("{head}…{tail}")
}

fn state_parser() -> impl TypedValueParser<Value = State> {
    PossibleValuesParser::new(State::ALL.map(State::as_str)).try_map(|text| text.parse::<State>())
}

#[cfg(test)]
mod tests {
    use super::shorten_middle;

    #[test]
    fn a_path_that_fits_is_unchanged() {
        assert_eq!(shorten_middle("src/main.rs", 11), "src/main.rs");
    }

    #[test]
    fn a_long_path_loses_its_middle_and_keeps_its_file_name() {
        let short = shorten_middle("services/billing/internal/refunds/handler.rs", 30);

        assert_eq!(short, "services/billing/i…/handler.rs");
        assert_eq!(short.chars().count(), 30);
    }

    #[test]
    fn a_file_name_too_long_to_keep_is_cut_in_its_middle() {
        let short = shorten_middle("src/an_extremely_long_generated_file_name.rs", 15);

        assert_eq!(short, "src/an_…name.rs");
        assert_eq!(short.chars().count(), 15);
    }
}
