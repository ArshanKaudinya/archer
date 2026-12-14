//! `request_review`: what `archer review` does, for an agent.

use archer_core::escape;
use archer_core::git::Repo;
use archer_core::paths::Paths;
use serde::Deserialize;
use serde_json::{Value, json};

use super::{InvalidArguments, NOT_IN_A_REPOSITORY, Outcome, Workspace};
use crate::command::review::{self, Requested};
use crate::output::Failure;

pub(super) fn input_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "rev": {
                "type": "string",
                "minLength": 1,
                "description": "A commit, such as HEAD or a1b2c3d, or a range <base>..<head>. \
                                Give this or uncommitted."
            },
            "uncommitted": {
                "type": "boolean",
                "description": "true to review the uncommitted changes of this worktree, \
                                untracked files included. Give this or rev."
            }
        },
        "additionalProperties": false
    })
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ReviewArguments {
    rev: Option<String>,
    uncommitted: Option<bool>,
}

impl ReviewArguments {
    pub(super) fn parse(arguments: Value) -> Result<ReviewArguments, InvalidArguments> {
        let parsed: ReviewArguments = serde_json::from_value(arguments)
            .map_err(|error| InvalidArguments(error.to_string()))?;
        match (&parsed.rev, parsed.uncommitted == Some(true)) {
            (Some(_), true) => {
                Err(InvalidArguments("give either `rev` or `uncommitted`, not both".to_owned()))
            }
            (None, false) => Err(InvalidArguments(
                "give `rev`, a commit or a range <base>..<head>, or `uncommitted: true`".to_owned(),
            )),
            (Some(rev), false) if rev.is_empty() => {
                Err(InvalidArguments("`rev` must name a commit or a range".to_owned()))
            }
            _ => Ok(parsed),
        }
    }
}

/// Asks the engine to review what `arguments` name in the workspace's worktree, as
/// `archer review` does unforced, on behalf of the workspace's agent, and answers in the
/// command's words.
pub(super) fn request_review(arguments: &ReviewArguments, workspace: &Workspace) -> Outcome {
    let Some(worktree) = &workspace.worktree else {
        return Outcome::Failed(NOT_IN_A_REPOSITORY.to_owned());
    };
    let requested = Paths::from_env().map_err(Failure::from).and_then(|paths| {
        let repo = Repo::discover(&worktree.root)?;
        review::request(&paths, &repo, arguments.rev.as_deref(), false, workspace.agent)
    });
    match requested {
        Ok(requested @ Requested::AlreadyReviewed(_)) => Outcome::Answered(format!(
            "{} `list_findings` shows what it found.",
            review::summary(&requested)
        )),
        Ok(requested) => Outcome::Answered(review::summary(&requested)),
        Err(failure) => Outcome::Failed(escape::error_line(failure.as_ref())),
    }
}
