//! What the engine reports as it works, for the CLI to print as a line or as JSON.

use std::fmt::{self, Write as _};
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::{Serialize, Serializer};

use super::job::{OutOfTime, Outcome, ReviewSummary};
use crate::closed_set;
use crate::context::Unavailable;
use crate::escape::{for_display, for_display_truncated};
use crate::event::EventType;
use crate::finding::FindingId;
use crate::model::ModelError;
use crate::number::grouped;
use crate::queue::{JobId, Target};
use crate::review::{NothingToReview, Stage};

/// Error details can quote a whole git or model message; a line shows this much of one.
const MAX_DETAIL_CHARS: usize = 300;
/// More closed findings than this are only counted.
const MAX_LISTED_FINDINGS: usize = 5;

/// A finished review names the first source it could not build, in this much of a line.
const MAX_UNAVAILABLE_CHARS: usize = 120;

closed_set! {
    /// A stage of a running review. The model's stages are named as the review records its
    /// model calls.
    ReviewStage as "review stage" {
        /// Deciding whether the change has anything to review, and what it touches.
        Triage = "triage",
        /// Gathering what the review reads besides the diff.
        Context = "context",
        /// Asking whether a call has each kind of defect.
        Screening = "screening",
        /// Asking for the finding of a suspicious kind of defect.
        Investigation = "investigation",
        /// Asking whether a finding is real.
        Verification = "verification",
        /// The whole-change pass asking which lookups to run.
        WholeChangePlan = "whole_change_plan",
        /// The whole-change pass answering with its findings.
        WholeChange = "whole_change",
        /// Asking the hosted model for every defect at once.
        Hosted = "hosted",
        /// A call refuting one finding.
        Refutation = "refutation",
    }
}

impl From<Stage> for ReviewStage {
    fn from(stage: Stage) -> ReviewStage {
        match stage {
            Stage::Screening { .. } => ReviewStage::Screening,
            Stage::Investigation { .. } => ReviewStage::Investigation,
            Stage::Verification { .. } | Stage::WholeChangeVerification => {
                ReviewStage::Verification
            }
            Stage::WholeChangePlan => ReviewStage::WholeChangePlan,
            Stage::WholeChange => ReviewStage::WholeChange,
            Stage::Hosted { .. } => ReviewStage::Hosted,
            Stage::Refutation { .. } => ReviewStage::Refutation,
        }
    }
}

/// One thing the engine did. `Display` renders it as one short line, with all text from
/// outside Archer escaped. The JSON form is not escaped, because JSON escapes for itself.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Activity {
    /// The engine is taking events on this socket.
    Listening {
        /// The socket path.
        socket: PathBuf,
    },
    /// The model server answered, and jobs run.
    ModelReady {
        /// The exact model that reviews.
        model: String,
    },
    /// The model server could not be used. Jobs wait, without spending attempts, until a
    /// retry succeeds. Reported once per outage.
    ModelUnavailable {
        /// Why. The JSON form carries its message as `detail`.
        #[serde(rename = "detail", serialize_with = "as_message")]
        error: ModelError,
    },
    /// The config of the next job cannot be read or is invalid. Jobs wait, without
    /// spending attempts, until it is fixed. Reported once per outage.
    ConfigInvalid {
        /// Why, naming the file.
        detail: String,
    },
    /// A config file sets something Archer ignores. Reported once per engine run. Commands
    /// print this same JSON on stderr for the config they read themselves.
    ConfigWarning {
        /// What was ignored, naming the file.
        detail: String,
    },
    /// An event changed the queue, or needed no change.
    EventAccepted {
        /// What happened.
        event: EventType,
        /// The worktree the event came from.
        worktree: PathBuf,
        /// New jobs.
        queued: usize,
        /// Ended jobs for the same target, put back in the queue.
        requeued: usize,
        /// Jobs merged into the existing job for the same target.
        merged: usize,
        /// Targets already reviewed, which the event did not review again.
        already_reviewed: usize,
        /// Queued jobs the event made pointless.
        cancelled: usize,
    },
    /// Events cannot be accepted for now, for a reason that may pass, such as a full disk.
    /// They wait in the spool and are tried again. Reported once until an event is accepted.
    EventsWaiting {
        /// Why, as the last attempt failed.
        detail: String,
    },
    /// An event can never be accepted, or a spooled line is not an event, and it was dropped.
    EventRejected {
        /// Why.
        detail: String,
    },
    /// Commits queued while earlier reviews ran, one after another on one branch, were
    /// joined into one range, reviewed by one job instead of one job each.
    CommitsJoined {
        /// The range's job.
        job: JobId,
        /// The range.
        target: Target,
        /// How many commits it reviews: the one just claimed and those that were queued.
        commits: usize,
        /// The worktree they came from.
        worktree: PathBuf,
    },
    /// A review began.
    JobStarted {
        /// The job.
        job: JobId,
        /// What it reviews.
        target: Target,
        /// The worktree it came from.
        worktree: PathBuf,
    },
    /// A running review began a stage, or another model call of one. It marks progress
    /// within the review, which [`Activity::is_progress`] tells apart from what the engine
    /// did.
    StageStarted {
        /// The job.
        job: JobId,
        /// The stage.
        stage: ReviewStage,
        /// The model calls the review has started, this one included.
        model_calls: u32,
        /// What is left of the job's time budget, when it has one.
        time_left: Option<Duration>,
    },
    /// A review ended, and its outcome is recorded in the queue.
    JobFinished {
        /// The job.
        job: JobId,
        /// What it reviewed.
        target: Target,
        /// What the queue recorded.
        outcome: Outcome,
        /// What the review stored; present only when the outcome is [`Outcome::Done`]. Boxed,
        /// as it is far larger than any other activity.
        summary: Option<Box<ReviewSummary>>,
    },
    /// Snoozed findings whose time had come were opened again.
    SnoozesReopened {
        /// How many.
        count: usize,
    },
    /// The index of files no review has read for 30 days was deleted. Reported only when
    /// there was some.
    IndexPruned {
        /// How many file versions.
        files: usize,
    },
    /// Pruning the code index failed. The engine goes on, and tries again a day later.
    IndexPruneFailed {
        /// Why.
        detail: String,
    },
    /// Pruning the call cache failed. The engine goes on, and tries again a day later.
    CallCachePruneFailed {
        /// Why.
        detail: String,
    },
    /// A review failed, and the model calls it made could not be kept either. The job's
    /// outcome says why the review failed.
    CallsNotKept {
        /// The job.
        job: JobId,
        /// Why they could not be kept.
        detail: String,
    },
    /// Archer closed earlier findings after a review, because their code is gone. Each names
    /// itself, so that you can look at it and accept it again.
    FindingsClosed {
        /// The job.
        job: JobId,
        /// The findings marked `fixed`, whose code is gone.
        fixed: Vec<FindingId>,
        /// The findings marked `stale`, whose file was deleted.
        stale: Vec<FindingId>,
    },
    /// Whether the code of some earlier findings is gone could not be told or recorded after a
    /// finished review, and they stay as they are. The review is stored all the same.
    FindingsNotClosed {
        /// The job.
        job: JobId,
        /// Why, for the first of them.
        detail: String,
    },
    /// A finished review stored new critical findings, and one desktop notification showed
    /// the most confident of them.
    Notified {
        /// The job.
        job: JobId,
        /// The finding the notification names.
        finding: FindingId,
        /// How many other new critical findings the notification counts.
        more: usize,
        /// The worktree the review came from.
        worktree: PathBuf,
    },
    /// The desktop notification of a finished review could not be shown. The review is
    /// stored all the same.
    NotificationFailed {
        /// The job.
        job: JobId,
        /// Why.
        detail: String,
    },
    /// Desktop notifications cannot be shown on this system, as its program for them is
    /// missing. Reported once per engine run.
    NotificationsUnavailable {
        /// Why.
        detail: String,
    },
    /// The git notes of a finished review could not all be written. The review is stored
    /// all the same.
    GitNoteFailed {
        /// The job.
        job: JobId,
        /// Why.
        detail: String,
    },
    /// The commits of an agent's finished turn were compared with what you asked for.
    RequestChecked {
        /// The worktree the turn worked in.
        worktree: PathBuf,
        /// The commits compared.
        commits: usize,
        /// The gaps found, which `archer gaps` lists.
        gaps: usize,
        /// What it cost, in millionths of a US dollar, when its program said.
        cost_micros: Option<u32>,
    },
    /// A finished turn could not be compared with what you asked for. It is not tried again.
    RequestNotChecked {
        /// The worktree the turn worked in.
        worktree: PathBuf,
        /// Why.
        detail: String,
    },
    /// The request checks stopped until Archer is started again, because the database failed.
    /// Reviews go on.
    RequestChecksStopped {
        /// Why.
        detail: String,
    },
}

impl Activity {
    /// Whether it only marks progress within a running review, which a live view shows and
    /// a log of what the engine did leaves out.
    #[must_use]
    pub fn is_progress(&self) -> bool {
        matches!(self, Activity::StageStarted { .. })
    }

    /// The version of this activity's JSON shape, for its `"v"`: 2 for
    /// [`Activity::EventAccepted`], whose worktree version 1 called `repo`, and for
    /// [`Activity::JobFinished`], whose outcome lacked its `error` in version 1, and 1 for the
    /// rest.
    #[must_use]
    pub fn json_version(&self) -> u32 {
        match self {
            Activity::EventAccepted { .. } | Activity::JobFinished { .. } => 2,
            _ => 1,
        }
    }
}

fn as_message<S: Serializer>(error: &ModelError, serializer: S) -> Result<S::Ok, S::Error> {
    serializer.collect_str(error)
}

impl EventType {
    fn label(self) -> &'static str {
        match self {
            EventType::Commit => "commit",
            EventType::Rewrite => "rewrite",
            EventType::TurnEnd => "turn end",
            EventType::Review => "review",
        }
    }
}

impl fmt::Display for Activity {
    #[expect(clippy::too_many_lines, reason = "one arm per activity keeps each line beside it")]
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Activity::Listening { socket } => {
                write!(f, "listen   on {}", for_display(&socket.to_string_lossy()))
            }
            Activity::ModelReady { model } => write!(f, "model    {} is ready", for_display(model)),
            Activity::ModelUnavailable { error } => {
                write!(
                    f,
                    "model    unavailable, retrying: {}",
                    for_display_truncated(&error.to_string(), MAX_DETAIL_CHARS)
                )
            }
            Activity::ConfigInvalid { detail } => write!(
                f,
                "config   config.toml is invalid: {}; reviews wait until it is fixed",
                for_display_truncated(detail, MAX_DETAIL_CHARS)
            ),
            Activity::ConfigWarning { detail } => {
                write!(f, "config   warning: {}", for_display_truncated(detail, MAX_DETAIL_CHARS))
            }
            Activity::EventAccepted {
                event,
                worktree,
                queued,
                requeued,
                merged,
                already_reviewed,
                cancelled,
            } => {
                let changes =
                    queue_changes(*queued, *requeued, *merged, *already_reviewed, *cancelled);
                write!(f, "{:<8} {}: {changes}", event.label(), name(worktree))
            }
            Activity::EventsWaiting { detail } => write!(
                f,
                "waiting  events wait in the spool: {}",
                for_display_truncated(detail, MAX_DETAIL_CHARS)
            ),
            Activity::EventRejected { detail } => {
                write!(f, "rejected {}", for_display_truncated(detail, MAX_DETAIL_CHARS))
            }
            Activity::CommitsJoined { target, commits, worktree, .. } => {
                write!(f, "joined   {commits} commits into {}  {}", target.short(), name(worktree))
            }
            Activity::JobStarted { target, worktree, .. } => {
                write!(f, "review   {}  {}", target.short(), name(worktree))
            }
            Activity::StageStarted { job, stage, .. } => {
                write!(f, "stage    {stage} of job {job}")
            }
            Activity::JobFinished { target, outcome, summary, .. } => {
                finished(f, &target.short(), outcome, summary.as_deref())
            }
            Activity::SnoozesReopened { count } => write!(
                f,
                "snooze   {count} snoozed {} reopened",
                plural(*count, "finding", "findings")
            ),
            Activity::IndexPruned { files } => write!(
                f,
                "pruned   the code index: {} {} unused for 30 days",
                grouped(u64::try_from(*files).unwrap_or(u64::MAX)),
                plural(*files, "file", "files")
            ),
            Activity::IndexPruneFailed { detail } => write!(
                f,
                "warning  could not prune the code index: {}; it is tried again in a day",
                for_display_truncated(detail, MAX_DETAIL_CHARS)
            ),
            Activity::CallCachePruneFailed { detail } => write!(
                f,
                "warning  could not prune the call cache: {}; it is tried again in a day",
                for_display_truncated(detail, MAX_DETAIL_CHARS)
            ),
            Activity::CallsNotKept { job, detail } => write!(
                f,
                "warning  could not keep the model calls of job {job}, whose review failed: {}",
                for_display_truncated(detail, MAX_DETAIL_CHARS)
            ),
            Activity::FindingsClosed { fixed, stale, .. } => {
                let quote = plural(fixed.len(), "the code it quotes", "the code they quote");
                let file = plural(stale.len(), "its file was", "their files were");
                let parts: Vec<String> = [
                    (!fixed.is_empty()).then(|| format!("{}: {quote} is gone", listed(fixed))),
                    (!stale.is_empty()).then(|| format!("{}: {file} deleted", listed(stale))),
                ]
                .into_iter()
                .flatten()
                .collect();
                write!(f, "closed   {}", parts.join("; "))
            }
            Activity::FindingsNotClosed { job, detail } => write!(
                f,
                "warning  could not check every earlier finding after job {job}: {}",
                for_display_truncated(detail, MAX_DETAIL_CHARS)
            ),
            Activity::Notified { finding, more: 0, worktree, .. } => {
                write!(f, "notify   critical finding #{finding} in {}", name(worktree))
            }
            Activity::Notified { finding, more, worktree, .. } => {
                write!(
                    f,
                    "notify   critical finding #{finding} and {more} more in {}",
                    name(worktree)
                )
            }
            Activity::NotificationFailed { job, detail } => write!(
                f,
                "warning  could not show the desktop notification of job {job}: {}",
                for_display_truncated(detail, MAX_DETAIL_CHARS)
            ),
            Activity::NotificationsUnavailable { detail } => write!(
                f,
                "notify   desktop notifications cannot be shown: {}",
                for_display_truncated(detail, MAX_DETAIL_CHARS)
            ),
            Activity::GitNoteFailed { job, detail } => write!(
                f,
                "warning  could not write the git note of job {job}: {}",
                for_display_truncated(detail, MAX_DETAIL_CHARS)
            ),
            Activity::RequestChecked { worktree, commits, gaps, cost_micros } => {
                write!(
                    f,
                    "request  {commits} {} in {}: ",
                    plural(*commits, "commit", "commits"),
                    name(worktree)
                )?;
                match gaps {
                    0 => f.write_str("no gap from what you asked")?,
                    gaps => write!(
                        f,
                        "{gaps} {} from what you asked; `archer gaps` shows {}",
                        plural(*gaps, "gap", "gaps"),
                        plural(*gaps, "it", "them")
                    )?,
                }
                match cost_micros {
                    Some(micros) => write!(f, " (${})", dollars(*micros)),
                    None => Ok(()),
                }
            }
            Activity::RequestNotChecked { worktree, detail } => write!(
                f,
                "warning  could not check the last turn in {} against your request: {}",
                name(worktree),
                for_display_truncated(detail, MAX_DETAIL_CHARS)
            ),
            Activity::RequestChecksStopped { detail } => write!(
                f,
                "warning  request checks stopped until Archer is started again: {}",
                for_display_truncated(detail, MAX_DETAIL_CHARS)
            ),
        }
    }
}

/// `micros` millionths of a dollar as dollars and cents, rounded up so that a cost never reads
/// as nothing.
fn dollars(micros: u32) -> String {
    let cents = micros.div_ceil(10_000);
    format!("{}.{:02}", cents / 100, cents % 100)
}

/// What an accepted event did to the queue, as `1 queued, already reviewed`.
fn queue_changes(
    queued: usize,
    requeued: usize,
    merged: usize,
    already_reviewed: usize,
    cancelled: usize,
) -> String {
    let changes: Vec<String> = [
        (queued > 0).then(|| format!("{queued} queued")),
        match requeued {
            0 => None,
            1 => Some("queued again".to_owned()),
            requeued => Some(format!("{requeued} queued again")),
        },
        match merged {
            0 => None,
            1 => Some("joined the existing review".to_owned()),
            merged => Some(format!("{merged} joined existing reviews")),
        },
        match already_reviewed {
            0 => None,
            1 => Some("already reviewed".to_owned()),
            already => Some(format!("{already} already reviewed")),
        },
        (cancelled > 0).then(|| format!("{cancelled} cancelled")),
    ]
    .into_iter()
    .flatten()
    .collect();
    if changes.is_empty() { "nothing to queue".to_owned() } else { changes.join(", ") }
}

fn finished(
    f: &mut fmt::Formatter<'_>,
    target: &str,
    outcome: &Outcome,
    summary: Option<&ReviewSummary>,
) -> fmt::Result {
    match outcome {
        Outcome::Done => found(f, target, summary.unwrap_or(&ReviewSummary::default())),
        Outcome::Retry { retry_at, error } => write!(
            f,
            "retry    {target}  failed, next try at {}: {}",
            retry_at.utc_clock(),
            for_display_truncated(error, MAX_DETAIL_CHARS)
        ),
        Outcome::Failed { error } => write!(
            f,
            "failed   {target}  the review failed and will not be retried: {}",
            for_display_truncated(error, MAX_DETAIL_CHARS)
        ),
        Outcome::Cancelled { error } => write!(
            f,
            "skipped  nothing to review in {target}: {}",
            for_display_truncated(error, MAX_DETAIL_CHARS)
        ),
    }
}

fn found(f: &mut fmt::Formatter<'_>, target: &str, summary: &ReviewSummary) -> fmt::Result {
    let closed = counted([(summary.fixed, "fixed"), (summary.stale, "stale")]);
    if let Some(reason) = summary.triage.skip {
        let why = match reason {
            NothingToReview::NoReviewableLines => "no reviewable line changed",
            NothingToReview::WhitespaceOnly => "only whitespace changed",
            NothingToReview::ProseOnly => "only prose changed",
        };
        write!(f, "skipped  nothing to review in {target}: {why}")?;
        if !closed.is_empty() {
            write!(f, "; {}", closed.join(", "))?;
        }
        return first_unavailable(f, &summary.context.unavailable);
    }
    let mut counts = counted([(summary.inserted, "new"), (summary.updated, "updated")]);
    if let (Some(stored), report_only @ 1..) = (counts.last_mut(), summary.report_only) {
        let _ = write!(stored, " ({report_only} report only)");
    }
    if summary.suppressed > 0 {
        counts.push(format!("{} suppressed", summary.suppressed));
    }
    if counts.is_empty() {
        counts.push("nothing".to_owned());
    }
    counts.extend(closed);
    let counts = counts.join(", ");
    let mut calls = match summary.calls {
        0 => "no model call".to_owned(),
        1 => "1 call".to_owned(),
        calls => format!("{calls} calls"),
    };
    if summary.cached > 0 {
        let _ = write!(calls, ", {} cached", summary.cached);
    }
    match summary.cache_errors {
        0 => {}
        1 => calls.push_str(", 1 cache error"),
        errors => {
            let _ = write!(calls, ", {errors} cache errors");
        }
    }
    if let Some(micros) = summary.cost_micros {
        let _ = write!(calls, ", ${}", dollars(micros));
    }
    write!(f, "found    {counts}  in {target} ({calls})")?;
    let context = &summary.context;
    if context.items > 0 {
        write!(f, " with {} {}", context.items, plural(context.items, "item", "items"))?;
        if context.dropped > 0 {
            write!(f, " ({} left out)", context.dropped)?;
        }
    }
    not_reviewed(f, summary)?;
    cut_by_time(f, &summary.out_of_time)?;
    first_unavailable(f, &context.unavailable)
}

/// Writes `; not reviewed: ` and what the model could not review, if there is any.
fn not_reviewed(f: &mut fmt::Formatter<'_>, summary: &ReviewSummary) -> fmt::Result {
    let (calls, passes) = (summary.truncated, summary.passes_not_reviewed);
    let missed: Vec<String> = [
        (calls > 0)
            .then(|| format!("{calls} {} too long for the model", plural(calls, "call", "calls"))),
        (passes > 0).then(|| format!("{passes} {}", plural(passes, "pass", "passes"))),
    ]
    .into_iter()
    .flatten()
    .collect();
    if missed.is_empty() {
        return Ok(());
    }
    write!(f, "; not reviewed: {}", missed.join(", "))
}

/// The first [`MAX_LISTED_FINDINGS`] of `findings` as `#12, #15`, and how many more there are.
fn listed(findings: &[FindingId]) -> String {
    let named: Vec<String> =
        findings.iter().take(MAX_LISTED_FINDINGS).map(|id| format!("#{id}")).collect();
    let named = named.join(", ");
    match findings.len().saturating_sub(MAX_LISTED_FINDINGS) {
        0 => named,
        more => format!("{named} and {more} more"),
    }
}

/// Each count above zero with what it counts, as `2 fixed`.
fn counted<const N: usize>(counts: [(usize, &str); N]) -> Vec<String> {
    counts
        .into_iter()
        .filter(|&(count, _)| count > 0)
        .map(|(count, what)| format!("{count} {what}"))
        .collect()
}

/// Writes `; out of time: ` and what the time budget cut, if it cut anything.
fn cut_by_time(f: &mut fmt::Formatter<'_>, out_of_time: &OutOfTime) -> fmt::Result {
    let cut: Vec<String> = [
        (out_of_time.calls > 0).then(|| {
            format!("{} {} cut", out_of_time.calls, plural(out_of_time.calls, "call", "calls"))
        }),
        out_of_time.whole_change.then(|| "whole-change pass skipped".to_owned()),
        (out_of_time.not_refuted > 0).then(|| {
            let findings = plural(out_of_time.not_refuted, "finding", "findings");
            format!("{} {findings} not refuted", out_of_time.not_refuted)
        }),
    ]
    .into_iter()
    .flatten()
    .collect();
    if cut.is_empty() {
        return Ok(());
    }
    write!(f, "; out of time: {}", cut.join(", "))
}

/// Writes `; ` and the first of `unavailable`, cut short, if there is one.
fn first_unavailable(f: &mut fmt::Formatter<'_>, unavailable: &[Unavailable]) -> fmt::Result {
    if let Some(first) = unavailable.first() {
        let unavailable = format!("{}: {}", first.source.name(), first.detail);
        write!(f, "; {}", for_display_truncated(&unavailable, MAX_UNAVAILABLE_CHARS))?;
    }
    Ok(())
}

fn plural(count: usize, one: &'static str, many: &'static str) -> &'static str {
    if count == 1 { one } else { many }
}

/// The last component of `path`, which names a worktree well enough on one line.
fn name(path: &Path) -> String {
    let name = path.file_name().unwrap_or(path.as_os_str());
    for_display(&name.to_string_lossy()).into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::context::item::Source;
    use crate::review::{ContextSummary, Kind};
    use crate::time::Timestamp;

    const SHA_A: &str = "9fceb02d0ae598e95dc970b74767f19372d61af8";
    const SHA_B: &str = "1b2e1d63ff1b2e1d63ff1b2e1d63ff1b2e1d63ff";

    fn commit(sha: &str) -> Target {
        Target::Commit(sha.parse().unwrap())
    }

    #[test]
    fn a_model_call_s_stage_is_named_as_the_review_records_it() {
        let stages = [
            Stage::Screening { kind: Kind::Condition, chunk: 1 },
            Stage::Investigation { kind: Kind::Access, chunk: 2 },
            Stage::Verification { kind: Kind::Intent, chunk: 1 },
            Stage::WholeChangePlan,
            Stage::WholeChange,
            Stage::WholeChangeVerification,
            Stage::Refutation { chunk: 1 },
        ];

        for stage in stages {
            assert_eq!(ReviewStage::from(stage).as_str(), stage.name());
        }
    }

    #[test]
    fn only_a_stage_started_marks_progress() {
        let stage = Activity::StageStarted {
            job: JobId(3),
            stage: ReviewStage::Screening,
            model_calls: 1,
            time_left: Some(std::time::Duration::from_secs(240)),
        };
        let started =
            Activity::JobStarted { job: JobId(3), target: commit(SHA_A), worktree: "/s".into() };

        assert!(stage.is_progress());
        assert!(!started.is_progress());
        assert_eq!(stage.to_string(), "stage    screening of job 3");
    }

    #[test]
    fn display_escapes_a_control_character_in_a_path() {
        let started = Activity::JobStarted {
            job: JobId(1),
            target: commit(SHA_A),
            worktree: PathBuf::from("/src/shop\u{1b}[31m"),
        };

        let line = started.to_string();

        assert_eq!(line, "review   9fceb02  shop\\u{001B}[31m");
    }

    #[test]
    fn joined_commits_name_their_range_and_count() {
        let joined = Activity::CommitsJoined {
            job: JobId(12),
            target: Target::Range { base: SHA_A.parse().unwrap(), head: SHA_B.parse().unwrap() },
            commits: 3,
            worktree: PathBuf::from("/src/shop"),
        };

        assert_eq!(joined.to_string(), "joined   3 commits into 9fceb02..1b2e1d6  shop");
        assert_eq!(
            serde_json::to_string(&joined).unwrap(),
            format!(
                r#"{{"kind":"commits_joined","job":12,"target":"{SHA_A}..{SHA_B}","commits":3,"worktree":"/src/shop"}}"#
            )
        );
    }

    #[test]
    fn a_skipped_review_says_why_instead_of_what_it_found() {
        let skipped = |reason, unavailable: Vec<Unavailable>| {
            finished_with(ReviewSummary {
                skipped: 1,
                triage: crate::review::Triage::skipped(reason),
                context: ContextSummary { unavailable, ..ContextSummary::default() },
                ..ReviewSummary::default()
            })
        };
        let ignore_broken = Unavailable {
            source: Source::Diff,
            detail: "`.archerignore` ignores nothing, because line 2: unclosed `[`".to_owned(),
        };

        assert_eq!(
            skipped(NothingToReview::ProseOnly, Vec::new()),
            "skipped  nothing to review in 9fceb02: only prose changed"
        );
        assert_eq!(
            skipped(NothingToReview::WhitespaceOnly, Vec::new()),
            "skipped  nothing to review in 9fceb02: only whitespace changed"
        );
        assert_eq!(
            skipped(NothingToReview::NoReviewableLines, vec![ignore_broken]),
            "skipped  nothing to review in 9fceb02: no reviewable line changed; diff: \
             `.archerignore` ignores nothing, because line 2: unclosed `[`"
        );
    }

    #[test]
    fn a_finished_review_counts_what_it_found_on_one_line() {
        let finished = Activity::JobFinished {
            job: JobId(7),
            target: commit(SHA_A),
            outcome: Outcome::Done,
            summary: Some(Box::new(ReviewSummary {
                files: 3,
                calls: 1,
                inserted: 2,
                updated: 1,
                suppressed: 1,
                ..ReviewSummary::default()
            })),
        };

        assert_eq!(
            finished.to_string(),
            "found    2 new, 1 updated, 1 suppressed  in 9fceb02 (1 call)"
        );
    }

    #[test]
    fn a_finished_review_counts_the_findings_it_keeps_as_report_only() {
        let finished = Activity::JobFinished {
            job: JobId(7),
            target: commit(SHA_A),
            outcome: Outcome::Done,
            summary: Some(Box::new(ReviewSummary {
                calls: 1,
                inserted: 2,
                updated: 1,
                suppressed: 1,
                report_only: 2,
                ..ReviewSummary::default()
            })),
        };

        assert_eq!(
            finished.to_string(),
            "found    2 new, 1 updated (2 report only), 1 suppressed  in 9fceb02 (1 call)"
        );
    }

    #[test]
    fn a_finished_review_says_how_many_calls_the_cache_answered_and_failed() {
        let summary = ReviewSummary { calls: 3, cached: 2, ..ReviewSummary::default() };
        let failing = ReviewSummary { calls: 2, cache_errors: 1, ..ReviewSummary::default() };
        let failed = ReviewSummary { calls: 2, cached: 1, cache_errors: 2, ..failing.clone() };

        let hosted =
            ReviewSummary { calls: 1, cost_micros: Some(41_200), ..ReviewSummary::default() };
        assert_eq!(finished_with(summary), "found    nothing  in 9fceb02 (3 calls, 2 cached)");
        assert_eq!(finished_with(hosted), "found    nothing  in 9fceb02 (1 call, $0.05)");
        assert_eq!(finished_with(failing), "found    nothing  in 9fceb02 (2 calls, 1 cache error)");
        assert_eq!(
            finished_with(failed),
            "found    nothing  in 9fceb02 (2 calls, 1 cached, 2 cache errors)"
        );
    }

    fn summary_with_context(items: usize, dropped: usize, unavailable: &[&str]) -> ReviewSummary {
        ReviewSummary {
            files: 1,
            calls: 1,
            context: ContextSummary {
                items,
                dropped,
                unavailable: unavailable
                    .iter()
                    .map(|detail| Unavailable {
                        source: Source::StaticAnalysis,
                        detail: (*detail).to_owned(),
                    })
                    .collect(),
                left_out: Vec::new(),
            },
            ..ReviewSummary::default()
        }
    }

    fn finished_with(summary: ReviewSummary) -> String {
        Activity::JobFinished {
            job: JobId(7),
            target: commit(SHA_A),
            outcome: Outcome::Done,
            summary: Some(Box::new(summary)),
        }
        .to_string()
    }

    #[test]
    fn a_finished_review_says_how_much_context_it_read_and_the_first_source_it_could_not() {
        let not_trusted = "clippy was left out, because it runs code from this repository, \
                           which is not trusted; run `archer trust` to allow it";

        assert_eq!(
            finished_with(summary_with_context(23, 4, &[not_trusted, "semgrep was left out"])),
            "found    nothing  in 9fceb02 (1 call) with 23 items (4 left out); static_analysis: \
             clippy was left out, because it runs code from this repository, which is not \
             trusted; run `archer trust…"
        );
        assert_eq!(
            finished_with(summary_with_context(1, 0, &[])),
            "found    nothing  in 9fceb02 (1 call) with 1 item"
        );
    }

    #[test]
    fn a_finished_review_says_what_was_not_reviewed() {
        let passes = ReviewSummary { calls: 13, passes_not_reviewed: 2, ..Default::default() };
        let both = ReviewSummary { truncated: 1, passes_not_reviewed: 1, ..passes.clone() };

        assert_eq!(
            finished_with(passes),
            "found    nothing  in 9fceb02 (13 calls); not reviewed: 2 passes"
        );
        assert_eq!(
            finished_with(both),
            "found    nothing  in 9fceb02 (13 calls); not reviewed: 1 call too long for the \
             model, 1 pass"
        );
    }

    #[test]
    fn a_finished_review_escapes_what_it_could_not_read() {
        let line = finished_with(summary_with_context(2, 0, &["`.archerignore`\u{1b}[2J"]));

        assert_eq!(
            line,
            "found    nothing  in 9fceb02 (1 call) with 2 items; static_analysis: \
             `.archerignore`\\u{001B}[2J"
        );
    }

    #[test]
    fn a_finished_review_says_how_many_earlier_findings_it_closed_only_when_some_were() {
        let closed = |inserted, fixed, stale| ReviewSummary {
            calls: 2,
            inserted,
            fixed,
            stale,
            ..ReviewSummary::default()
        };
        let skipped = ReviewSummary {
            fixed: 2,
            stale: 1,
            triage: crate::review::Triage::skipped(NothingToReview::ProseOnly),
            ..ReviewSummary::default()
        };

        assert_eq!(finished_with(closed(1, 0, 0)), "found    1 new  in 9fceb02 (2 calls)");
        assert_eq!(finished_with(closed(1, 2, 0)), "found    1 new, 2 fixed  in 9fceb02 (2 calls)");
        assert_eq!(
            finished_with(closed(0, 2, 1)),
            "found    nothing, 2 fixed, 1 stale  in 9fceb02 (2 calls)"
        );
        assert_eq!(
            finished_with(skipped),
            "skipped  nothing to review in 9fceb02: only prose changed; 2 fixed, 1 stale"
        );
    }

    #[test]
    fn a_failed_review_says_why_and_when_it_is_tried_again_if_it_is() {
        let retried = Activity::JobFinished {
            job: JobId(7),
            target: Target::Range { base: SHA_A.parse().unwrap(), head: SHA_B.parse().unwrap() },
            outcome: Outcome::Retry {
                retry_at: Timestamp::from_millis(1_765_532_405_000),
                error: "the model server answered with HTTP status 500: \u{1b}[2J".to_owned(),
            },
            summary: None,
        };
        let failed = Activity::JobFinished {
            job: JobId(7),
            target: commit(SHA_A),
            outcome: Outcome::Failed { error: "the commit is gone".to_owned() },
            summary: None,
        };

        assert_eq!(
            retried.to_string(),
            "retry    9fceb02..1b2e1d6  failed, next try at 09:40:05Z: the model server answered \
             with HTTP status 500: \\u{001B}[2J"
        );
        assert_eq!(
            failed.to_string(),
            "failed   9fceb02  the review failed and will not be retried: the commit is gone"
        );
    }

    #[test]
    fn a_cancelled_review_says_why_there_is_nothing_to_review() {
        let cancelled = Activity::JobFinished {
            job: JobId(7),
            target: commit(SHA_A),
            outcome: Outcome::Cancelled { error: "the worktree is gone".to_owned() },
            summary: None,
        };

        assert_eq!(
            cancelled.to_string(),
            "skipped  nothing to review in 9fceb02: the worktree is gone"
        );
        assert!(
            serde_json::to_string(&cancelled)
                .unwrap()
                .contains(r#""outcome":{"state":"cancelled","error":"the worktree is gone"}"#)
        );
    }

    fn accepted(
        queued: usize,
        requeued: usize,
        merged: usize,
        already_reviewed: usize,
        cancelled: usize,
    ) -> String {
        Activity::EventAccepted {
            event: EventType::Commit,
            worktree: PathBuf::from("/src/shop"),
            queued,
            requeued,
            merged,
            already_reviewed,
            cancelled,
        }
        .to_string()
    }

    #[test]
    fn an_accepted_event_says_what_became_of_each_job() {
        assert_eq!(accepted(0, 0, 0, 0, 0), "commit   shop: nothing to queue");
        assert_eq!(accepted(1, 0, 0, 0, 0), "commit   shop: 1 queued");
        assert_eq!(accepted(0, 1, 0, 0, 0), "commit   shop: queued again");
        assert_eq!(accepted(0, 2, 0, 0, 0), "commit   shop: 2 queued again");
        assert_eq!(accepted(0, 0, 1, 0, 0), "commit   shop: joined the existing review");
        assert_eq!(accepted(0, 0, 2, 0, 0), "commit   shop: 2 joined existing reviews");
        assert_eq!(accepted(0, 0, 0, 1, 0), "commit   shop: already reviewed");
        assert_eq!(accepted(0, 0, 0, 3, 0), "commit   shop: 3 already reviewed");
        assert_eq!(accepted(0, 0, 0, 0, 2), "commit   shop: 2 cancelled");
        assert_eq!(
            accepted(2, 1, 1, 1, 1),
            "commit   shop: 2 queued, queued again, joined the existing review, already reviewed, \
             1 cancelled"
        );
    }

    #[test]
    fn json_of_an_accepted_event_carries_every_count() {
        let merged = Activity::EventAccepted {
            event: EventType::TurnEnd,
            worktree: PathBuf::from("/src/shop"),
            queued: 0,
            requeued: 0,
            merged: 1,
            already_reviewed: 0,
            cancelled: 0,
        };

        assert_eq!(
            serde_json::to_string(&merged).unwrap(),
            r#"{"kind":"event_accepted","event":"turn_end","worktree":"/src/shop","queued":0,"requeued":0,"merged":1,"already_reviewed":0,"cancelled":0}"#
        );
        assert_eq!(merged.json_version(), 2);
        assert_eq!(Activity::SnoozesReopened { count: 1 }.json_version(), 1);
    }

    #[test]
    fn json_carries_the_kind_plain_ids_and_unescaped_text() {
        let finished = Activity::JobFinished {
            job: JobId(7),
            target: commit(SHA_A),
            outcome: Outcome::Done,
            summary: Some(Box::new(ReviewSummary {
                files: 1,
                calls: 1,
                inserted: 2,
                ..Default::default()
            })),
        };
        let retried = Activity::JobFinished {
            job: JobId(8),
            target: commit(SHA_B),
            outcome: Outcome::Retry {
                retry_at: Timestamp::from_millis(1_765_532_405_000),
                error: "timeout".to_owned(),
            },
            summary: None,
        };

        assert_eq!(
            serde_json::to_string(&finished).unwrap(),
            format!(
                r#"{{"kind":"job_finished","job":7,"target":"{SHA_A}","outcome":{{"state":"done"}},"summary":{{"files":1,"skipped":0,"calls":1,"cached":0,"cache_errors":0,"inserted":2,"updated":0,"suppressed":0,"report_only":0,"merged":0,"dropped":0,"refuted":0,"fixed":0,"stale":0,"truncated":0,"passes_not_reviewed":0,"context":{{"items":0,"dropped":0,"unavailable":[],"left_out":[]}},"triage":{{"skip":null,"tags":[],"risk":0}}}}}}"#
            )
        );
        assert_eq!(
            serde_json::to_string(&retried).unwrap(),
            format!(
                r#"{{"kind":"job_finished","job":8,"target":"{SHA_B}","outcome":{{"state":"retry","retry_at":1765532405000,"error":"timeout"}},"summary":null}}"#
            )
        );
        assert_eq!(retried.json_version(), 2);
    }

    #[test]
    fn a_review_cut_by_its_time_budget_says_what_was_not_done_in_its_line_and_json() {
        let cut = |calls, whole_change, not_refuted| ReviewSummary {
            files: 2,
            calls: 4,
            inserted: 1,
            out_of_time: OutOfTime { calls, whole_change, not_refuted },
            ..summary_with_context(9, 0, &["semgrep was left out"])
        };
        let both = Activity::JobFinished {
            job: JobId(7),
            target: commit(SHA_A),
            outcome: Outcome::Done,
            summary: Some(Box::new(cut(3, true, 2))),
        };

        assert_eq!(
            finished_with(cut(1, false, 0)),
            "found    1 new  in 9fceb02 (4 calls) with 9 items; out of time: 1 call cut; \
             static_analysis: semgrep was left out"
        );
        assert_eq!(
            finished_with(cut(0, true, 0)),
            "found    1 new  in 9fceb02 (4 calls) with 9 items; out of time: whole-change pass \
             skipped; static_analysis: semgrep was left out"
        );
        assert_eq!(
            both.to_string(),
            "found    1 new  in 9fceb02 (4 calls) with 9 items; out of time: 3 calls cut, \
             whole-change pass skipped, 2 findings not refuted; static_analysis: semgrep was left \
             out"
        );
        assert_eq!(
            finished_with(cut(0, false, 1)),
            "found    1 new  in 9fceb02 (4 calls) with 9 items; out of time: 1 finding not \
             refuted; static_analysis: semgrep was left out"
        );
        let json: serde_json::Value = serde_json::to_value(&both).unwrap();
        assert_eq!(
            json["summary"]["out_of_time"],
            serde_json::json!({"calls": 3, "whole_change": true, "not_refuted": 2})
        );
    }

    #[test]
    fn a_pruned_index_says_how_many_files_on_one_line() {
        assert_eq!(
            Activity::IndexPruned { files: 1204 }.to_string(),
            "pruned   the code index: 1,204 files unused for 30 days"
        );
        assert_eq!(
            Activity::IndexPruned { files: 1 }.to_string(),
            "pruned   the code index: 1 file unused for 30 days"
        );
        assert_eq!(
            serde_json::to_string(&Activity::IndexPruned { files: 1204 }).unwrap(),
            r#"{"kind":"index_pruned","files":1204}"#
        );
    }

    #[test]
    fn a_failed_prune_is_a_warning_that_escapes_its_detail() {
        let failed = Activity::IndexPruneFailed { detail: "disk I/O error\u{1b}[2J".to_owned() };

        assert_eq!(
            failed.to_string(),
            "warning  could not prune the code index: disk I/O error\\u{001B}[2J; it is tried \
             again in a day"
        );
        let failed = Activity::CallCachePruneFailed { detail: "disk full\u{1b}[2J".to_owned() };
        assert_eq!(
            failed.to_string(),
            "warning  could not prune the call cache: disk full\\u{001B}[2J; it is tried again \
             in a day"
        );
        assert_eq!(
            serde_json::to_string(&failed).unwrap(),
            r#"{"kind":"call_cache_prune_failed","detail":"disk full\u001b[2J"}"#
        );
    }

    #[test]
    fn calls_not_kept_names_the_job_and_escapes_why() {
        let unkept =
            Activity::CallsNotKept { job: JobId(12), detail: "disk full\u{1b}[2J".to_owned() };

        assert_eq!(
            unkept.to_string(),
            "warning  could not keep the model calls of job 12, whose review failed: disk \
             full\\u{001B}[2J"
        );
        assert_eq!(
            serde_json::to_string(&unkept).unwrap(),
            r#"{"kind":"calls_not_kept","job":12,"detail":"disk full\u001b[2J"}"#
        );
    }

    #[test]
    fn findings_closed_names_them_and_why_up_to_a_few() {
        let ids = |numbers: std::ops::Range<i64>| numbers.map(FindingId).collect::<Vec<_>>();
        let closed = |fixed, stale| Activity::FindingsClosed { job: JobId(7), fixed, stale };

        for (activity, line) in [
            (closed(ids(12..13), vec![]), "closed   #12: the code it quotes is gone"),
            (
                closed(ids(1..9), ids(9..10)),
                "closed   #1, #2, #3, #4, #5 and 3 more: the code they quote is gone; \
                 #9: its file was deleted",
            ),
            (closed(vec![], ids(3..5)), "closed   #3, #4: their files were deleted"),
        ] {
            assert_eq!(activity.to_string(), line);
        }
        assert_eq!(
            serde_json::to_string(&closed(ids(1..3), vec![])).unwrap(),
            r#"{"kind":"findings_closed","job":7,"fixed":[1,2],"stale":[]}"#
        );
    }

    #[test]
    fn findings_not_closed_names_the_job_and_escapes_why() {
        let unclosed = Activity::FindingsNotClosed {
            job: JobId(12),
            detail: "git failed\u{1b}[2J".to_owned(),
        };

        assert_eq!(
            unclosed.to_string(),
            "warning  could not check every earlier finding after job 12: git failed\\u{001B}[2J"
        );
        assert_eq!(
            serde_json::to_string(&unclosed).unwrap(),
            r#"{"kind":"findings_not_closed","job":12,"detail":"git failed\u001b[2J"}"#
        );
    }

    #[test]
    fn a_notification_names_its_finding_how_many_more_and_the_repository() {
        let notified = |more| Activity::Notified {
            job: JobId(12),
            finding: FindingId(43),
            more,
            worktree: PathBuf::from("/src/shop"),
        };

        assert_eq!(notified(0).to_string(), "notify   critical finding #43 in shop");
        assert_eq!(notified(2).to_string(), "notify   critical finding #43 and 2 more in shop");
        assert_eq!(
            serde_json::to_string(&notified(2)).unwrap(),
            r#"{"kind":"notified","job":12,"finding":43,"more":2,"worktree":"/src/shop"}"#
        );
    }

    #[test]
    fn a_notification_that_failed_or_cannot_be_shown_says_why() {
        let failed = Activity::NotificationFailed {
            job: JobId(12),
            detail: "notify-send failed: exit status: 1: no bus\u{1b}[2J".to_owned(),
        };
        let unavailable = Activity::NotificationsUnavailable {
            detail: "osascript is not installed, or not on PATH".to_owned(),
        };

        assert_eq!(
            failed.to_string(),
            "warning  could not show the desktop notification of job 12: notify-send failed: \
             exit status: 1: no bus\\u{001B}[2J"
        );
        assert_eq!(
            unavailable.to_string(),
            "notify   desktop notifications cannot be shown: osascript is not installed, or not \
             on PATH"
        );
        assert_eq!(
            serde_json::to_string(&failed).unwrap(),
            r#"{"kind":"notification_failed","job":12,"detail":"notify-send failed: exit status: 1: no bus\u001b[2J"}"#
        );
        assert_eq!(
            serde_json::to_string(&unavailable).unwrap(),
            r#"{"kind":"notifications_unavailable","detail":"osascript is not installed, or not on PATH"}"#
        );
    }

    #[test]
    fn a_request_check_says_what_it_compared_found_and_cost() {
        let checked = |commits, gaps, cost_micros| {
            let worktree = "/src/shop".into();
            Activity::RequestChecked { worktree, commits, gaps, cost_micros }.to_string()
        };

        assert_eq!(
            checked(1, 0, Some(80_001)),
            "request  1 commit in shop: no gap from what you asked ($0.09)"
        );
        assert_eq!(
            checked(3, 1, None),
            "request  3 commits in shop: 1 gap from what you asked; `archer gaps` shows it"
        );
        assert_eq!(
            checked(3, 2, Some(1_230_000)),
            "request  3 commits in shop: 2 gaps from what you asked; `archer gaps` shows them \
             ($1.23)"
        );
    }

    #[test]
    fn a_git_note_that_could_not_be_written_says_why() {
        let failed = Activity::GitNoteFailed {
            job: JobId(12),
            detail: "Unable to create '/src/shop\u{1b}[2J/.git/refs/notes/archer.lock'".to_owned(),
        };

        assert_eq!(
            failed.to_string(),
            "warning  could not write the git note of job 12: Unable to create \
             '/src/shop\\u{001B}[2J/.git/refs/notes/archer.lock'"
        );
        assert_eq!(
            serde_json::to_string(&failed).unwrap(),
            r#"{"kind":"git_note_failed","job":12,"detail":"Unable to create '/src/shop\u001b[2J/.git/refs/notes/archer.lock'"}"#
        );
    }

    #[test]
    fn json_keeps_text_as_it_is() {
        let unavailable = Activity::ModelUnavailable {
            error: ModelError::InvalidResponse { detail: "down\n".to_owned() },
        };

        assert_eq!(
            serde_json::to_string(&unavailable).unwrap(),
            r#"{"kind":"model_unavailable","detail":"the model server sent a response Archer cannot read: down\n"}"#
        );
    }
}
