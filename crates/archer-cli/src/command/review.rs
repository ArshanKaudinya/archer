//! `archer review`: asks the engine to review a commit, a range or your uncommitted changes.

use std::time::Duration;

use archer_core::event::{Event, EventKind, ReviewTarget};
use archer_core::git::{CommitId, Repo};
use archer_core::ipc::{self, Wake};
use archer_core::paths::Paths;
use archer_core::queue::{self, JobState, Target};
use archer_core::time::Timestamp;
use serde_json::{Value, json};

use super::open_existing_store;
use crate::output::{Failure, Message, Output};

/// How long a person waits to record the request in the spool, which a drain locks for a
/// moment. A hook gets far less, but a person can spare this rather than see it fail.
const SEND_DEADLINE: Duration = Duration::from_secs(2);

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
    let target = match args.target {
        Some(target) => resolve(&repo, &target)?,
        None if repo.uncommitted_changes()?.is_some() => ReviewTarget::Worktree,
        None => {
            if out.is_json() {
                let target = target_json(&ReviewTarget::Worktree);
                out.json(&json!({ "v": 1, "target": target, "nothing_to_review": true }))?;
            } else {
                out.line("Nothing to review: no uncommitted changes.")?;
            }
            return Ok(());
        }
    };

    if !args.force && was_reviewed(&repo, &target)? {
        if out.is_json() {
            out.json(&json!({ "v": 1, "target": target_json(&target), "already_reviewed": true }))?;
        } else {
            out.line(format_args!(
                "{} was already reviewed. Add --force to review it again.",
                describe(&target)
            ))?;
        }
        return Ok(());
    }

    let kind = EventKind::Review { target: target.clone(), force: args.force };
    let event = Event::new(repo.worktree().to_owned(), kind, Timestamp::now())?;
    let wake = ipc::send(&paths, &event, SEND_DEADLINE)?;

    if out.is_json() {
        let engine = match wake {
            Wake::Woken => "woken",
            Wake::NoAnswer => "no_answer",
        };
        out.json(&json!({ "v": 1, "target": target_json(&target), "engine": engine }))?;
    } else {
        match wake {
            Wake::Woken => {
                out.line(format_args!("Sent {} to Archer for review.", describe(&target)))?;
            }
            Wake::NoAnswer => out.line(format_args!(
                "Saved the request. Archer will review {} when it is running; start it with \
                 `archer` if it isn't.",
                describe(&target)
            ))?,
        }
    }
    Ok(())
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
            short(&base)
        ))));
    }
    Ok(ReviewTarget::Range { base, head })
}

/// Whether the database records a finished review of the commit or range `target`, which
/// the engine would not repeat unforced. Without a database nothing was reviewed. Your
/// uncommitted changes are left to the engine, which snapshots them when it takes the request.
fn was_reviewed(repo: &Repo, target: &ReviewTarget) -> Result<bool, Failure> {
    let target = match target {
        ReviewTarget::Commit(id) => Target::Commit(id.clone()),
        ReviewTarget::Range { base, head } => {
            Target::Range { base: base.clone(), head: head.clone() }
        }
        ReviewTarget::Worktree => return Ok(false),
    };
    let Some(store) = open_existing_store()? else {
        return Ok(false);
    };
    let Some(repo_id) = queue::find_repo(&store, repo.common_dir())? else {
        return Ok(false);
    };
    let job = queue::find_job(&store, repo_id, &target)?;
    Ok(job.is_some_and(|job| job.state == JobState::Done))
}

pub(super) fn describe(target: &ReviewTarget) -> String {
    match target {
        ReviewTarget::Commit(id) => short(id).to_owned(),
        ReviewTarget::Range { base, head } => format!("{}..{}", short(base), short(head)),
        ReviewTarget::Worktree => "your uncommitted changes".to_owned(),
    }
}

/// The target as an event spells it.
pub(super) fn target_json(target: &ReviewTarget) -> Value {
    match target {
        ReviewTarget::Commit(id) => json!({ "commit": id.as_str() }),
        ReviewTarget::Range { base, head } => {
            json!({ "range": { "base": base.as_str(), "head": head.as_str() } })
        }
        ReviewTarget::Worktree => json!({ "worktree": null }),
    }
}

fn short(id: &CommitId) -> &str {
    id.as_str().get(..7).unwrap_or(id.as_str())
}
