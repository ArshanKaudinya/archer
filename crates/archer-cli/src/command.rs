//! One module per command. Each has an `Args` struct and a `run` function.

pub(crate) mod context;
pub(crate) mod engine;
pub(crate) mod export;
pub(crate) mod findings;
pub(crate) mod hook;
pub(crate) mod init;
pub(crate) mod lsp;
pub(crate) mod mcp;
pub(crate) mod notify;
pub(crate) mod resolve;
pub(crate) mod review;
pub(crate) mod show;
pub(crate) mod snooze;
pub(crate) mod status;
pub(crate) mod trust;
pub(crate) mod uninstall;

use std::env;
use std::error::Error;
use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

use archer_core::context::analyzers::Analyzer;
use archer_core::escape;
use archer_core::finding::{Finding, FindingError, FindingId, InvalidFindingId, State};
use archer_core::git::{GitError, Repo};
use archer_core::paths::Paths;
use archer_core::queue;
use archer_core::store::{Store, StoreError};
use archer_core::time::Timestamp;
use archer_core::trust::Trust;

use crate::output::{self, Failure, Message};

const PRIVATE_FILE_MODE: u32 = 0o600;

/// Commits are shown by their first 7 characters, as the engine's activity lines show them.
const SHORT_COMMIT_LEN: usize = 7;

/// The states a finding can still be acted on in. A snoozed one counts only once its
/// snooze has ended.
const ACTIONABLE: [State; 3] = [State::Open, State::Delivered, State::Snoozed];

/// Reads a finding id as the user writes it: `43`, or `#43` quoted for the shell.
fn parse_id(text: &str) -> Result<FindingId, InvalidFindingId> {
    text.strip_prefix('#').unwrap_or(text).parse()
}

/// The repository the current directory is in, if it is in one.
fn current_repo() -> Result<Option<Repo>, Failure> {
    let cwd = env::current_dir()
        .map_err(|error| Message(format!("could not read the current directory: {error}")))?;
    match Repo::discover(&cwd) {
        Ok(repo) => Ok(Some(repo)),
        Err(GitError::NotARepository { .. }) => Ok(None),
        Err(error) => Err(error.into()),
    }
}

/// Whether `finding` is snoozed and its snooze has not ended at `now`.
fn is_snooze_running(finding: &Finding, now: Timestamp) -> bool {
    finding.state == State::Snoozed && finding.snoozed_until.is_some_and(|until| until > now)
}

/// The database, or `None` if it does not exist yet. A command that only reads or changes
/// findings has nothing to do without one, so it must not create it.
fn open_existing_store() -> Result<Option<Store>, Failure> {
    Ok(open_existing(&Paths::from_env()?.database())?)
}

/// The database at `database`, or `None` if it does not exist yet.
fn open_existing(database: &Path) -> Result<Option<Store>, StoreError> {
    // When existence cannot be checked, opening reports why.
    if let Ok(false) = database.try_exists() {
        return Ok(None);
    }
    Store::open(database).map(Some)
}

/// Whether `repo`'s worktree may run its repository's own tools.
fn trust_of(store: &Store, repo: &Repo) -> Result<Trust, Failure> {
    match queue::find_repo(store, repo.common_dir())? {
        Some(id) => Ok(archer_core::trust::check(store, id, repo)?),
        None => Ok(Trust::NotTrusted),
    }
}

/// The analyzers that run code from the repository, and so run only where it is trusted.
fn repository_code_analyzers() -> impl Iterator<Item = Analyzer> {
    Analyzer::ALL.into_iter().filter(|analyzer| analyzer.runs_repository_code())
}

/// Appends one line about `failure` to the log, for commands run by hooks, which have no
/// one to tell. If even that fails, the failure is dropped: there is nowhere else to put it.
fn log_failure(paths: &Paths, command: &str, args: &[String], failure: &dyn Error) {
    let line = format!(
        "{} archer {command} {}: {}\n",
        Timestamp::now().as_millis(),
        escape::for_display(&args.join(" ")),
        output::one_line(failure)
    );
    let _ = append_to_log(paths, &line);
}

fn append_to_log(paths: &Paths, line: &str) -> io::Result<()> {
    paths.create_state_dir().map_err(io::Error::other)?;
    OpenOptions::new()
        .append(true)
        .create(true)
        .mode(PRIVATE_FILE_MODE)
        .open(paths.log())?
        .write_all(line.as_bytes())
}

fn no_such_finding(id: FindingId) -> Failure {
    Box::new(Message(format!("there is no finding #{id}")))
}

/// `error` in the user's words: the finding as `#N`, and what the lifecycle allows.
fn finding_failure(error: FindingError) -> Failure {
    let message = match error {
        FindingError::NotFound(id) => format!("there is no finding #{id}"),
        FindingError::IllegalTransition {
            id, from: from @ (State::Fixed | State::Stale), ..
        } => {
            format!("#{id} is {from}, which is final.")
        }
        FindingError::IllegalTransition { id, from, to } => match to {
            State::Accepted => format!(
                "#{id} is {from}; only open, delivered, snoozed or rejected findings can be \
                 accepted."
            ),
            State::Rejected => format!(
                "#{id} is {from}; only open, delivered, snoozed or accepted findings can be \
                 rejected."
            ),
            State::Fixed => format!(
                "#{id} is {from}; only open, delivered, snoozed or accepted findings can be \
                 marked fixed."
            ),
            State::Snoozed => {
                format!("#{id} is {from}; only open, delivered or snoozed findings can be snoozed.")
            }
            State::Open | State::Delivered | State::Stale => {
                format!("#{id} is {from} and cannot become {to}.")
            }
        },
        FindingError::OnlyUserMayOverride { id } => {
            format!("#{id} is rejected, and only you can accept it again.")
        }
        other => return Box::new(other),
    };
    Box::new(Message(message))
}

/// `path:line`, or `path:start-end` for a range, with the path escaped.
fn location(finding: &Finding) -> String {
    format!("{}{}", escape::for_display(&finding.path), line_suffix(finding))
}

/// `:line`, or `:start-end` for a range.
fn line_suffix(finding: &Finding) -> String {
    if finding.line_start == finding.line_end {
        format!(":{}", finding.line_start)
    } else {
        format!(":{}-{}", finding.line_start, finding.line_end)
    }
}

fn short_commit(commit: &str) -> &str {
    commit.get(..SHORT_COMMIT_LEN).unwrap_or(commit)
}

/// A worktree path for people to read: escaped, with the home directory written as `~`.
fn display_worktree(worktree: &Path) -> String {
    let home = env::var_os("HOME")
        .map(PathBuf::from)
        .filter(|home| home.is_absolute())
        .map(|home| fs::canonicalize(&home).unwrap_or(home));
    let shown = match home.as_deref().and_then(|home| worktree.strip_prefix(home).ok()) {
        Some(rest) if rest.as_os_str().is_empty() => PathBuf::from("~"),
        Some(rest) => Path::new("~").join(rest),
        None => worktree.to_path_buf(),
    };
    escape::for_display(&shown.to_string_lossy()).into_owned()
}

/// The day `at` falls on in UTC, as `YYYY-MM-DD`.
fn utc_day(at: Timestamp) -> String {
    const MS_PER_DAY: i64 = 24 * 60 * 60 * 1000;
    let (year, month, day) = civil_date(at.as_millis().div_euclid(MS_PER_DAY));
    format!("{year:04}-{month:02}-{day:02}")
}

/// The proleptic Gregorian date `days` days after 1970-01-01, by Howard Hinnant's
/// `civil_from_days`.
fn civil_date(days: i64) -> (i64, i64, i64) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let day_of_era = z - era * 146_097;
    let year_of_era =
        (day_of_era - day_of_era / 1460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let month_from_march = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * month_from_march + 2) / 5 + 1;
    let month = if month_from_march < 10 { month_from_march + 3 } else { month_from_march - 9 };
    let year = year_of_era + era * 400 + i64::from(month <= 2);
    (year, month, day)
}

#[cfg(test)]
mod tests {
    use archer_core::time::Timestamp;

    use super::{parse_id, utc_day};

    #[test]
    fn an_id_may_be_written_with_or_without_a_hash() {
        assert_eq!(parse_id("43").unwrap(), parse_id("#43").unwrap());
    }

    #[test]
    fn an_id_that_is_not_a_number_is_refused() {
        for text in ["", "#", "##43", "43#", "x43", "#-1", "0"] {
            assert!(parse_id(text).is_err(), "{text:?} was accepted");
        }
    }

    #[test]
    fn a_day_is_written_in_utc() {
        let day = |millis: i64| utc_day(Timestamp::from_millis(millis));

        assert_eq!(day(0), "1970-01-01");
        assert_eq!(day(1_765_583_999_999), "2025-12-12");
        assert_eq!(day(1_765_584_000_000), "2025-12-13");
        assert_eq!(day(-1), "1969-12-31");
    }
}
