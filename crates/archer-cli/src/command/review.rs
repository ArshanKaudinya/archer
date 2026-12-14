//! `archer review`: asks the engine to review a commit, a range or your uncommitted changes.

use std::time::Duration;

use archer_core::agent::Agent;
use archer_core::event::{Event, EventKind, ReviewTarget};
use archer_core::git::Repo;
use archer_core::ipc::{self, Wake};
use archer_core::paths::Paths;
use archer_core::queue::{self, JobState, Target};
use archer_core::time::Timestamp;
use serde_json::{Value, json};

use super::open_existing;
use crate::output::{Envelope, Failure, Message, Output};

/// How long a person waits to record the request in the spool, which a drain locks for a
/// moment. A hook gets far less, but a person can spare this rather than see it fail.
const SEND_DEADLINE: Duration = Duration::from_secs(2);

/// The version of what `--json` prints once a review was asked for, or was not needed.
const REVIEW_REQUEST_VERSION: u32 = 1;

/// The version of [`nothing_to_review`].
const NOTHING_TO_REVIEW_VERSION: u32 = 1;

/// Arguments of `archer review`.
#[derive(Debug, clap::Args)]
pub(crate) struct Args {
    /// A commit, or a range `<base>..<head>`. Leave it out to review your uncommitted changes.
    target: Option<String>,
    /// Review it again even if it was already reviewed.
    #[arg(long)]
    force: bool,
}

pub(crate) fn run(args: Args, out: &mut Output) -> Result<(), Failure> {
    let paths = Paths::from_env()?;
    let cwd = std::env::current_dir()
        .map_err(|error| Message(format!("could not read the current directory: {error}")))?;
    let repo = Repo::discover(&cwd)?;
    let Args { target, force } = args;
    let requested = request(&paths, &repo, target.as_deref(), force, None)?;
    if out.is_json() {
        let document = match &requested {
            Requested::NothingToReview => nothing_to_review(),
            Requested::AlreadyReviewed(target) => Envelope::new(
                REVIEW_REQUEST_VERSION,
                json!({ "target": target_json(target), "already_reviewed": true }),
            ),
            Requested::Sent(target, wake) => {
                let engine = match wake {
                    Wake::Woken => "woken",
                    Wake::NoAnswer => "no_answer",
                };
                Envelope::new(
                    REVIEW_REQUEST_VERSION,
                    json!({ "target": target_json(target), "engine": engine }),
                )
            }
        };
        out.json(&document)?;
    } else if let Requested::AlreadyReviewed(_) = requested {
        out.line(format_args!("{} Add --force to review it again.", summary(&requested)))?;
    } else {
        out.line(summary(&requested))?;
    }
    Ok(())
}

/// What came of a request for a review.
pub(super) enum Requested {
    /// The uncommitted changes were asked for, and there are none.
    NothingToReview,
    /// The commit or range was reviewed already, and the request was not forced.
    AlreadyReviewed(ReviewTarget),
    /// The request was saved, and a running engine was woken to take it, or none answered.
    Sent(ReviewTarget, Wake),
}

/// Asks the engine to review `target` in `repo`, a commit or a range `<base>..<head>`, or
/// the uncommitted changes when it is `None`, on behalf of `agent` when one asks. A finished
/// review of a commit or range is not repeated unless `force`.
pub(super) fn request(
    paths: &Paths,
    repo: &Repo,
    target: Option<&str>,
    force: bool,
    agent: Option<Agent>,
) -> Result<Requested, Failure> {
    let target = match target {
        Some(target) => resolve(repo, target)?,
        None if repo.uncommitted_changes()?.is_some() => ReviewTarget::Worktree,
        None => return Ok(Requested::NothingToReview),
    };
    if !force && was_reviewed(paths, repo, &target)? {
        return Ok(Requested::AlreadyReviewed(target));
    }
    let kind = EventKind::Review { target: target.clone(), force };
    let mut event = Event::new(repo.worktree().to_owned(), kind, Timestamp::now())?;
    if let Some(agent) = agent {
        event = event.with_agent(agent);
    }
    let wake = ipc::send(paths, &event, SEND_DEADLINE)?;
    Ok(Requested::Sent(target, wake))
}

/// What `archer review` says about `requested`, without the advice that only suits the
/// command line.
pub(super) fn summary(requested: &Requested) -> String {
    match requested {
        Requested::NothingToReview => "Nothing to review: no uncommitted changes.".to_owned(),
        Requested::AlreadyReviewed(target) => format!("{} was already reviewed.", describe(target)),
        Requested::Sent(target, Wake::Woken) => {
            format!("Sent {} to Archer for review.", describe(target))
        }
        Requested::Sent(target, Wake::NoAnswer) => format!(
            "Saved the request. Archer will review {} when it is running; start it with \
             `archer` if it isn't.",
            describe(target)
        ),
    }
}

/// Resolves `target` in `repo`, so that a name git does not know fails here and now. As in
/// git, an empty side of a range means `HEAD`.
pub(super) fn resolve(repo: &Repo, target: &str) -> Result<ReviewTarget, Failure> {
    let Some((base, head)) = target.split_once("..") else {
        return Ok(ReviewTarget::Commit(repo.resolve_commit(target)?));
    };
    if head.starts_with('.') {
        return Err(Box::new(Message(format!(
            "`{target}` uses three dots, which Archer does not support; name a range with \
             two, as `<base>..<head>`"
        ))));
    }
    let resolve_side = |rev: &str| repo.resolve_commit(if rev.is_empty() { "HEAD" } else { rev });
    let (base, head) = (resolve_side(base)?, resolve_side(head)?);
    if base == head {
        return Err(Box::new(Message(format!(
            "`{target}` is an empty range: both ends are commit {}; name two different commits",
            base.short()
        ))));
    }
    Ok(ReviewTarget::Range { base, head })
}

/// Whether the database records a finished review of the commit or range `target`, which
/// the engine would not repeat unforced. A commit reviewed as part of a range counts.
/// Without a database nothing was reviewed. Your uncommitted changes are left to the
/// engine, which snapshots them when it takes the request.
fn was_reviewed(paths: &Paths, repo: &Repo, target: &ReviewTarget) -> Result<bool, Failure> {
    let target = match target {
        ReviewTarget::Commit(id) => Target::Commit(id.clone()),
        ReviewTarget::Range { base, head } => {
            Target::Range { base: base.clone(), head: head.clone() }
        }
        ReviewTarget::Worktree => return Ok(false),
    };
    let Some(store) = open_existing(&paths.database())? else {
        return Ok(false);
    };
    let Some(repo_id) = queue::find_repo(&store, repo.common_dir())? else {
        return Ok(false);
    };
    let job = queue::find_review(&store, repo_id, &target)?;
    Ok(job.is_some_and(|job| job.state == JobState::Done))
}

pub(super) fn describe(target: &ReviewTarget) -> String {
    match target {
        ReviewTarget::Commit(id) => id.short().to_owned(),
        ReviewTarget::Range { base, head } => format!("{}..{}", base.short(), head.short()),
        ReviewTarget::Worktree => "your uncommitted changes".to_owned(),
    }
}

/// What `--json` prints when there are no uncommitted changes to review.
pub(super) fn nothing_to_review() -> Envelope<Value> {
    let target = target_json(&ReviewTarget::Worktree);
    Envelope::new(NOTHING_TO_REVIEW_VERSION, json!({ "target": target, "nothing_to_review": true }))
}

/// The target as an event spells it.
fn target_json(target: &ReviewTarget) -> Value {
    match target {
        ReviewTarget::Commit(id) => json!({ "commit": id.as_str() }),
        ReviewTarget::Range { base, head } => {
            json!({ "range": { "base": base.as_str(), "head": head.as_str() } })
        }
        ReviewTarget::Worktree => json!({ "worktree": null }),
    }
}
