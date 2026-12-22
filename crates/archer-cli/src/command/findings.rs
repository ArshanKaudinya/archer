//! `archer findings`: lists findings in this repository.

use archer_core::actionable::{self, Scope, is_snooze_running};
use archer_core::escape;
use archer_core::finding::{self, Filter, Finding, FindingError, Gate, Severity, State};
use archer_core::git::Repo;
use archer_core::install;
use archer_core::queue::{self, RepoId};
use archer_core::store::Store;
use archer_core::time::Timestamp;
use clap::builder::{PossibleValuesParser, TypedValueParser};
use serde::Serialize;

use super::ui::fit;
use super::{current_repo, display_worktree, line_suffix, open_existing_store};
use crate::output::{Envelope, Failure, Message, Output};

/// The widest the location column gets. Longer paths are shortened in the middle.
const MAX_LOCATION_CHARS: usize = 40;

/// How far each finding is indented under its repository's header.
const GROUPED_INDENT: &str = "  ";

/// Arguments of `archer findings`.
#[derive(Debug, clap::Args)]
pub(crate) struct Args {
    #[command(flatten)]
    selection: StateSelection,

    /// List the findings of every repository, grouped by repository.
    #[arg(long)]
    all_repos: bool,

    /// List at most this many findings.
    #[arg(long, value_name = "N", value_parser = clap::value_parser!(u32).range(1..))]
    limit: Option<u32>,
}

impl Args {
    /// `archer findings` with no flags: the findings to act on in this repository.
    pub(super) fn actionable_here() -> Args {
        Args {
            selection: StateSelection { states: Vec::new(), all: false },
            all_repos: false,
            limit: None,
        }
    }
}

/// The states findings are picked in, shared with `archer export` so both pick alike.
#[derive(Debug, clap::Args)]
pub(super) struct StateSelection {
    /// Only findings in STATE; repeatable. Default: open and delivered findings, and snoozes
    /// that have ended.
    #[arg(
        long = "state",
        value_name = "STATE",
        value_parser = state_parser(),
        conflicts_with = "all"
    )]
    states: Vec<State>,

    /// Findings in every state, including resolved and snoozed ones.
    #[arg(long)]
    all: bool,
}

impl StateSelection {
    /// Whether neither `--state` nor `--all` was given.
    fn is_default(&self) -> bool {
        self.states.is_empty() && !self.all
    }
}

/// The version of [`Listing`].
const LISTING_VERSION: u32 = 2;

/// What `--json` prints: an object, so later versions can add fields.
#[derive(Serialize)]
struct Listing<'a> {
    findings: &'a [Finding],
    reviews_to_come: usize,
}

pub(crate) fn run(args: Args, out: &mut Output) -> Result<(), Failure> {
    let default_states = args.selection.is_default();
    let grouped = args.all_repos;
    let now = Timestamp::now();
    let Loaded { findings, reviews_to_come, unreviewed } = load(args, now)?;

    if out.is_json() {
        let listing = Listing { findings: &findings, reviews_to_come };
        return Ok(out.json(&Envelope::new(LISTING_VERSION, listing))?);
    }
    if let Some(repo) = unreviewed {
        return Ok(out.line(no_reviews(&repo, reviews_to_come))?);
    }
    if findings.is_empty() {
        let message = if default_states { "Nothing to act on" } else { "No findings" };
        return Ok(out.line(none_yet(message, reviews_to_come))?);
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

/// `message`, which says that there are no findings, as a sentence that also says when reviews
/// that may bring some are still to come.
pub(super) fn none_yet(message: &str, reviews_to_come: usize) -> String {
    match reviews_to_come {
        0 => format!("{message}."),
        1 => format!("{message} yet: 1 review is queued or running."),
        more => format!("{message} yet: {more} reviews are queued or running."),
    }
}

/// What is said instead of a list of findings where there are none because no review has
/// finished, which must not read as a clean repository.
pub(super) fn no_reviews(repo: &Repo, reviews_to_come: usize) -> String {
    if reviews_to_come > 0 {
        return none_yet("No review of this repository has finished", reviews_to_come);
    }
    match install::is_installed(repo) {
        Ok(false) => {
            "No reviews of this repository yet.\nRun `archer init` here so commits are reviewed."
        }
        // `archer status` says what is wrong with the installation.
        Ok(true) | Err(_) => "No reviews of this repository yet.",
    }
    .to_owned()
}

/// What the arguments select.
struct Loaded {
    findings: Vec<Finding>,
    /// How many reviews that may add to them are queued or running.
    reviews_to_come: usize,
    /// The one repository looked at, when no review of it has finished.
    unreviewed: Option<Repo>,
}

fn load(args: Args, now: Timestamp) -> Result<Loaded, Failure> {
    let Args { selection, all_repos, limit } = args;
    let only_repo = if all_repos {
        None
    } else {
        Some(current_repo()?.ok_or_else(|| {
            Message(
                "this directory is not in a git repository; cd into one, or add --all-repos to list \
                 the findings of every repository"
                    .to_owned(),
            )
        })?)
    };
    let nothing = |unreviewed| Loaded { findings: Vec::new(), reviews_to_come: 0, unreviewed };
    let Some(store) = open_existing_store()? else {
        return Ok(nothing(only_repo));
    };
    let id = match &only_repo {
        Some(repo) => match queue::find_repo(&store, repo.common_dir())? {
            Some(id) => Some(id),
            None => return Ok(nothing(only_repo)),
        },
        None => None,
    };
    // Counted before the findings are read, so that a review that finishes in between is said
    // to be still to come rather than missed.
    let scope = id.map_or(Scope::AllRepositories, Scope::Repository);
    let reviews_to_come = actionable::reviews_to_come(&store, scope)?;
    let findings = select(&store, id, selection, limit, now)?;
    let unreviewed = match id {
        Some(id) if findings.is_empty() && !queue::has_reviewed(&store, id)? => only_repo,
        _ => None,
    };
    Ok(Loaded { findings, reviews_to_come, unreviewed })
}

/// The findings of `repo`, or of every repository, in the states `selection` picks, at most
/// `limit` of them, as `archer findings` orders them.
pub(super) fn select(
    store: &Store,
    repo: Option<RepoId>,
    selection: StateSelection,
    limit: Option<u32>,
    now: Timestamp,
) -> Result<Vec<Finding>, FindingError> {
    let StateSelection { states, all } = selection;
    if all || !states.is_empty() {
        let states = if all { State::ALL.to_vec() } else { states };
        return finding::list(store, &Filter { repo, states, limit });
    }
    let scope = repo.map_or(Scope::AllRepositories, Scope::Repository);
    let mut findings = actionable::findings(store, scope, now)?;
    if let Some(limit) = limit {
        findings.truncate(usize::try_from(limit).unwrap_or(usize::MAX));
    }
    Ok(findings)
}

/// One line per finding, with the id, severity and location columns aligned.
fn table(findings: &[Finding], now: Timestamp) -> Vec<String> {
    let ids: Vec<String> = findings.iter().map(|finding| format!("#{}", finding.id)).collect();
    let locations: Vec<String> = findings.iter().map(short_location).collect();
    let id_width = ids.iter().map(|id| fit::width(id)).max().unwrap_or(0);
    let location_width = locations.iter().map(|loc| fit::width(loc)).max().unwrap_or(0);

    findings
        .iter()
        .zip(ids)
        .zip(locations)
        .map(|((finding, id), location)| {
            let severity = severity_label(finding.severity);
            let title = escape::for_display(&finding.title);
            let state = match finding.state {
                State::Open => None,
                State::Snoozed if !is_snooze_running(finding, now) => Some("snooze ended"),
                other => Some(other.as_str()),
            };
            let gate = match finding.gate {
                Gate::Deliver => None,
                Gate::Report => Some("report only"),
            };
            let marks: Vec<&str> = [state, gate].into_iter().flatten().collect();
            let marks =
                if marks.is_empty() { String::new() } else { format!(" ({})", marks.join(", ")) };
            let id = fit::padded(&id, id_width);
            let location = fit::padded(&location, location_width);
            format!("{id}  {severity:<4}  {location}  {title}{marks}")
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

pub(super) fn severity_label(severity: Severity) -> &'static str {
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
    use archer_core::finding::Severity;
    use archer_core::time::Timestamp;

    use super::{shorten_middle, table};
    use crate::command::ui::fixture::Fixture;

    #[test]
    fn a_wide_character_in_a_path_keeps_the_titles_in_line() {
        let fixture = Fixture::with(&[
            (Severity::High, "通知/a.py", "Off by one"),
            (Severity::Low, "b.py", "Typo"),
        ]);

        assert_eq!(
            table(&fixture.findings(), Timestamp::now()),
            ["#1  high  通知/a.py:88  Off by one", "#2  low   b.py:88       Typo"]
        );
    }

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
