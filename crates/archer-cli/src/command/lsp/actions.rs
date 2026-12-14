//! Quick actions on Archer's diagnostics, which snooze, reject, accept or mark fixed the
//! finding a diagnostic shows. Each records your verdict, never an agent's, by the rules of
//! `archer snooze` and `archer resolve`.

use archer_core::escape;
use archer_core::finding::{self, Actor, FindingId, Verdict};
use archer_core::queue;
use archer_core::store::Store;
use archer_core::time::Timestamp;
use serde_json::{Value, json};

use super::findings::Findings;
use crate::command::resolve::{self, Refusal};
use crate::command::snooze::{self, SnoozeLength};
use crate::command::{no_such_finding, open_existing};

/// The code action kind of every quick action.
pub(super) const QUICKFIX: &str = "quickfix";

/// The reasons a rejection from the editor can give, since the protocol has no way to ask
/// for text.
pub(super) const REJECT_REASONS: [&str; 4] = [
    "Not a bug: the code is correct",
    "Intended behaviour",
    "Handled elsewhere",
    "Not worth fixing here",
];

/// A quick action offered on each of Archer's diagnostics.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Action {
    SnoozeForADay,
    SnoozeForAWeek,
    /// Asks the client for one of [`REJECT_REASONS`] before it records anything.
    Reject,
    Accept,
    MarkFixed,
}

impl Action {
    pub(super) const ALL: [Action; 5] = [
        Action::SnoozeForADay,
        Action::SnoozeForAWeek,
        Action::Reject,
        Action::Accept,
        Action::MarkFixed,
    ];

    /// The name `workspace/executeCommand` carries it out by.
    pub(super) const fn command(self) -> &'static str {
        match self {
            Action::SnoozeForADay => "archer.snoozeForADay",
            Action::SnoozeForAWeek => "archer.snoozeForAWeek",
            Action::Reject => "archer.reject",
            Action::Accept => "archer.accept",
            Action::MarkFixed => "archer.markFixed",
        }
    }

    fn title(self, id: FindingId) -> String {
        match self {
            Action::SnoozeForADay => format!("Snooze #{id} for a day"),
            Action::SnoozeForAWeek => format!("Snooze #{id} for a week"),
            Action::Reject => format!("Reject #{id}…"),
            Action::Accept => format!("Accept #{id}"),
            Action::MarkFixed => format!("Mark #{id} as fixed"),
        }
    }

    /// The code action that carries this action out on finding `id`, for `diagnostic`, the
    /// diagnostic that shows it.
    pub(super) fn code_action(self, id: FindingId, diagnostic: &Value) -> Value {
        let title = self.title(id);
        json!({
            "title": title,
            "kind": QUICKFIX,
            "diagnostics": [diagnostic],
            "command": { "title": title, "command": self.command(), "arguments": [id] },
        })
    }
}

/// What carrying out an action records.
#[derive(Debug, Clone, Copy)]
pub(super) enum Change {
    Snooze(SnoozeLength),
    Verdict(Verdict, Option<&'static str>),
}

/// The reason the client's answer to the request for one chose, or `None` when it chose
/// none of [`REJECT_REASONS`], such as when the request was dismissed.
pub(super) fn chosen_reason(answer: Option<&Value>) -> Option<&'static str> {
    let title = answer?.get("title")?.as_str()?;
    REJECT_REASONS.into_iter().find(|&reason| reason == title)
}

/// Records `change` on finding `id` of the worktree `findings` come from, as the user's, or
/// says why it was refused in `archer resolve`'s and `archer snooze`'s words. Without a
/// database there is no finding, and none is created.
pub(super) fn apply(
    findings: &Findings,
    id: FindingId,
    change: Change,
    now: Timestamp,
) -> Result<(), String> {
    let mut store = open_for(findings, id)?;
    match change {
        Change::Snooze(length) => snooze::record(&mut store, id, length, now)
            .map(drop)
            .map_err(|failure| escape::error_line(failure.as_ref())),
        Change::Verdict(verdict, reason) => {
            resolve::record(&mut store, id, verdict, reason, Actor::User).map(drop).map_err(
                |refusal| match refusal {
                    Refusal::NoReason => {
                        resolve::reason_needed(id, "choose one of the reasons offered")
                    }
                    Refusal::Failed(failure) => escape::error_line(failure.as_ref()),
                },
            )
        }
    }
}

/// The database, opened for an action on finding `id`, or why no action can be taken on it:
/// there is no such finding, or it is not one of the worktree `findings` come from. Without
/// a database there is no finding, and none is created.
pub(super) fn open_for(findings: &Findings, id: FindingId) -> Result<Store, String> {
    let store = match open_existing(findings.database()) {
        Ok(Some(store)) => store,
        Ok(None) => return Err(no_such_finding(id).to_string()),
        Err(error) => return Err(escape::error_line(&error)),
    };
    let found = finding::get(&store, id).map_err(|error| escape::error_line(&error))?;
    let worktree = findings.worktree();
    let repo =
        queue::find_repo(&store, &worktree.git_dir).map_err(|error| escape::error_line(&error))?;
    match found {
        None => Err(no_such_finding(id).to_string()),
        Some(found) if found.worktree != worktree.root || Some(found.repo) != repo => {
            Err(format!("#{id} is not a finding of this worktree."))
        }
        Some(_) => Ok(store),
    }
}
