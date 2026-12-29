//! One module per command. Each has a `run` function, and an `Args` struct when it takes
//! arguments.

pub(crate) mod context;
pub(crate) mod engine;
pub(crate) mod export;
pub(crate) mod findings;
pub(crate) mod gaps;
pub(crate) mod hook;
pub(crate) mod init;
pub(crate) mod live;
pub(crate) mod lsp;
pub(crate) mod mcp;
pub(crate) mod notify;
pub(crate) mod resolve;
pub(crate) mod review;
pub(crate) mod reviewer;
pub(crate) mod show;
pub(crate) mod snippet;
pub(crate) mod snooze;
pub(crate) mod status;
pub(crate) mod trust;
pub(crate) mod ui;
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
use clap::builder::{OsStringValueParser, TypedValueParser};

use crate::output::{Failure, Message};

const PRIVATE_FILE_MODE: u32 = 0o600;

/// Reads a finding id as the user writes it: `43`, or `#43` quoted for the shell.
fn parse_id(text: &str) -> Result<FindingId, InvalidFindingId> {
    text.strip_prefix('#').unwrap_or(text).parse()
}

/// Reads any argument, with U+FFFD for what is not UTF-8. Clap refuses such an argument and
/// exits 2 by default, which a command run by a hook must never do.
fn lossy_text() -> impl TypedValueParser<Value = String> {
    OsStringValueParser::new().map(|argument| argument.to_string_lossy().into_owned())
}

/// The repository the current directory is in, if it is in one.
fn current_repo() -> Result<Option<Repo>, Failure> {
    match Repo::discover(&current_dir()?) {
        Ok(repo) => Ok(Some(repo)),
        Err(GitError::NotARepository { .. }) => Ok(None),
        Err(error) => Err(error.into()),
    }
}

/// The repository the current directory is in, for a command that needs one.
fn required_repo() -> Result<Repo, Failure> {
    Ok(Repo::discover(&current_dir()?)?)
}

fn current_dir() -> Result<PathBuf, Message> {
    env::current_dir()
        .map_err(|error| Message(format!("could not read the current directory: {error}")))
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
        escape::error_line(failure)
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
        FindingError::ReportedAgain { id, live } => {
            format!("#{id} cannot be accepted again, because #{live} is about the same code.")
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

#[cfg(test)]
mod tests {
    use super::parse_id;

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
}
