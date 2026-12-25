//! Findings: fingerprints, storage, lifecycle transitions, verdicts and deliveries.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::fmt;
use std::ops::RangeInclusive;
use std::path::PathBuf;
use std::rc::Rc;
use std::str::FromStr;

use rusqlite::types::{FromSql, Value};
use rusqlite::vtab::array::Array;
use rusqlite::{Connection, OptionalExtension, Row, ToSql, Transaction, params};
use serde::{Deserialize, Deserializer, Serialize, Serializer};

use crate::agent::Agent;
use crate::closed_set;
use crate::closed_set::UnknownValue;
use crate::escape;
use crate::git::CommitId;
use crate::number;
use crate::queue::{JobId, RepoId, Target};
use crate::review::evidence_overlaps;
use crate::store::{Store, StoreError};
use crate::time::Timestamp;

const FINDING_QUERY: &str = "
    SELECT f.id, f.repo_id, f.fingerprint, f.job_id, f.commit_sha, f.path, f.line_start,
           f.line_end, f.pass, f.category, f.severity, f.confidence, f.title, f.body, f.evidence,
           f.model, f.prompt_version, f.state, f.gate, f.dictated, f.snoozed_until, f.created_at,
           f.updated_at, j.worktree
    FROM findings f JOIN jobs j ON j.id = f.job_id";

/// A finding in the database.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
#[serde(transparent)]
pub struct FindingId(pub(crate) i64);

impl fmt::Display for FindingId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}

impl FromStr for FindingId {
    type Err = InvalidFindingId;

    /// Parses an id written in decimal digits, such as `43`.
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let digits_only = !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
        s.parse::<i64>()
            .ok()
            .filter(|&id| digits_only && id >= 1)
            .map(FindingId)
            .ok_or_else(|| InvalidFindingId(escape::for_display(s).into_owned()))
    }
}

/// Text that is not a finding id.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("`{0}` is not a finding id; ids are whole numbers from 1, such as 43")]
pub struct InvalidFindingId(String);

closed_set! {
    /// How much harm the defect a finding describes could do. Ordered from least to most.
    #[derive(PartialOrd, Ord)]
    Severity as "severity" {
        /// Worth fixing when convenient.
        Low = "low",
        /// Should be fixed before the change ships.
        Medium = "medium",
        /// Breaks behaviour that matters.
        High = "high",
        /// Loses data, money or security.
        Critical = "critical",
    }
}

closed_set! {
    /// What kind of defect a finding describes.
    Category as "category" {
        /// The code computes the wrong result.
        Logic = "logic",
        /// An error is ignored, lost or mishandled.
        ErrorHandling = "error_handling",
        /// A resource is not released.
        ResourceLeak = "resource_leak",
        /// A function breaks what its callers rely on.
        Contract = "contract",
        /// A vulnerability.
        Security = "security",
        /// The change does not do what its author was asked to do.
        Intent = "intent",
        /// Changed behaviour that no test covers.
        TestGap = "test_gap",
        /// A violation of the project's own rules.
        Rule = "rule",
    }
}

impl Category {
    /// Every category, the one a merged finding takes first: of the categories its reports
    /// gave, the earliest here.
    pub(crate) const PRECEDENCE: [Category; Category::ALL.len()] = [
        Category::Security,
        Category::Intent,
        Category::ErrorHandling,
        Category::ResourceLeak,
        Category::Contract,
        Category::Logic,
        Category::TestGap,
        Category::Rule,
    ];
}

closed_set! {
    /// The review pass that produced a finding.
    Pass as "pass" {
        /// Looks for code that does the wrong thing.
        Correctness = "correctness",
        /// Looks for vulnerabilities.
        Security = "security",
        /// Looks for code that contradicts what its author was asked to do.
        Intent = "intent",
        /// Looks across the whole change for what one chunk cannot show.
        WholeChange = "whole_change",
        /// Looks for every defect at once, with the hosted model.
        Hosted = "hosted",
    }
}

closed_set! {
    /// Where a finding is in its lifecycle.
    State as "state" {
        /// Found and not yet sent to anyone.
        Open = "open",
        /// Sent to at least one agent session.
        Delivered = "delivered",
        /// Marked as a real defect.
        Accepted = "accepted",
        /// Resolved as fixed. Final.
        Fixed = "fixed",
        /// Marked as not a defect. Final, except that the user may accept it.
        Rejected = "rejected",
        /// Hidden until `snoozed_until`, then open again.
        Snoozed = "snoozed",
        /// Its file was deleted, or nobody acted on it in time. Final.
        Stale = "stale",
    }
}

closed_set! {
    /// A judgement on a finding, recorded in its verdict history.
    Verdict as "verdict" {
        /// The finding is a real defect.
        Accepted = "accepted",
        /// The finding is not a defect.
        Rejected = "rejected",
        /// The defect has been fixed.
        Fixed = "fixed",
    }
}

closed_set! {
    /// Whether a finding is pushed into an agent's session or only listed.
    Gate as "gate" {
        /// Pushed into the sessions of agents working in its worktree.
        Deliver = "deliver",
        /// Listed by `archer findings`, never pushed into a session.
        Report = "report",
    }
}

impl Gate {
    /// The gate of a finding of `severity` and `confidence`: `deliver` when it reaches both
    /// minimums of `threshold`.
    #[must_use]
    pub fn decide(severity: Severity, confidence: f64, threshold: Threshold) -> Gate {
        let confident = confidence + CONFIDENCE_SLACK >= threshold.min_confidence.get();
        if severity >= threshold.min_severity && confident { Gate::Deliver } else { Gate::Report }
    }
}

/// How far under its minimum a confidence may be and still reach it, so that a confidence
/// raised by a sum such as 0.7 + 0.1, just under 0.8 in floating point, counts as 0.8.
const CONFIDENCE_SLACK: f64 = 1e-9;

/// The longest reason a verdict takes, in characters.
pub const MAX_REASON_CHARS: usize = 2_000;

/// Whether a verdict's reason may hold `c`: any character but a control character other
/// than newline and tab, so that a reason read back never moves the cursor or rings a bell.
#[must_use]
pub fn is_allowed_in_reason(c: char) -> bool {
    !c.is_control() || c == '\n' || c == '\t'
}

/// What a finding needs to be pushed into an agent's session rather than only listed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Threshold {
    /// The least severity delivered, `delivery.min_severity`.
    pub min_severity: Severity,
    /// The least confidence delivered, `delivery.min_confidence`.
    pub min_confidence: MinConfidence,
}

impl Threshold {
    /// The minimums when no config file sets them.
    pub const DEFAULT: Threshold =
        Threshold { min_severity: Severity::Medium, min_confidence: MinConfidence::DEFAULT };
}

/// The least confidence a finding needs to be delivered: a number from 0 to 1. A lower one
/// delivers more of the real defects and more false findings.
#[derive(Debug, Clone, Copy, PartialEq, PartialOrd)]
pub struct MinConfidence(f64);

// Never NaN: every value is in `MinConfidence::RANGE`.
impl Eq for MinConfidence {}

impl MinConfidence {
    /// Every value it may take.
    const RANGE: RangeInclusive<f64> = 0.0..=1.0;

    /// `delivery.min_confidence` by default: a finding more likely to be real than not, as a
    /// confidence is calibrated to say, is delivered.
    pub(crate) const DEFAULT: MinConfidence = MinConfidence(0.5);

    /// The confidence itself.
    #[must_use]
    pub fn get(self) -> f64 {
        self.0
    }
}

impl TryFrom<f64> for MinConfidence {
    type Error = InvalidMinConfidence;

    fn try_from(value: f64) -> Result<Self, Self::Error> {
        if MinConfidence::RANGE.contains(&value) {
            Ok(MinConfidence(value))
        } else {
            Err(InvalidMinConfidence(value))
        }
    }
}

impl fmt::Display for MinConfidence {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}

/// A number that is not a minimum confidence.
#[derive(Debug, Clone, Copy, PartialEq, thiserror::Error)]
#[error(
    "{value} is not a minimum confidence; it must be between {} and {}",
    MinConfidence::RANGE.start(),
    MinConfidence::RANGE.end(),
    value = .0
)]
pub struct InvalidMinConfidence(f64);

impl State {
    /// States only [`reopen`] takes a finding out of. A fingerprint has at most one row
    /// outside them.
    const FINAL: [State; 2] = [State::Fixed, State::Stale];

    /// States a finding can be closed from: the live ones but [`State::Rejected`].
    pub(crate) const CLOSABLE: [State; 4] =
        [State::Open, State::Delivered, State::Snoozed, State::Accepted];
}

impl Verdict {
    /// The state a finding moves to when it gets this verdict.
    #[must_use]
    pub fn state(self) -> State {
        match self {
            Verdict::Accepted => State::Accepted,
            Verdict::Rejected => State::Rejected,
            Verdict::Fixed => State::Fixed,
        }
    }

    /// The states `actor` may move a finding out of with this verdict.
    fn sources(self, actor: Actor) -> &'static [State] {
        match (self, actor) {
            (Verdict::Accepted, Actor::User) => {
                &[State::Open, State::Delivered, State::Snoozed, State::Rejected]
            }
            (Verdict::Accepted, _) => &[State::Open, State::Delivered, State::Snoozed],
            (Verdict::Rejected | Verdict::Fixed, _) => &State::CLOSABLE,
        }
    }
}

/// Who gave a verdict.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Actor {
    /// The person using Archer.
    User,
    /// Archer itself, such as when a finding's evidence disappears from its file.
    Archer,
    /// A coding agent.
    Agent(Agent),
}

impl Actor {
    /// The text stored in the database and used in JSON: `user`, `archer` or the agent name.
    #[must_use]
    const fn as_str(self) -> &'static str {
        match self {
            Actor::User => "user",
            Actor::Archer => "archer",
            Actor::Agent(agent) => agent.as_str(),
        }
    }
}

impl fmt::Display for Actor {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for Actor {
    type Err = UnknownValue;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "user" => Ok(Actor::User),
            "archer" => Ok(Actor::Archer),
            other => other.parse().map(Actor::Agent).map_err(|_| {
                let expected = ["user", "archer"].into_iter().chain(Agent::ALL.map(Agent::as_str));
                UnknownValue::new("actor", s, expected)
            }),
        }
    }
}

impl Serialize for Actor {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(self.as_str())
    }
}

impl<'de> Deserialize<'de> for Actor {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        String::deserialize(deserializer)?.parse().map_err(serde::de::Error::custom)
    }
}

/// What identifies a finding across reviews within one repository: a hash of its path and
/// evidence, which does not change when lines shift, or when passes disagree on its category.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize)]
#[serde(transparent)]
pub struct Fingerprint(String);

impl Fingerprint {
    const LEN: usize = 64;
    #[cfg(test)]
    const SHORT_LEN: usize = 12;

    /// The first 12 hex characters, for people to read.
    #[cfg(test)]
    #[must_use]
    fn short(&self) -> &str {
        &self.0[..Self::SHORT_LEN]
    }

    fn parse(hex: &str) -> Option<Fingerprint> {
        let is_lower_hex = hex.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'));
        (hex.len() == Self::LEN && is_lower_hex).then(|| Fingerprint(hex.to_owned()))
    }
}

impl fmt::Display for Fingerprint {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// The fingerprint of a finding at `path` that quotes `evidence`. Runs of whitespace in the
/// evidence count as one space, and leading and trailing whitespace is ignored.
#[must_use]
pub(crate) fn fingerprint(path: &str, evidence: &str) -> Fingerprint {
    let mut hasher = blake3::Hasher::new();
    hasher.update(b"archer-finding-v2\0");
    hasher.update(path.as_bytes());
    hasher.update(b"\0");
    hasher.update(normalize_evidence(evidence).as_bytes());
    Fingerprint(hasher.finalize().to_hex().to_string())
}

/// `evidence` with every run of whitespace, line breaks included, as one space, and none at
/// either end: the form in which two quotes of the same code are equal.
#[must_use]
pub fn normalize_evidence(evidence: &str) -> String {
    evidence.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// A finding produced by a review pass, before it is stored.
#[derive(Debug, Clone, PartialEq)]
pub struct NewFinding {
    /// The file, relative to the repository root, using `/`.
    pub path: String,
    /// The first line the finding is about, counting from 1.
    pub line_start: u32,
    /// The last line the finding is about.
    pub line_end: u32,
    /// The pass that produced it.
    pub pass: Pass,
    /// What kind of defect it describes.
    pub category: Category,
    /// How much harm the defect could do.
    pub severity: Severity,
    /// How sure the reviewer is, from 0 to 1.
    pub confidence: f64,
    /// A one-line summary.
    pub title: String,
    /// The explanation.
    pub body: String,
    /// The code the finding quotes, as it appears in the file.
    pub evidence: String,
}

/// What one pass reported about a finding: the finding as that pass worded it and grounding
/// placed it, before it was merged with the reports of others.
#[derive(Debug, Clone, PartialEq)]
pub struct Report {
    /// The finding as the pass reported it.
    pub(crate) finding: NewFinding,
    /// The prompt version of the pass.
    pub(crate) prompt_version: u32,
}

/// The review that produced a finding. The repository is the job's.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Origin {
    /// The job that ran the review.
    pub job: JobId,
    /// The commit the finding is in, or `None` for uncommitted changes.
    pub commit: Option<CommitId>,
    /// The exact model digest that produced it.
    pub model: String,
    /// The version of the prompt that produced it.
    pub prompt_version: u32,
}

/// What [`store`] did with a finding.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stored {
    /// Added it as a new open finding.
    Inserted(FindingId),
    /// Moved the existing live finding it is to the new location, job and severity.
    Updated(FindingId),
    /// Dropped it, because the finding it is was rejected.
    Suppressed(FindingId),
    /// Kept only its reports, on a finding another finding of the same review was stored as,
    /// which holds its fingerprint: the same code, quoted at another place.
    Folded(FindingId),
    /// Did not add it, because it is unlikely to be real and no live finding is the same.
    Unlikely,
}

/// Whether a lifecycle operation changed the finding.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Resolution {
    /// The finding moved to the requested state.
    Changed,
    /// The finding was already in the requested state, and nothing was written.
    Unchanged,
}

/// A stored finding. Serializes to the finding JSON that other programs read.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Finding {
    /// The finding.
    pub id: FindingId,
    /// What identifies it across reviews.
    pub fingerprint: Fingerprint,
    /// The worktree of the job that last reported it.
    pub worktree: PathBuf,
    /// The commit it was last found in, or `None` while only uncommitted changes have had it.
    #[serde(serialize_with = "serialize_commit")]
    pub commit: Option<CommitId>,
    /// The file, relative to the repository root.
    pub path: String,
    /// The first line it is about.
    pub line_start: u32,
    /// The last line it is about.
    pub line_end: u32,
    /// The pass that produced it.
    pub pass: Pass,
    /// What kind of defect it describes.
    pub category: Category,
    /// How much harm the defect could do.
    pub severity: Severity,
    /// How sure the reviewer is, from 0 to 1.
    pub confidence: f64,
    /// Where it is in its lifecycle.
    pub state: State,
    /// When a snoozed finding opens again; `None` unless it is snoozed.
    pub snoozed_until: Option<Timestamp>,
    /// Whether it is pushed into agents' sessions or only listed.
    pub gate: Gate,
    /// Whether a review ever found its title word for word in what it read, as a planted
    /// instruction would dictate it; it is then only listed, unless it was sent before.
    pub dictated: bool,
    /// A one-line summary.
    pub title: String,
    /// The explanation.
    pub body: String,
    /// The code it quotes.
    pub evidence: String,
    /// The exact model digest that produced it.
    pub model: String,
    /// When it was first stored.
    pub(crate) created_at: Timestamp,
    /// The repository it belongs to.
    #[serde(skip)]
    pub repo: RepoId,
    /// The job that last reported it.
    #[serde(skip)]
    pub job: JobId,
    /// The version of the prompt that produced it.
    #[serde(skip)]
    pub(crate) prompt_version: u32,
    /// When it last changed.
    #[serde(skip)]
    pub(crate) updated_at: Timestamp,
}

/// Which findings [`list`] returns.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Filter {
    /// Only this repository's findings, or every repository's when `None`.
    pub repo: Option<RepoId>,
    /// Only findings in these states, or in every state but `fixed` and `stale` when empty.
    pub states: Vec<State>,
    /// At most this many findings, or all of them when `None`.
    pub limit: Option<u32>,
}

/// Why a finding operation failed.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum FindingError {
    /// The database failed.
    #[error(transparent)]
    Store(#[from] StoreError),

    /// No finding has this id.
    #[error("there is no finding {0} in the database; check the id")]
    NotFound(FindingId),

    /// No job has this id, so a finding cannot be stored for it.
    #[error(
        "there is no job {0} in the database, so its finding was not stored; check the id with \
         `archer status`"
    )]
    UnknownJob(JobId),

    /// The lifecycle does not allow this change.
    #[error(
        "finding {id} is {from} and cannot become {to}; the allowed changes are listed under \
         Lifecycle in docs/data-model.md"
    )]
    IllegalTransition {
        /// The finding.
        id: FindingId,
        /// The state it is in.
        from: State,
        /// The state it was to move to.
        to: State,
    },

    /// Someone other than the user tried to accept a rejected finding.
    #[error("finding {id} was rejected, and only the user can accept it again; ask the user")]
    OnlyUserMayOverride {
        /// The finding.
        id: FindingId,
    },

    /// A closed finding cannot be accepted again, because a live one is about the same code.
    #[error("finding {id} cannot be accepted again, because finding {live} is about the same code")]
    ReportedAgain {
        /// The closed finding.
        id: FindingId,
        /// The live one.
        live: FindingId,
    },

    /// The input describing a finding or a change to one is not valid.
    #[error("invalid finding: {detail}")]
    InvalidFinding {
        /// What is wrong, with control characters escaped.
        detail: String,
    },

    /// A finding row holds a value this version of Archer cannot read.
    #[error(
        "finding {id} in the database is malformed ({detail}); it was written by another \
         version of Archer or edited by hand"
    )]
    InvalidRow {
        /// The finding.
        id: FindingId,
        /// What is wrong with it, with control characters escaped.
        detail: String,
    },
}

/// Stores a finding from a review, with what each pass that found it reported, as one
/// transaction.
///
/// A finding is the same as a live finding of the repository that holds the fingerprint of
/// its evidence, or of a report's, so a finding worded by another pass than last time is
/// still the same. If that finding was rejected, nothing is written. Otherwise it moves to
/// this review's location, job, commit, severity and confidence; with no such finding, the
/// finding is added as open. Its gate is `deliver` when its severity and confidence reach
/// the `threshold` and it was never dictated, and stays `deliver` once it has been delivered
/// to a session.
///
/// # Errors
///
/// [`FindingError::InvalidFinding`] if the finding or a report is not valid,
/// [`FindingError::UnknownJob`] if the origin's job does not exist, or another error if the
/// database fails.
pub fn store(
    store: &mut Store,
    origin: &Origin,
    finding: &NewFinding,
    reports: &[Report],
    threshold: Threshold,
    now: Timestamp,
) -> Result<Stored, FindingError> {
    let reported = Reported {
        origin,
        finding,
        reports,
        threshold,
        refuted: false,
        dictated: false,
        unlikely: false,
        now,
    };
    let stored =
        store.write_unless_refused(|tx| Ok(store_in(tx, &reported, &mut Taken::new())?))?;
    Ok(stored?.stored)
}

/// Refuses `finding` if it, or one of the `reports` it was merged from, is not valid.
///
/// # Errors
///
/// [`FindingError::InvalidFinding`], naming what is wrong.
pub(crate) fn validate_reported(
    finding: &NewFinding,
    reports: &[Report],
) -> Result<(), FindingError> {
    let reported = reports.iter().map(|report| &report.finding);
    std::iter::once(finding)
        .chain(reported)
        .try_for_each(validate)
        .map_err(|detail| invalid(&detail))
}

/// A finding a review reported, and what storing it needs.
pub(crate) struct Reported<'a> {
    pub(crate) origin: &'a Origin,
    pub(crate) finding: &'a NewFinding,
    pub(crate) reports: &'a [Report],
    pub(crate) threshold: Threshold,
    /// Whether a refutation found code that prevents it, so that this review only reports it.
    pub(crate) refuted: bool,
    /// Whether what the review read dictated its wording, its title or a long run of its
    /// body, so that it is only reported, on this review and every later one.
    pub(crate) dictated: bool,
    /// Whether it is too unlikely to be real to be added as a finding.
    pub(crate) unlikely: bool,
    pub(crate) now: Timestamp,
}

impl Reported<'_> {
    /// The finding as the gate weighs it, on its own.
    pub(crate) fn claim(&self) -> Claim {
        let report_only = self.refuted || self.dictated;
        Claim::weigh(self.finding.severity, self.finding.confidence, report_only, self.threshold)
    }
}

/// One finding of a review as the gate weighs it, on its own.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct Claim {
    pub(crate) severity: Severity,
    pub(crate) confidence: f64,
    pub(crate) report_only: bool,
    /// Whether the gate delivers it: not report-only, and both minimums reached.
    pub(crate) delivers: bool,
}

impl Claim {
    pub(crate) fn weigh(
        severity: Severity,
        confidence: f64,
        report_only: bool,
        threshold: Threshold,
    ) -> Claim {
        let delivers =
            !report_only && Gate::decide(severity, confidence, threshold) == Gate::Deliver;
        Claim { severity, confidence, report_only, delivers }
    }

    /// The gate of a row that keeps it.
    fn gate(self) -> Gate {
        if self.delivers { Gate::Deliver } else { Gate::Report }
    }

    /// Whether a row that holds both keeps `self` over `other`: one the gate delivers first,
    /// then one that is not report-only. Of two the gate delivers, the more severe, then the
    /// more confident; of two it does not, the more confident, then the more severe, as a
    /// merge keeps them. On a tie the row keeps the one it has.
    pub(crate) fn outranks(&self, other: &Claim) -> bool {
        let gated = |claim: &Claim| (claim.delivers, !claim.report_only);
        let severity = self.severity.cmp(&other.severity);
        let confidence = self.confidence.total_cmp(&other.confidence);
        let strength =
            if self.delivers { severity.then(confidence) } else { confidence.then(severity) };
        gated(self).cmp(&gated(other)).then(strength).is_gt()
    }
}

/// The rows a review has stored so far, each with the claim it keeps: whose severity and
/// confidence it holds, which decides its gate, and whose wording it reads as.
pub(crate) type Taken = HashMap<FindingId, Claim>;

/// What [`store_in`] did with a finding.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct StoredIn {
    /// Where it went.
    pub(crate) stored: Stored,
    /// Whether the row it went to now keeps its claim, so that its severity and confidence
    /// are the finding's.
    pub(crate) took_claim: bool,
}

/// Stores `reported` in the transaction `tx`.
///
/// It is the same finding as each live finding of the repository that holds the fingerprint
/// of its own evidence or of a report's, as its own or as one it was reported under before
/// (`finding_fingerprints`), so a finding worded by another pass than last time is still the
/// same. If one of them was rejected, nothing is written. Otherwise the first of them not in
/// `taken`, the rows this review already stored, moves to this review's location, job,
/// commit, severity and confidence, preferring one on the finding's lines, then the oldest.
/// With none, the finding is added as open, unless a row in `taken` holds its own
/// fingerprint, which can hold only one live finding: then that row keeps its lines and
/// takes the finding's reports, and its wording when it keeps its claim. An `unlikely`
/// finding is never added, but still updates a live one it is the same as, so that what an
/// earlier review found likely is not delivered on its word. The row keeps the
/// fingerprints of the finding's own evidence and of the reports whose evidence overlaps it,
/// but not of a report merged only for its lines, which may be another defect; and each
/// pass's strongest report, by severity then confidence, for the row and the job.
///
/// A refusal is returned before this finding writes anything, but after what earlier calls
/// in `tx` wrote: the caller must roll `tx` back, as [`Store::write_unless_refused`] does.
///
/// A row is `dictated` when its wording, its title and body, came from a dictated finding,
/// and its gate is then `report`. A dictated finding only moves the row it is the same as,
/// to its location, job and commit, since its severity and confidence were chosen with its
/// planted title; a row sent to a session never takes its wording. Otherwise the `gate` is
/// `deliver` when the claim the row keeps is neither refuted nor dictated and reaches the
/// `threshold`, and stays `deliver` on a finding already sent. A row another finding is
/// folded into keeps the claim that outranks the other, as [`Claim::outranks`] decides, so
/// it is delivered only when one finding in it passes the gate on its own, and a
/// report-only finding neither hides one the review delivers nor lends it its values.
pub(crate) fn store_in(
    tx: &Connection,
    reported: &Reported<'_>,
    taken: &mut Taken,
) -> rusqlite::Result<Result<StoredIn, FindingError>> {
    let Reported { origin, finding, reports, .. } = *reported;
    if let Err(refusal) = validate_reported(finding, reports) {
        return Ok(Err(refusal));
    }
    let repo: Option<i64> = tx
        .query_row("SELECT repo_id FROM jobs WHERE id = ?1", [origin.job.0], |row| row.get(0))
        .optional()?;
    let Some(repo) = repo else {
        return Ok(Err(FindingError::UnknownJob(origin.job)));
    };
    let own = fingerprint(&finding.path, &finding.evidence);
    let prints: Vec<Fingerprint> = reports
        .iter()
        .map(|report| fingerprint(&report.finding.path, &report.finding.evidence))
        .chain([own.clone()])
        .collect();
    let matching = match live_with(tx, RepoId(repo), &prints)? {
        Ok(matching) => matching,
        Err(refusal) => return Ok(Err(refusal)),
    };
    if let Some(rejected) = matching.iter().find(|row| row.state == State::Rejected) {
        let stored = Stored::Suppressed(rejected.id);
        return Ok(Ok(StoredIn { stored, took_claim: false }));
    }
    let mut free = matching.iter().filter(|row| !taken.contains_key(&row.id));
    let on_its_lines = |row: &&LiveRow| {
        row.path == finding.path
            && row.line_start <= finding.line_end
            && finding.line_start <= row.line_end
    };
    let chosen = free.clone().find(on_its_lines).or_else(|| free.next());
    let (stored, kept, took_claim) = if let Some(row) = chosen {
        let (kept, took_claim) = update(tx, row, reported)?;
        (Stored::Updated(row.id), kept, took_claim)
    } else if let Some((holder, held)) = matching
        .iter()
        .filter(|row| row.fingerprint == own.0)
        .find_map(|row| Some((row.id, *taken.get(&row.id)?)))
    {
        let (kept, took_claim) = fold(tx, holder, reported, held)?;
        (Stored::Folded(holder), kept, took_claim)
    } else if reported.unlikely {
        return Ok(Ok(StoredIn { stored: Stored::Unlikely, took_claim: false }));
    } else {
        let claim = reported.claim();
        let id = insert_open(tx, RepoId(repo), &own, reported, claim.gate())?;
        (Stored::Inserted(id), claim, true)
    };
    let (Stored::Inserted(id) | Stored::Updated(id) | Stored::Folded(id)) = stored else {
        return Ok(Ok(StoredIn { stored, took_claim: false }));
    };
    taken.insert(id, kept);
    let mut keep_print = tx.prepare_cached(
        "INSERT OR IGNORE INTO finding_fingerprints (finding_id, fingerprint) VALUES (?1, ?2)",
    )?;
    let names_it = |report: &&Report| {
        report.finding.path == finding.path
            && evidence_overlaps(&report.finding.evidence, &finding.evidence)
    };
    let names = reports.iter().filter(names_it).map(|report| &report.finding);
    for named in names.chain([finding]) {
        keep_print.execute(params![id.0, fingerprint(&named.path, &named.evidence).0])?;
    }
    keep_reports(tx, id, origin.job, reports)?;
    Ok(Ok(StoredIn { stored, took_claim }))
}

/// Moves `row` to where `reported` was found, and returns the claim it keeps and whether
/// that is `reported`'s. A dictated finding only moves it; any other gives it its severity
/// and confidence and decides its gate again, the row's wording, and so whether it is
/// dictated, staying as they were. A finding seen again in uncommitted changes keeps the
/// commit it was found in.
fn update(
    tx: &Connection,
    row: &LiveRow,
    reported: &Reported<'_>,
) -> rusqlite::Result<(Claim, bool)> {
    let Reported { origin, finding, threshold, refuted, dictated, now, .. } = *reported;
    tx.execute(
        "UPDATE findings
         SET path = ?2, line_start = ?3, line_end = ?4, job_id = ?5,
             commit_sha = coalesce(?6, commit_sha), updated_at = ?7
         WHERE id = ?1",
        params![
            row.id.0,
            finding.path,
            finding.line_start,
            finding.line_end,
            origin.job.0,
            origin.commit.as_ref().map(CommitId::as_str),
            now.as_millis(),
        ],
    )?;
    if dictated {
        return Ok((row.claim, false));
    }
    let kept =
        Claim::weigh(finding.severity, finding.confidence, refuted || row.dictated, threshold);
    tx.execute(
        "UPDATE findings
         SET severity = ?2, confidence = ?3,
             gate = CASE WHEN EXISTS (SELECT 1 FROM deliveries WHERE finding_id = ?1)
                         THEN ?4 ELSE ?5 END
         WHERE id = ?1",
        params![
            row.id.0,
            finding.severity.as_str(),
            finding.confidence,
            Gate::Deliver.as_str(),
            kept.gate().as_str(),
        ],
    )?;
    Ok((kept, true))
}

/// Folds `reported` into `holder`, a row of the review that keeps the claim `held`, and
/// returns the claim it keeps then and whether that is `reported`'s: the one that outranks
/// the other, except that a row sent to a session never takes a dictated finding's wording.
fn fold(
    tx: &Connection,
    holder: FindingId,
    reported: &Reported<'_>,
    held: Claim,
) -> rusqlite::Result<(Claim, bool)> {
    let claim = reported.claim();
    let outranks = claim.outranks(&held) && !(reported.dictated && was_sent(tx, holder)?);
    if outranks {
        take_claim(tx, holder, reported)?;
    }
    let kept = if outranks { claim } else { held };
    tx.execute(
        "UPDATE findings
         SET updated_at = ?2,
             gate = CASE WHEN EXISTS (SELECT 1 FROM deliveries WHERE finding_id = ?1)
                         THEN ?3 ELSE ?4 END
         WHERE id = ?1",
        params![holder.0, reported.now.as_millis(), Gate::Deliver.as_str(), kept.gate().as_str()],
    )?;
    Ok((kept, outranks))
}

/// Whether the finding `id` was ever sent to a session.
fn was_sent(tx: &Connection, id: FindingId) -> rusqlite::Result<bool> {
    tx.query_row("SELECT EXISTS (SELECT 1 FROM deliveries WHERE finding_id = ?1)", [id.0], |row| {
        row.get(0)
    })
}

/// Makes the row `id` say what `reported` claims, so that it reads as that one claim: its
/// severity, confidence, pass, category, title, body and prompt version, and whether that
/// wording is `dictated`. Its lines stay the row's.
fn take_claim(tx: &Connection, id: FindingId, reported: &Reported<'_>) -> rusqlite::Result<()> {
    let Reported { origin, finding, dictated, .. } = *reported;
    tx.execute(
        "UPDATE findings
         SET severity = ?2, confidence = ?3, pass = ?4, category = ?5, title = ?6, body = ?7,
             prompt_version = ?8, dictated = ?9
         WHERE id = ?1",
        params![
            id.0,
            finding.severity.as_str(),
            finding.confidence,
            finding.pass.as_str(),
            finding.category.as_str(),
            finding.title,
            finding.body,
            origin.prompt_version,
            dictated,
        ],
    )?;
    Ok(())
}

/// Adds `reported` to `repo` as a new open finding whose fingerprint is `own`.
fn insert_open(
    tx: &Connection,
    repo: RepoId,
    own: &Fingerprint,
    reported: &Reported<'_>,
    gate: Gate,
) -> rusqlite::Result<FindingId> {
    let Reported { origin, finding, dictated, now, .. } = *reported;
    tx.query_row(
        "INSERT INTO findings (repo_id, fingerprint, job_id, commit_sha, path, line_start,
                               line_end, pass, category, severity, confidence, title, body,
                               evidence, model, prompt_version, state, gate, dictated,
                               created_at, updated_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, 'open',
                 ?17, ?19, ?18, ?18)
         RETURNING id",
        params![
            repo.0,
            own.0,
            origin.job.0,
            origin.commit.as_ref().map(CommitId::as_str),
            finding.path,
            finding.line_start,
            finding.line_end,
            finding.pass.as_str(),
            finding.category.as_str(),
            finding.severity.as_str(),
            finding.confidence,
            finding.title,
            finding.body,
            finding.evidence,
            origin.model,
            origin.prompt_version,
            gate.as_str(),
            now.as_millis(),
            dictated,
        ],
        |row| row.get(0).map(FindingId),
    )
}

/// The fingerprints among `prints` under which a rejected finding of `repo` was reported, as
/// its own or as one it was reported under before.
///
/// # Errors
///
/// Fails if the database fails.
pub(crate) fn rejected_among(
    tx: &Connection,
    repo: RepoId,
    prints: &[Fingerprint],
) -> rusqlite::Result<HashSet<Fingerprint>> {
    let prints: Array = Rc::new(prints.iter().map(|print| Value::from(print.0.clone())).collect());
    let mut statement = tx.prepare_cached(&format!(
        "SELECT f.fingerprint FROM findings f
         WHERE f.repo_id = ?1 AND f.state = '{rejected}' AND f.fingerprint IN rarray(?2)
         UNION
         SELECT k.fingerprint FROM finding_fingerprints k JOIN findings f ON f.id = k.finding_id
         WHERE f.repo_id = ?1 AND f.state = '{rejected}' AND k.fingerprint IN rarray(?2)",
        rejected = State::Rejected
    ))?;
    let rows = statement.query_map((repo.0, prints), |row| row.get::<_, String>(0))?;
    rows.map(|print| print.map(Fingerprint)).collect()
}

/// A live finding a stored finding may be.
struct LiveRow {
    id: FindingId,
    state: State,
    dictated: bool,
    /// The claim its own wording and values make, which delivers exactly when its gate does.
    claim: Claim,
    fingerprint: String,
    path: String,
    line_start: u32,
    line_end: u32,
}

/// The live findings of `repo` that hold one of `prints`, as their own or as one they were
/// reported under, oldest first, or the first whose state cannot be read.
fn live_with(
    tx: &Connection,
    repo: RepoId,
    prints: &[Fingerprint],
) -> rusqlite::Result<Result<Vec<LiveRow>, FindingError>> {
    let prints: Array = Rc::new(prints.iter().map(|print| Value::from(print.0.clone())).collect());
    let mut statement = tx.prepare_cached(&format!(
        "SELECT id, state, dictated, fingerprint, path, line_start, line_end, severity,
                confidence, gate
         FROM findings
         WHERE repo_id = ?1 AND state NOT IN ({})
           AND (fingerprint IN rarray(?2)
                OR id IN (SELECT finding_id FROM finding_fingerprints
                          WHERE fingerprint IN rarray(?2)))
         ORDER BY id",
        sql_list(&State::FINAL)
    ))?;
    let rows = statement.query_map((repo.0, prints), |row| {
        Ok((
            FindingId(row.get(0)?),
            row.get::<_, String>(1)?,
            row.get::<_, bool>(2)?,
            row.get(3)?,
            row.get(4)?,
            row.get(5)?,
            row.get(6)?,
            row.get::<_, String>(7)?,
            row.get(8)?,
            row.get::<_, String>(9)?,
        ))
    })?;
    let mut live = Vec::new();
    for row in rows {
        let (
            id,
            state,
            dictated,
            fingerprint,
            path,
            line_start,
            line_end,
            severity,
            confidence,
            gate,
        ) = row?;
        let parsed = (state.parse::<State>(), severity.parse::<Severity>(), gate.parse::<Gate>());
        let (state, severity, gate) = match parsed {
            (Ok(state), Ok(severity), Ok(gate)) => (state, severity, gate),
            (Err(error), ..) | (_, Err(error), _) | (.., Err(error)) => {
                return Ok(Err(FindingError::InvalidRow { id, detail: error.to_string() }));
            }
        };
        let delivers = gate == Gate::Deliver;
        let claim = Claim { severity, confidence, report_only: dictated, delivers };
        live.push(LiveRow { id, state, dictated, claim, fingerprint, path, line_start, line_end });
    }
    Ok(Ok(live))
}

/// Keeps each pass's strongest report of `finding` in `job`, by severity then confidence. A
/// pass reports a finding twice when two calls that overlap, parts of one split file, find
/// it, or when two findings of one review land on one row.
fn keep_reports(
    tx: &Connection,
    finding: FindingId,
    job: JobId,
    reports: &[Report],
) -> rusqlite::Result<()> {
    let rank = |table: &str| {
        format!("({}, {table}.confidence)", severity_rank(&format!("{table}.severity")))
    };
    let mut keep = tx.prepare_cached(&format!(
        "INSERT INTO finding_reports (finding_id, job_id, pass, category, severity, confidence,
                                      title, prompt_version)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
         ON CONFLICT (finding_id, job_id, pass) DO UPDATE SET
             category = excluded.category, severity = excluded.severity,
             confidence = excluded.confidence, title = excluded.title,
             prompt_version = excluded.prompt_version
         WHERE {} > {}",
        rank("excluded"),
        rank("finding_reports")
    ))?;
    for Report { finding: reported, prompt_version } in reports {
        keep.execute(params![
            finding.0,
            job.0,
            reported.pass.as_str(),
            reported.category.as_str(),
            reported.severity.as_str(),
            reported.confidence,
            reported.title,
            prompt_version,
        ])?;
    }
    Ok(())
}

/// Records `actor`'s verdict on a finding and moves it to the matching state, following
/// the lifecycle. Only the user may accept a rejected finding, or one that Archer closed.
///
/// # Errors
///
/// [`FindingError::InvalidFinding`] if `reason` is empty, longer than
/// [`MAX_REASON_CHARS`] or holds a character [`is_allowed_in_reason`] refuses,
/// [`FindingError::NotFound`],
/// [`FindingError::IllegalTransition`], [`FindingError::OnlyUserMayOverride`] or
/// [`FindingError::ReportedAgain`] if the change is not allowed, or another error if the
/// database fails.
pub fn resolve(
    store: &mut Store,
    id: FindingId,
    verdict: Verdict,
    reason: &str,
    actor: Actor,
    session: Option<&str>,
    now: Timestamp,
) -> Result<Resolution, FindingError> {
    if reason.trim().is_empty() {
        return Err(invalid(&format!(
            "the {verdict} verdict on finding {id} has no reason; say why"
        )));
    }
    if reason.chars().count() > MAX_REASON_CHARS {
        return Err(invalid(&format!(
            "the reason for the {verdict} verdict on finding {id} is too long; shorten it to at \
             most {} characters",
            number::grouped(MAX_REASON_CHARS as u64)
        )));
    }
    if !reason.chars().all(is_allowed_in_reason) {
        return Err(invalid(&format!(
            "the reason for the {verdict} verdict on finding {id} holds a control character \
             other than newline and tab; take it out"
        )));
    }
    let to = verdict.state();
    let given = Given { verdict, reason, actor, session };
    if verdict == Verdict::Accepted
        && actor == Actor::User
        && let Some(reopened) = reopen(store, id, given, now)?
    {
        return Ok(reopened);
    }
    let refused = store.write(|tx| {
        let moved = move_to(tx, id, to, verdict.sources(actor), given, now)?;
        if moved { Ok(None) } else { Ok(Some(current_state(tx, id)?)) }
    })?;
    refused.map_or(Ok(Resolution::Changed), |state| refusal(id, state.as_deref(), to))
}

/// A verdict as it is recorded.
#[derive(Clone, Copy)]
struct Given<'a> {
    verdict: Verdict,
    reason: &'a str,
    actor: Actor,
    session: Option<&'a str>,
}

/// Moves finding `id` to `to` and records `given`, unless its state is not one of `sources`.
/// Returns whether it did.
fn move_to(
    tx: &Connection,
    id: FindingId,
    to: State,
    sources: &[State],
    given: Given<'_>,
    now: Timestamp,
) -> rusqlite::Result<bool> {
    let changed = tx.execute(
        &format!(
            "UPDATE findings SET state = ?2, snoozed_until = NULL, updated_at = ?3
             WHERE id = ?1 AND state IN ({})",
            sql_list(sources)
        ),
        params![id.0, to.as_str(), now.as_millis()],
    )?;
    if changed == 0 {
        return Ok(false);
    }
    let Given { verdict, reason, actor, session } = given;
    tx.execute(
        "INSERT INTO verdicts (finding_id, verdict, reason, actor, session, at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        params![id.0, verdict.as_str(), reason, actor.as_str(), session, now.as_millis()],
    )?;
    Ok(true)
}

/// Accepts a finding again that Archer closed, or returns `None` when it closed none with this
/// id. A finding is closed by Archer when it is `stale`, or `fixed` with a last verdict of
/// [`Actor::Archer`].
fn reopen(
    store: &mut Store,
    id: FindingId,
    given: Given<'_>,
    now: Timestamp,
) -> Result<Option<Resolution>, FindingError> {
    store.write(|tx| {
        let closed = tx
            .query_row(
                "SELECT repo_id, fingerprint FROM findings f
                 WHERE id = ?1 AND (state = ?2 OR (state = ?3 AND ?4 = (
                     SELECT actor FROM verdicts WHERE finding_id = f.id ORDER BY id DESC LIMIT 1
                 )))",
                params![id.0, State::Stale.as_str(), State::Fixed.as_str(), Actor::Archer.as_str()],
                |row| Ok((RepoId(row.get(0)?), Fingerprint(row.get(1)?))),
            )
            .optional()?;
        let Some((repo, own)) = closed else { return Ok(Ok(None)) };
        let mut prints = tx
            .prepare("SELECT fingerprint FROM finding_fingerprints WHERE finding_id = ?1")?
            .query_map([id.0], |row| Ok(Fingerprint(row.get(0)?)))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        prints.push(own);
        match live_with(tx, repo, &prints)? {
            Err(malformed) => return Ok(Err(malformed)),
            Ok(live) => {
                if let Some(live) = live.first() {
                    return Ok(Err(FindingError::ReportedAgain { id, live: live.id }));
                }
            }
        }
        move_to(tx, id, given.verdict.state(), &State::FINAL, given, now)?;
        Ok(Ok(Some(Resolution::Changed)))
    })?
}

/// Hides an open or delivered finding until `until`, or moves the end of a snoozed
/// finding's snooze to `until`.
///
/// # Errors
///
/// [`FindingError::InvalidFinding`] if `until` is not after `now`, [`FindingError::NotFound`],
/// [`FindingError::IllegalTransition`] if the finding is in another state, or another error
/// if the database fails.
pub fn snooze(
    store: &mut Store,
    id: FindingId,
    until: Timestamp,
    now: Timestamp,
) -> Result<Resolution, FindingError> {
    if until <= now {
        return Err(invalid(&format!(
            "finding {id} would be snoozed until {}, which is not after now ({}); choose a later \
             time",
            until.as_millis(),
            now.as_millis()
        )));
    }
    let refused = store.write(|tx| {
        let changed = tx.execute(
            &format!(
                "UPDATE findings SET state = ?2, snoozed_until = ?3, updated_at = ?4
                 WHERE id = ?1
                   AND (state IN ({}) OR (state = ?2 AND snoozed_until IS NOT ?3))",
                sql_list(&[State::Open, State::Delivered])
            ),
            params![id.0, State::Snoozed.as_str(), until.as_millis(), now.as_millis()],
        )?;
        if changed == 0 { Ok(Some(current_state(tx, id)?)) } else { Ok(None) }
    })?;
    refused.map_or(Ok(Resolution::Changed), |state| refusal(id, state.as_deref(), State::Snoozed))
}

/// Why Archer closes a finding.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Closing {
    /// The code it quotes is gone.
    EvidenceGone,
    /// Its file was deleted.
    FileDeleted,
}

/// Closes a finding as [`Actor::Archer`]: `fixed`, or `stale` when its file was deleted. Both
/// record a `fixed` verdict, the only one the `verdicts` table has for code that is gone, so
/// that the reason is kept. Returns whether it did: a finding in no [`State::CLOSABLE`]
/// state is left as it is.
///
/// # Errors
///
/// Fails if the database fails.
pub(crate) fn close(
    store: &mut Store,
    id: FindingId,
    closing: Closing,
    reason: &str,
    now: Timestamp,
) -> Result<bool, FindingError> {
    let to = match closing {
        Closing::EvidenceGone => State::Fixed,
        Closing::FileDeleted => State::Stale,
    };
    let given = Given { verdict: Verdict::Fixed, reason, actor: Actor::Archer, session: None };
    Ok(store.write(|tx| Ok(move_to(tx, id, to, &State::CLOSABLE, given, now)?))?)
}

/// A finding Archer may close.
#[derive(Debug, PartialEq)]
pub(crate) struct Closable {
    pub(crate) finding: Finding,
    /// The commit it was last found in.
    pub(crate) commit: CommitId,
    /// The commits whose reviews reported it, the last of each range, as far as they are
    /// recorded.
    pub(crate) reported_in: Vec<CommitId>,
}

/// The findings of `repo` that Archer may close: those in a [`State::CLOSABLE`] state that were found in a commit, but none it closed before, since the
/// user accepted that one again.
///
/// # Errors
///
/// Fails if the database fails or a matching finding's row is malformed.
pub(crate) fn closable(store: &Store, repo: RepoId) -> Result<Vec<Closable>, FindingError> {
    let sql = format!(
        "{FINDING_QUERY}
         WHERE f.repo_id = ?1 AND f.state IN ({}) AND f.commit_sha IS NOT NULL
           AND NOT EXISTS (SELECT 1 FROM verdicts v WHERE v.finding_id = f.id AND v.actor = ?2)
         ORDER BY f.id",
        sql_list(&State::CLOSABLE)
    );
    let rows = store.read(|conn| {
        let mut stmt = conn.prepare(&sql)?;
        let rows = stmt.query_map(params![repo.0, Actor::Archer.as_str()], read_finding)?;
        Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
    })?;
    let mut reported_in = commits_reporting(store, repo)?;
    rows.into_iter()
        .map(|(id, finding)| finding.map_err(|detail| FindingError::InvalidRow { id, detail }))
        .filter_map(|finding| match finding {
            Ok(finding) => finding.commit.clone().map(|commit| {
                let reported_in = reported_in.remove(&finding.id).unwrap_or_default();
                Ok(Closable { finding, commit, reported_in })
            }),
            Err(error) => Some(Err(error)),
        })
        .collect()
}

/// The commits, and the last commits of the ranges, whose reviews reported each finding of
/// `repo` in a [`State::CLOSABLE`] state.
fn commits_reporting(
    store: &Store,
    repo: RepoId,
) -> Result<HashMap<FindingId, Vec<CommitId>>, FindingError> {
    let sql = format!(
        "SELECT DISTINCT r.finding_id, j.target_kind, j.target
         FROM finding_reports r
         JOIN findings f ON f.id = r.finding_id
         JOIN jobs j ON j.id = r.job_id
         WHERE f.repo_id = ?1 AND f.state IN ({})
         ORDER BY r.finding_id, r.job_id",
        sql_list(&State::CLOSABLE)
    );
    let rows = store.read(|conn| {
        let mut stmt = conn.prepare(&sql)?;
        let rows = stmt.query_map([repo.0], |row| {
            Ok((FindingId(row.get(0)?), row.get::<_, String>(1)?, row.get::<_, String>(2)?))
        })?;
        Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
    })?;
    let mut commits: HashMap<FindingId, Vec<CommitId>> = HashMap::new();
    for (id, kind, target) in rows {
        let target = Target::decode(&kind, &target).map_err(|detail| FindingError::InvalidRow {
            id,
            detail: escape::for_display(&detail).into_owned(),
        })?;
        if let Target::Commit(commit) | Target::Range { head: commit, .. } = target {
            commits.entry(id).or_default().push(commit);
        }
    }
    Ok(commits)
}

/// A verdict given on a finding.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct VerdictGiven {
    /// The verdict.
    pub verdict: Verdict,
    /// Who gave it.
    pub actor: Actor,
    /// Why.
    pub reason: String,
    /// When.
    pub at: Timestamp,
}

/// The last verdict given on finding `id`, or `None` when it has none.
///
/// # Errors
///
/// Fails if the database fails or the verdict's row is malformed.
pub fn last_verdict(store: &Store, id: FindingId) -> Result<Option<VerdictGiven>, FindingError> {
    let found = store.read(|conn| {
        Ok(conn
            .query_row(
                "SELECT verdict, actor, reason, at FROM verdicts WHERE finding_id = ?1
                 ORDER BY id DESC LIMIT 1",
                [id.0],
                |row| {
                    let (verdict, actor) = (row.get::<_, String>(0)?, row.get::<_, String>(1)?);
                    let at = Timestamp::from_millis(row.get(3)?);
                    Ok((verdict, actor, row.get(2)?, at))
                },
            )
            .optional()?)
    })?;
    let Some((verdict, actor, reason, at)) = found else { return Ok(None) };
    let malformed = |error: UnknownValue| FindingError::InvalidRow {
        id,
        detail: escape::for_display(&error.to_string()).into_owned(),
    };
    Ok(Some(VerdictGiven {
        verdict: verdict.parse().map_err(malformed)?,
        actor: actor.parse().map_err(malformed)?,
        reason,
        at,
    }))
}

/// Opens every snoozed finding whose snooze has ended. Returns how many it opened.
///
/// # Errors
///
/// Fails if the database fails.
pub(crate) fn reopen_due_snoozes(store: &mut Store, now: Timestamp) -> Result<usize, FindingError> {
    Ok(store.write(|tx| {
        Ok(tx.execute(
            "UPDATE findings SET state = 'open', snoozed_until = NULL, updated_at = ?1
             WHERE repo_id IN (SELECT id FROM repos)  -- so that `findings_by_state` finds them
               AND state = 'snoozed' AND snoozed_until <= ?1",
            [now.as_millis()],
        )?)
    })?)
}

/// Records within `tx` that a finding was sent to `agent`'s session, and moves an open
/// finding to delivered. `None` if there is no finding `id`; `Some(false)`, changing
/// nothing, if that session already had it.
pub(crate) fn record_delivery(
    tx: &Transaction<'_>,
    id: FindingId,
    agent: Agent,
    session: Option<&str>,
    at: Timestamp,
) -> Result<Option<bool>, StoreError> {
    if current_state(tx, id)?.is_none() {
        return Ok(None);
    }
    let recorded = tx.execute(
        "INSERT INTO deliveries (finding_id, agent, session, at) VALUES (?1, ?2, ?3, ?4)
         ON CONFLICT (finding_id, agent, session) DO NOTHING",
        params![id.0, agent.as_str(), session.unwrap_or(""), at.as_millis()],
    )?;
    if recorded == 0 {
        return Ok(Some(false));
    }
    tx.execute(
        "UPDATE findings SET state = 'delivered', updated_at = ?2
         WHERE id = ?1 AND state = 'open'",
        params![id.0, at.as_millis()],
    )?;
    Ok(Some(true))
}

/// The finding with this id, if there is one.
///
/// # Errors
///
/// Fails if the database fails or the finding's row is malformed.
pub fn get(store: &Store, id: FindingId) -> Result<Option<Finding>, FindingError> {
    let found = store.read(|conn| {
        let sql = format!("{FINDING_QUERY} WHERE f.id = ?1");
        Ok(conn.query_row(&sql, [id.0], read_finding).optional()?)
    })?;
    found
        .map(|(id, finding)| finding.map_err(|detail| FindingError::InvalidRow { id, detail }))
        .transpose()
}

/// The findings that match `filter`, most severe first, then most confident, then oldest.
///
/// # Errors
///
/// Fails if the database fails or a matching finding's row is malformed.
pub fn list(store: &Store, filter: &Filter) -> Result<Vec<Finding>, FindingError> {
    let states = if filter.states.is_empty() {
        format!("f.state NOT IN ({})", sql_list(&State::FINAL))
    } else {
        format!("f.state IN ({})", sql_list(&filter.states))
    };
    // `f.repo_id` is always compared, so that `findings_by_state` finds the rows: with
    // `?1 IS NULL OR f.repo_id = ?1` SQLite would read every finding ever stored. Any
    // `LIMIT`, even -1 for none, makes it sort in a B-tree, slower than sorting without one.
    let limit = filter.limit.map(|limit| format!("LIMIT {limit}")).unwrap_or_default();
    let sql = format!(
        "{FINDING_QUERY}
         WHERE f.repo_id IN (SELECT id FROM repos WHERE ?1 IS NULL OR id = ?1) AND {states}
         ORDER BY {} DESC, f.confidence DESC, f.id
         {limit}",
        severity_rank("f.severity")
    );
    let rows = store.read(|conn| {
        let mut stmt = conn.prepare(&sql)?;
        let rows = stmt.query_map([filter.repo.map(|repo| repo.0)], read_finding)?;
        Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
    })?;
    rows.into_iter()
        .map(|(id, finding)| finding.map_err(|detail| FindingError::InvalidRow { id, detail }))
        .collect()
}

/// What a coding agent did with a finding.
#[derive(Debug, PartialEq)]
pub struct AgentAction {
    /// The finding.
    pub finding: FindingId,
    /// The agent.
    pub agent: Agent,
    /// When.
    pub at: Timestamp,
    /// What it did.
    pub kind: AgentActionKind,
}

/// What a coding agent did with a finding.
#[derive(Debug, PartialEq)]
pub enum AgentActionKind {
    /// The finding was sent into one of the agent's sessions.
    Delivered {
        /// The session, unless the agent gave no id for it.
        session: Option<String>,
    },
    /// The agent gave its verdict.
    Judged {
        /// The verdict.
        verdict: Verdict,
        /// Why, in the agent's words.
        reason: String,
    },
}

/// The latest `limit` deliveries to agents and verdicts of agents at or after `since`, oldest
/// first. A delivery and a verdict at the same moment come in that order.
///
/// # Errors
///
/// Fails if the database fails or a row names an agent or verdict Archer does not know.
pub fn agent_actions_since(
    store: &Store,
    since: Timestamp,
    limit: u32,
) -> Result<Vec<AgentAction>, FindingError> {
    let rows = store.read(|conn| {
        let mut stmt = conn.prepare(
            "SELECT finding_id, agent, at, session, verdict, reason FROM (
                 SELECT finding_id, agent, at, session,
                        NULL AS verdict, NULL AS reason, 0 AS kind, 0 AS seq
                 FROM deliveries
                 WHERE at >= ?1
                 UNION ALL
                 SELECT finding_id, actor, at, session, verdict, reason, 1, id
                 FROM verdicts
                 WHERE at >= ?1 AND actor NOT IN (?3, ?4)
                 ORDER BY at DESC, kind DESC, seq DESC
                 LIMIT ?2
             )
             ORDER BY at, kind, seq",
        )?;
        let not_agents = [Actor::User.as_str(), Actor::Archer.as_str()];
        let rows = stmt.query_map(
            params![since.as_millis(), limit, not_agents[0], not_agents[1]],
            |row| {
                let id = FindingId(row.get("finding_id")?);
                Ok((id, parse_agent_action(id, row)))
            },
        )?;
        Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
    })?;
    rows.into_iter()
        .map(|(id, action)| action.map_err(|detail| FindingError::InvalidRow { id, detail }))
        .collect()
}

fn parse_agent_action(finding: FindingId, row: &Row<'_>) -> Result<AgentAction, String> {
    let verdict: Option<String> = column(row, "verdict")?;
    let session: Option<String> = column(row, "session")?;
    let session = session.filter(|session| !session.is_empty());
    let kind = match verdict {
        None => AgentActionKind::Delivered { session },
        Some(verdict) => AgentActionKind::Judged {
            verdict: verdict
                .parse()
                .map_err(|e: UnknownValue| escape::for_display(&e.to_string()).into_owned())?,
            reason: column(row, "reason")?,
        },
    };
    Ok(AgentAction {
        finding,
        agent: closed(row, "agent")?,
        at: Timestamp::from_millis(column(row, "at")?),
        kind,
    })
}

/// The findings whose latest review was `job`, most severe first, then most confident, then
/// oldest.
///
/// # Errors
///
/// Fails if the database fails or a matching finding's row is malformed.
pub(crate) fn of_job(store: &Store, job: JobId) -> Result<Vec<Finding>, FindingError> {
    let sql = format!(
        "{FINDING_QUERY} WHERE f.job_id = ?1 ORDER BY {} DESC, f.confidence DESC, f.id",
        severity_rank("f.severity")
    );
    let rows = store.read(|conn| {
        let mut stmt = conn.prepare(&sql)?;
        let rows = stmt.query_map([job.0], read_finding)?;
        Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
    })?;
    rows.into_iter()
        .map(|(id, finding)| finding.map_err(|detail| FindingError::InvalidRow { id, detail }))
        .collect()
}

/// A finding returned by [`live_or_rejected_on`].
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct PastFinding {
    pub(crate) finding: Finding,
    /// The reason given with its latest `rejected` verdict, when it is rejected.
    pub(crate) rejection_reason: Option<String>,
}

/// How many paths one query of [`live_or_rejected_on`] names, well under SQLite's limit on
/// bound parameters.
const PATHS_PER_QUERY: usize = 200;

/// `repo`'s findings on `paths` that are open, delivered, accepted, snoozed or rejected,
/// most recently updated first within each path.
///
/// # Errors
///
/// Fails if the database fails or a matching finding's row is malformed.
pub(crate) fn live_or_rejected_on(
    store: &Store,
    repo: RepoId,
    paths: &[&str],
) -> Result<Vec<PastFinding>, FindingError> {
    const STATES: [State; 5] =
        [State::Open, State::Delivered, State::Accepted, State::Snoozed, State::Rejected];
    let paths: Vec<&str> = paths.iter().copied().collect::<BTreeSet<_>>().into_iter().collect();
    let mut found = Vec::new();
    for batch in paths.chunks(PATHS_PER_QUERY) {
        let placeholders =
            (2..).take(batch.len()).map(|n| format!("?{n}")).collect::<Vec<_>>().join(", ");
        let sql = format!(
            "SELECT q.*,
                    CASE WHEN q.state = 'rejected' THEN (
                        SELECT v.reason FROM verdicts v
                        WHERE v.finding_id = q.id AND v.verdict = 'rejected'
                        ORDER BY v.at DESC, v.id DESC LIMIT 1
                    ) END AS rejection_reason
             FROM ({FINDING_QUERY}
                   WHERE f.repo_id = ?1 AND f.state IN ({}) AND f.path IN ({placeholders})) q
             ORDER BY q.updated_at DESC, q.id DESC",
            sql_list(&STATES)
        );
        let mut values: Vec<&dyn ToSql> = vec![&repo.0];
        values.extend(batch.iter().map(|path| path as &dyn ToSql));
        let rows = store.read(|conn| {
            let mut stmt = conn.prepare(&sql)?;
            let rows = stmt.query_map(values.as_slice(), |row| {
                Ok((read_finding(row)?, row.get::<_, Option<String>>("rejection_reason")?))
            })?;
            Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
        })?;
        for ((id, finding), rejection_reason) in rows {
            let finding = finding.map_err(|detail| FindingError::InvalidRow { id, detail })?;
            found.push(PastFinding { finding, rejection_reason });
        }
    }
    Ok(found)
}

/// Migration 3's backfill: gives every finding the current recipe's fingerprint, which
/// leaves out the category. Of the live findings that come to share a fingerprint, one stays
/// live: a rejected one, so its suppression holds, then an accepted one, then the oldest.
/// The others become `stale`.
pub(crate) fn recompute_fingerprints(conn: &Connection) -> rusqlite::Result<()> {
    let sql = format!(
        "SELECT id, repo_id, path, evidence, state NOT IN ({}) FROM findings
         ORDER BY CASE state WHEN '{}' THEN 0 WHEN '{}' THEN 1 ELSE 2 END, created_at, id",
        sql_list(&State::FINAL),
        State::Rejected,
        State::Accepted,
    );
    let mut select = conn.prepare(&sql)?;
    let rows = select.query_map([], |row| {
        Ok((
            row.get::<_, i64>(0)?,
            row.get::<_, i64>(1)?,
            row.get::<_, String>(2)?,
            row.get::<_, String>(3)?,
            row.get::<_, bool>(4)?,
        ))
    })?;
    let mut live_prints = HashSet::new();
    let mut superseded = Vec::new();
    let mut recomputed = Vec::new();
    for row in rows {
        let (id, repo, path, evidence, live) = row?;
        let print = fingerprint(&path, &evidence);
        if live && !live_prints.insert((repo, print.clone())) {
            superseded.push(id);
        }
        recomputed.push((id, print));
    }

    // Superseded rows leave the live set first, so the partial unique index on live
    // fingerprints never sees two of them share one.
    let mut make_stale = conn.prepare(&format!(
        "UPDATE findings SET state = '{}', snoozed_until = NULL, updated_at = ?2 WHERE id = ?1",
        State::Stale
    ))?;
    let now = Timestamp::now().as_millis();
    for id in superseded {
        make_stale.execute(params![id, now])?;
    }
    let mut set_fingerprint = conn.prepare("UPDATE findings SET fingerprint = ?2 WHERE id = ?1")?;
    for (id, print) in recomputed {
        set_fingerprint.execute(params![id, print.0])?;
    }
    Ok(())
}

fn validate(finding: &NewFinding) -> Result<(), String> {
    if finding.line_start == 0 {
        return Err("line_start is 0; lines are numbered from 1".to_owned());
    }
    if finding.line_end < finding.line_start {
        return Err(format!(
            "line_end {} is before line_start {}",
            finding.line_end, finding.line_start
        ));
    }
    if !(0.0..=1.0).contains(&finding.confidence) {
        return Err(format!("confidence is {}, not a number from 0 to 1", finding.confidence));
    }
    for (field, text) in [
        ("path", &finding.path),
        ("title", &finding.title),
        ("body", &finding.body),
        ("evidence", &finding.evidence),
    ] {
        if text.trim().is_empty() {
            return Err(format!("{field} is empty"));
        }
    }
    if finding.path.starts_with('/') {
        return Err(format!(
            "path `{}` is absolute; it must be relative to the repository root",
            finding.path
        ));
    }
    if finding.path != finding.path.trim() {
        return Err(format!("path `{}` starts or ends with whitespace; remove it", finding.path));
    }
    if finding.path.split('/').any(|segment| matches!(segment, "" | "." | "..")) {
        return Err(format!(
            "path `{}` has an empty, `.` or `..` segment; write it in canonical form, such as \
             `src/main.rs`",
            finding.path
        ));
    }
    Ok(())
}

/// An SQL expression that orders the severity in `column` from least to most severe.
fn severity_rank(column: &str) -> String {
    let arms: Vec<String> = Severity::ALL
        .iter()
        .enumerate()
        .map(|(rank, severity)| format!("WHEN '{severity}' THEN {rank}"))
        .collect();
    format!("CASE {column} {} END", arms.join(" "))
}

fn invalid(detail: &str) -> FindingError {
    FindingError::InvalidFinding { detail: escape::for_display(detail).into_owned() }
}

/// Explains why a guarded state change to `to` changed no row, given the state the
/// finding is actually in.
fn refusal(id: FindingId, state: Option<&str>, to: State) -> Result<Resolution, FindingError> {
    let Some(state) = state else {
        return Err(FindingError::NotFound(id));
    };
    let from = state
        .parse::<State>()
        .map_err(|error| FindingError::InvalidRow { id, detail: error.to_string() })?;
    match (from, to) {
        _ if from == to => Ok(Resolution::Unchanged),
        (State::Rejected, State::Accepted) => Err(FindingError::OnlyUserMayOverride { id }),
        _ => Err(FindingError::IllegalTransition { id, from, to }),
    }
}

fn current_state(conn: &Connection, id: FindingId) -> rusqlite::Result<Option<String>> {
    conn.query_row("SELECT state FROM findings WHERE id = ?1", [id.0], |row| row.get(0)).optional()
}

/// The states as a comma-separated list of SQL string literals. Safe to splice into SQL
/// because the values come from [`State::as_str`].
pub(crate) fn sql_list(states: &[State]) -> String {
    states.iter().map(|state| format!("'{state}'")).collect::<Vec<_>>().join(", ")
}

/// Reads a row selected by [`FINDING_QUERY`]. The id is always readable; any other value
/// that is malformed is described in the inner error, with control characters escaped.
fn read_finding(row: &Row<'_>) -> rusqlite::Result<(FindingId, Result<Finding, String>)> {
    let id = FindingId(row.get("id")?);
    Ok((id, parse_finding(id, row).map_err(|detail| escape::for_display(&detail).into_owned())))
}

fn parse_finding(id: FindingId, row: &Row<'_>) -> Result<Finding, String> {
    let fingerprint: String = column(row, "fingerprint")?;
    let commit: Option<String> = column(row, "commit_sha")?;
    let snoozed_until: Option<i64> = column(row, "snoozed_until")?;
    Ok(Finding {
        id,
        fingerprint: Fingerprint::parse(&fingerprint).ok_or_else(|| {
            format!("fingerprint `{fingerprint}` is not 64 lowercase hex characters")
        })?,
        worktree: PathBuf::from(column::<String>(row, "worktree")?),
        commit: commit.map(|sha| sha.parse::<CommitId>()).transpose().map_err(|e| e.to_string())?,
        path: column(row, "path")?,
        line_start: column(row, "line_start")?,
        line_end: column(row, "line_end")?,
        pass: closed(row, "pass")?,
        category: closed(row, "category")?,
        severity: closed(row, "severity")?,
        confidence: column(row, "confidence")?,
        state: closed(row, "state")?,
        gate: closed(row, "gate")?,
        dictated: column(row, "dictated")?,
        title: column(row, "title")?,
        body: column(row, "body")?,
        evidence: column(row, "evidence")?,
        model: column(row, "model")?,
        created_at: Timestamp::from_millis(column(row, "created_at")?),
        repo: RepoId(column(row, "repo_id")?),
        job: JobId(column(row, "job_id")?),
        prompt_version: column(row, "prompt_version")?,
        snoozed_until: snoozed_until.map(Timestamp::from_millis),
        updated_at: Timestamp::from_millis(column(row, "updated_at")?),
    })
}

fn column<T: FromSql>(row: &Row<'_>, name: &str) -> Result<T, String> {
    row.get(name).map_err(|e| format!("column `{name}`: {e}"))
}

fn closed<T: FromStr<Err = UnknownValue>>(row: &Row<'_>, name: &str) -> Result<T, String> {
    column::<String>(row, name)?.parse().map_err(|e: UnknownValue| format!("column `{name}`: {e}"))
}

#[expect(clippy::ref_option, reason = "serde's serialize_with passes a reference to the field")]
fn serialize_commit<S: Serializer>(
    commit: &Option<CommitId>,
    serializer: S,
) -> Result<S::Ok, S::Error> {
    commit.as_ref().map(CommitId::as_str).serialize(serializer)
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::*;
    use crate::queue::{self, Enqueued, NewJob, Priority, Request, Target};

    const T0: Timestamp = Timestamp::from_millis(1_765_532_461_000);
    const COMMIT: &str = "9fceb02d0ae598e95dc970b74767f19372d61af8";
    const OTHER_COMMIT: &str = "1111111111111111111111111111111111111111";
    const MODEL: &str = "qwen2.5-coder:14b@sha256:…";

    fn at(offset_ms: i64) -> Timestamp {
        Timestamp::from_millis(T0.as_millis() + offset_ms)
    }

    fn enqueue_job(db: &mut Store, repo: RepoId, worktree: &str, commit: &str) -> JobId {
        let job = NewJob {
            repo,
            worktree: PathBuf::from(worktree),
            target: Target::Commit(commit.parse().unwrap()),
            priority: Priority::UserCommit,
            agent: None,
            session: None,
            transcript: None,
            requested: Request::Event,
        };
        match queue::enqueue(db, &job, T0).unwrap() {
            Enqueued::New(id) => id,
            other => panic!("expected a new job, got {other:?}"),
        }
    }

    fn setup() -> (Store, Origin) {
        let mut db = Store::open_in_memory().unwrap();
        let repo = queue::register_repo(&mut db, Path::new("/home/ana/src/shop/.git"), T0).unwrap();
        let job = enqueue_job(&mut db, repo, "/home/ana/src/shop", COMMIT);
        let origin = Origin {
            job,
            commit: Some(COMMIT.parse().unwrap()),
            model: MODEL.to_owned(),
            prompt_version: 1,
        };
        (db, origin)
    }

    /// A threshold that gates on severity alone: every confidence these tests give reaches
    /// its minimum confidence.
    fn severity_gate(min_severity: Severity) -> Threshold {
        Threshold { min_severity, min_confidence: MinConfidence::try_from(0.5).unwrap() }
    }

    fn repo_of(db: &Store, origin: &Origin) -> RepoId {
        queue::get(db, origin.job).unwrap().unwrap().repo
    }

    fn refund() -> NewFinding {
        NewFinding {
            path: "payments/refund.py".to_owned(),
            line_start: 88,
            line_end: 91,
            pass: Pass::Correctness,
            category: Category::Logic,
            severity: Severity::High,
            confidence: 0.82,
            title: "Refund can exceed the captured amount".to_owned(),
            body: "`amount` is compared with the order total, not with `captured`. A partially \
                   captured order can be refunded in full."
                .to_owned(),
            evidence: "if amount <= order.total:".to_owned(),
        }
    }

    fn quoting(evidence: &str) -> NewFinding {
        NewFinding { evidence: evidence.to_owned(), ..refund() }
    }

    fn insert(db: &mut Store, origin: &Origin, finding: &NewFinding, now: Timestamp) -> FindingId {
        match store(db, origin, finding, &[], severity_gate(Severity::Low), now).unwrap() {
            Stored::Inserted(id) => id,
            other => panic!("expected an insert, got {other:?}"),
        }
    }

    fn finding(db: &Store, id: FindingId) -> Finding {
        get(db, id).unwrap().unwrap()
    }

    fn force_state(db: &mut Store, id: FindingId, state: State) {
        db.write(|tx| {
            tx.execute(
                "UPDATE findings SET state = ?2 WHERE id = ?1",
                params![id.0, state.as_str()],
            )?;
            Ok(())
        })
        .unwrap();
    }

    fn record(
        db: &mut Store,
        id: FindingId,
        agent: Agent,
        session: Option<&str>,
        at: Timestamp,
    ) -> Option<bool> {
        db.write(|tx| record_delivery(tx, id, agent, session, at)).unwrap()
    }

    fn count(db: &Store, sql: &str) -> i64 {
        db.read(|conn| Ok(conn.query_row(sql, [], |row| row.get(0))?)).unwrap()
    }

    type VerdictRow = (String, String, String, Option<String>, i64);

    fn verdicts(db: &Store, id: FindingId) -> Vec<VerdictRow> {
        db.read(|conn| {
            let mut stmt = conn.prepare(
                "SELECT verdict, reason, actor, session, at FROM verdicts
                 WHERE finding_id = ?1 ORDER BY id",
            )?;
            let rows = stmt.query_map([id.0], |row| {
                Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?))
            })?;
            Ok(rows.collect::<rusqlite::Result<_>>()?)
        })
        .unwrap()
    }

    fn deliveries(db: &Store, id: FindingId) -> Vec<(String, String, i64)> {
        db.read(|conn| {
            let mut stmt = conn.prepare(
                "SELECT agent, session, at FROM deliveries WHERE finding_id = ?1
                 ORDER BY agent, session",
            )?;
            let rows = stmt.query_map([id.0], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?;
            Ok(rows.collect::<rusqlite::Result<_>>()?)
        })
        .unwrap()
    }

    #[test]
    fn agent_actions_are_the_latest_deliveries_and_agents_verdicts_since_a_time_oldest_first() {
        let (mut db, origin) = setup();
        let refund = insert(&mut db, &origin, &refund(), T0);
        let other = insert(&mut db, &origin, &quoting("return amount"), T0);
        record(&mut db, other, Agent::Codex, Some("before"), at(-1));
        record(&mut db, refund, Agent::Claude, Some("4f2a9c1e-77"), at(1));
        record(&mut db, other, Agent::Codex, None, at(2));
        let agent = Actor::Agent(Agent::Claude);
        let why = "intentional, the caller enforces limits";
        resolve(&mut db, refund, Verdict::Rejected, why, agent, Some("4f2a9c1e-77"), at(2))
            .unwrap();
        resolve(&mut db, other, Verdict::Accepted, "mine", Actor::User, None, at(3)).unwrap();
        let delivered = |finding, agent, session: Option<&str>, at| AgentAction {
            finding,
            agent,
            at,
            kind: AgentActionKind::Delivered { session: session.map(str::to_owned) },
        };
        let rejected = || AgentAction {
            finding: refund,
            agent: Agent::Claude,
            at: at(2),
            kind: AgentActionKind::Judged { verdict: Verdict::Rejected, reason: why.to_owned() },
        };

        assert_eq!(
            agent_actions_since(&db, T0, 10).unwrap(),
            [
                delivered(refund, Agent::Claude, Some("4f2a9c1e-77"), at(1)),
                delivered(other, Agent::Codex, None, at(2)),
                rejected(),
            ]
        );
        assert_eq!(agent_actions_since(&db, T0, 1).unwrap(), [rejected()]);
    }

    #[test]
    fn finding_id_parses_positive_decimal_numbers() {
        assert_eq!("43".parse::<FindingId>(), Ok(FindingId(43)));
        assert_eq!("007".parse::<FindingId>(), Ok(FindingId(7)));
    }

    #[test]
    fn finding_id_rejects_anything_else() {
        for text in ["", "0", "-3", "+3", "#43", " 43", "4.3", "abc", "99999999999999999999"] {
            assert!(text.parse::<FindingId>().is_err(), "{text:?} parsed");
        }
    }

    #[test]
    fn finding_id_error_escapes_the_text() {
        let error = "4\u{1b}[2J".parse::<FindingId>().unwrap_err();

        assert!(!error.to_string().contains('\u{1b}'), "{error}");
    }

    #[test]
    fn closed_sets_use_the_strings_in_the_spec() {
        let texts = |all: &[&'static str]| all.to_vec();

        assert_eq!(
            texts(&Severity::ALL.map(Severity::as_str)),
            ["low", "medium", "high", "critical"]
        );
        assert_eq!(
            texts(&Category::ALL.map(Category::as_str)),
            [
                "logic",
                "error_handling",
                "resource_leak",
                "contract",
                "security",
                "intent",
                "test_gap",
                "rule"
            ]
        );
        assert_eq!(
            texts(&Pass::ALL.map(Pass::as_str)),
            ["correctness", "security", "intent", "whole_change", "hosted"]
        );
        assert_eq!(
            texts(&State::ALL.map(State::as_str)),
            ["open", "delivered", "accepted", "fixed", "rejected", "snoozed", "stale"]
        );
        assert_eq!(texts(&Verdict::ALL.map(Verdict::as_str)), ["accepted", "rejected", "fixed"]);
    }

    fn assert_round_trips<T>(values: &[T])
    where
        T: Copy + fmt::Debug + fmt::Display + PartialEq + FromStr + Serialize,
        T: for<'de> Deserialize<'de>,
        <T as FromStr>::Err: fmt::Debug,
    {
        for &value in values {
            let text = value.to_string();
            assert_eq!(text.parse::<T>().unwrap(), value);
            let json = serde_json::to_string(&value).unwrap();
            assert_eq!(json, format!("\"{text}\""));
            assert_eq!(serde_json::from_str::<T>(&json).unwrap(), value);
        }
    }

    #[test]
    fn closed_sets_round_trip_through_str_and_serde() {
        assert_round_trips(&Severity::ALL);
        assert_round_trips(&Category::ALL);
        assert_round_trips(&Pass::ALL);
        assert_round_trips(&State::ALL);
        assert_round_trips(&Verdict::ALL);
        assert_round_trips(&[Actor::User, Actor::Archer, Actor::Agent(Agent::Claude)]);
        assert_eq!(Actor::Agent(Agent::Gemini).as_str(), "gemini");
    }

    #[test]
    fn unknown_values_are_rejected_with_the_expected_ones() {
        assert!("Critical".parse::<Severity>().is_err());
        assert!(serde_json::from_str::<Category>("\"style\"").is_err());
        let error = "aider".parse::<Actor>().unwrap_err().to_string();
        assert!(error.contains("`aider`"), "{error}");
        assert!(error.contains("user, archer, claude, codex, cursor, gemini"), "{error}");
        let error = "urg\x1bent".parse::<Severity>().unwrap_err().to_string();
        assert!(!error.contains('\x1b'), "{error:?}");
        assert!(error.contains("low, medium, high, critical"), "{error}");
    }

    #[test]
    fn severity_is_ordered_from_low_to_critical() {
        assert!(Severity::Low < Severity::Medium);
        assert!(Severity::Medium < Severity::High);
        assert!(Severity::High < Severity::Critical);
    }

    #[test]
    fn the_category_precedence_ranks_every_category_once() {
        let ranked: HashSet<Category> = Category::PRECEDENCE.into_iter().collect();
        let every: HashSet<Category> = Category::ALL.into_iter().collect();
        assert_eq!(ranked, every);
    }

    #[test]
    fn fingerprint_follows_the_recipe() {
        // blake3("archer-finding-v2\0payments/refund.py\0if amount <= order.total:")
        let expected = "62f34de6bcf1df026bae1379cdbe3ef173b1adcab818ab0ba102f82c8772cc28";

        let print = fingerprint("payments/refund.py", "if amount <= order.total:");

        assert_eq!(print.to_string(), expected);
        assert_eq!(print.short(), &expected[..12]);
    }

    #[test]
    fn fingerprint_ignores_whitespace_runs_and_surrounding_whitespace() {
        let plain = fingerprint("a.py", "if amount <= order.total:");
        let spaced = fingerprint("a.py", "\n  if amount\t\t<=  \r\n order.total:  ");
        assert_eq!(plain, spaced);
    }

    #[test]
    fn fingerprint_depends_on_path_and_evidence() {
        let base = fingerprint("a.py", "x = 1");
        assert_ne!(base, fingerprint("b.py", "x = 1"));
        assert_ne!(base, fingerprint("a.py", "x = 2"));
        assert_ne!(base, fingerprint("a.py", "x=1"));
    }

    #[test]
    fn the_same_evidence_in_another_category_is_the_same_finding() {
        let (mut db, origin) = setup();
        let id = insert(&mut db, &origin, &refund(), T0);
        let as_security = NewFinding { category: Category::Security, ..refund() };

        assert_eq!(
            store(&mut db, &origin, &as_security, &[], severity_gate(Severity::Low), at(5))
                .unwrap(),
            Stored::Updated(id)
        );
        assert_eq!(count(&db, "SELECT count(*) FROM findings"), 1);
    }

    #[test]
    fn a_new_fingerprint_is_inserted_as_open() {
        let (mut db, origin) = setup();

        let id = insert(&mut db, &origin, &refund(), T0);

        let stored = finding(&db, id);
        assert_eq!(stored.state, State::Open);
        assert_eq!(stored.repo, repo_of(&db, &origin));
        assert_eq!(stored.job, origin.job);
        assert_eq!(stored.commit, origin.commit);
        assert_eq!((stored.line_start, stored.line_end), (88, 91));
        assert_eq!(
            stored.fingerprint,
            fingerprint("payments/refund.py", "if amount <= order.total:")
        );
        assert_eq!(stored.model, MODEL);
        assert_eq!(stored.prompt_version, 1);
        assert_eq!(stored.snoozed_until, None);
        assert_eq!((stored.created_at, stored.updated_at), (T0, T0));
    }

    #[test]
    fn a_live_finding_moves_to_the_latest_review_in_each_refreshable_state() {
        for state in [State::Open, State::Delivered, State::Accepted, State::Snoozed] {
            let (mut db, origin) = setup();
            let id = insert(&mut db, &origin, &refund(), T0);
            force_state(&mut db, id, state);
            let repo = repo_of(&db, &origin);
            let job = enqueue_job(&mut db, repo, "/home/ana/src/shop-wt", OTHER_COMMIT);
            let later = Origin { job, commit: None, ..origin.clone() };
            let moved = NewFinding {
                line_start: 120,
                line_end: 122,
                title: "A different title".to_owned(),
                severity: Severity::Low,
                evidence: "if   amount <=\n order.total:".to_owned(),
                ..refund()
            };

            assert_eq!(
                store(&mut db, &later, &moved, &[], severity_gate(Severity::Low), at(5)).unwrap(),
                Stored::Updated(id),
                "{state}"
            );

            let updated = finding(&db, id);
            assert_eq!(updated.state, state);
            assert_eq!((updated.line_start, updated.line_end), (120, 122));
            assert_eq!(updated.job, job);
            assert_eq!(updated.commit, origin.commit, "uncommitted changes are no commit");
            assert_eq!(updated.worktree, PathBuf::from("/home/ana/src/shop-wt"));
            assert_eq!((updated.created_at, updated.updated_at), (T0, at(5)));
            assert_eq!(updated.title, refund().title, "the wording is the first review's");
            assert_eq!(updated.severity, Severity::Low);
            assert_eq!(count(&db, "SELECT count(*) FROM findings"), 1);
        }
    }

    /// A gate that `medium` passes at a confidence of 0.9.
    fn gate_at_0_9() -> Threshold {
        let min_confidence = MinConfidence::try_from(0.9).unwrap();
        Threshold { min_severity: Severity::Medium, min_confidence }
    }

    #[test]
    fn the_gate_delivers_every_severity_at_least_the_minimum_and_reports_the_rest() {
        for min_severity in Severity::ALL {
            for severity in Severity::ALL {
                let expected = if severity >= min_severity { Gate::Deliver } else { Gate::Report };

                assert_eq!(
                    Gate::decide(severity, 1.0, severity_gate(min_severity)),
                    expected,
                    "{severity} against {min_severity}"
                );
            }
        }
        assert_eq!(Gate::decide(Severity::Low, 0.9, gate_at_0_9()), Gate::Report);
        assert_eq!(Gate::decide(Severity::Medium, 0.9, gate_at_0_9()), Gate::Deliver);
        assert_eq!(Gate::decide(Severity::Critical, 0.95, gate_at_0_9()), Gate::Deliver);
    }

    #[test]
    fn a_finding_below_the_minimum_confidence_is_report_only_at_any_severity() {
        let threshold = Threshold { min_severity: Severity::Low, ..gate_at_0_9() };

        for severity in Severity::ALL {
            assert_eq!(Gate::decide(severity, 0.85, threshold), Gate::Report, "{severity}");
            assert_eq!(Gate::decide(severity, 0.89, threshold), Gate::Report, "{severity}");
            assert_eq!(Gate::decide(severity, 0.9, threshold), Gate::Deliver, "{severity}");
            assert_eq!(Gate::decide(severity, 1.0, threshold), Gate::Deliver, "{severity}");
        }
    }

    #[test]
    fn a_confidence_that_floating_point_leaves_just_under_the_minimum_reaches_it() {
        let at_0_8 = MinConfidence::try_from(0.8).unwrap();
        let threshold = Threshold { min_severity: Severity::Low, min_confidence: at_0_8 };
        let just_under = 0.7 + 0.1;

        assert_eq!(Gate::decide(Severity::Low, just_under, threshold), Gate::Deliver);
        assert_eq!(Gate::decide(Severity::Low, 0.79, threshold), Gate::Report);
    }

    #[test]
    fn a_minimum_confidence_is_a_number_from_0_to_1() {
        for valid in [0.0, 0.3, 0.75, 1.0] {
            assert_eq!(MinConfidence::try_from(valid).map(MinConfidence::get), Ok(valid));
        }
        for invalid in [-0.01, 1.01, -1.0, f64::NAN, f64::INFINITY] {
            assert!(MinConfidence::try_from(invalid).is_err(), "{invalid}");
        }
        assert_eq!(
            MinConfidence::try_from(50.0).unwrap_err().to_string(),
            "50 is not a minimum confidence; it must be between 0 and 1"
        );
        assert_eq!(MinConfidence::DEFAULT.to_string(), "0.5");
    }

    #[test]
    fn a_finding_is_stored_with_the_gate_of_its_severity() {
        let (mut db, origin) = setup();
        let low = NewFinding { severity: Severity::Low, ..quoting("low") };
        let medium = NewFinding { severity: Severity::Medium, ..quoting("medium") };

        let Stored::Inserted(low) =
            store(&mut db, &origin, &low, &[], severity_gate(Severity::Medium), T0).unwrap()
        else {
            panic!("expected an insert");
        };
        let Stored::Inserted(medium) =
            store(&mut db, &origin, &medium, &[], severity_gate(Severity::Medium), T0).unwrap()
        else {
            panic!("expected an insert");
        };

        assert_eq!((finding(&db, low).gate, finding(&db, low).state), (Gate::Report, State::Open));
        assert_eq!(finding(&db, medium).gate, Gate::Deliver);
    }

    #[test]
    fn a_re_review_that_lowers_a_delivered_findings_severity_keeps_it_delivered() {
        let (mut db, origin) = setup();
        let id = insert(&mut db, &origin, &refund(), T0);
        record(&mut db, id, Agent::Claude, Some("s1"), at(1));
        let lowered = NewFinding { severity: Severity::Low, ..refund() };

        store(&mut db, &origin, &lowered, &[], severity_gate(Severity::Medium), at(5)).unwrap();

        let updated = finding(&db, id);
        assert_eq!(updated.severity, Severity::Low);
        assert_eq!((updated.gate, updated.state), (Gate::Deliver, State::Delivered));
    }

    #[test]
    fn a_re_review_that_lowers_an_undelivered_findings_severity_makes_it_report_only() {
        let (mut db, origin) = setup();
        let id = insert(&mut db, &origin, &refund(), T0);
        let lowered = NewFinding { severity: Severity::Low, ..refund() };

        store(&mut db, &origin, &lowered, &[], severity_gate(Severity::Medium), at(5)).unwrap();

        assert_eq!(finding(&db, id).gate, Gate::Report);
    }

    #[test]
    fn a_re_review_that_raises_a_report_only_findings_severity_makes_it_deliverable() {
        let (mut db, origin) = setup();
        let low = NewFinding { severity: Severity::Low, ..refund() };
        let Stored::Inserted(id) =
            store(&mut db, &origin, &low, &[], severity_gate(Severity::Medium), T0).unwrap()
        else {
            panic!("expected an insert");
        };

        let raised =
            store(&mut db, &origin, &refund(), &[], severity_gate(Severity::Medium), at(5))
                .unwrap();

        assert_eq!(raised, Stored::Updated(id));
        let updated = finding(&db, id);
        assert_eq!((updated.severity, updated.gate), (Severity::High, Gate::Deliver));
    }

    #[test]
    fn a_finding_below_the_minimum_confidence_is_stored_report_only_and_one_at_it_delivered() {
        let (mut db, origin) = setup();
        let unsure = NewFinding { confidence: 0.85, ..quoting("unsure") };
        let sure = NewFinding { confidence: 0.9, ..quoting("sure") };

        let Stored::Inserted(unsure) =
            store(&mut db, &origin, &unsure, &[], gate_at_0_9(), T0).unwrap()
        else {
            panic!("expected an insert");
        };
        let Stored::Inserted(sure) =
            store(&mut db, &origin, &sure, &[], gate_at_0_9(), T0).unwrap()
        else {
            panic!("expected an insert");
        };

        let unsure = finding(&db, unsure);
        assert_eq!(
            (unsure.severity, unsure.gate, unsure.state),
            (Severity::High, Gate::Report, State::Open)
        );
        assert_eq!(finding(&db, sure).gate, Gate::Deliver);
    }

    #[test]
    fn a_re_review_that_raises_a_report_only_findings_confidence_stores_it_and_delivers_it() {
        let (mut db, origin) = setup();
        let unsure = NewFinding { confidence: 0.8, ..refund() };
        let Stored::Inserted(id) =
            store(&mut db, &origin, &unsure, &[], gate_at_0_9(), T0).unwrap()
        else {
            panic!("expected an insert");
        };
        assert_eq!(finding(&db, id).gate, Gate::Report);
        let sure = NewFinding { confidence: 0.95, ..refund() };

        let raised = store(&mut db, &origin, &sure, &[], gate_at_0_9(), at(5)).unwrap();

        assert_eq!(raised, Stored::Updated(id));
        let updated = finding(&db, id);
        assert_eq!(updated.gate, Gate::Deliver);
        assert!((updated.confidence - 0.95).abs() < f64::EPSILON, "{}", updated.confidence);
    }

    #[test]
    fn a_re_review_that_lowers_only_a_delivered_findings_confidence_keeps_it_delivered() {
        let (mut db, origin) = setup();
        let sure = NewFinding { confidence: 0.95, ..refund() };
        let Stored::Inserted(id) = store(&mut db, &origin, &sure, &[], gate_at_0_9(), T0).unwrap()
        else {
            panic!("expected an insert");
        };
        record(&mut db, id, Agent::Claude, Some("s1"), at(1));
        let unsure = NewFinding { confidence: 0.8, ..refund() };

        store(&mut db, &origin, &unsure, &[], gate_at_0_9(), at(5)).unwrap();

        let updated = finding(&db, id);
        assert_eq!((updated.severity, updated.gate), (Severity::High, Gate::Deliver));
        assert_eq!(updated.state, State::Delivered);
        assert!((updated.confidence - 0.8).abs() < f64::EPSILON, "{}", updated.confidence);
    }

    #[test]
    fn a_re_review_that_lowers_an_undelivered_findings_confidence_makes_it_report_only() {
        let (mut db, origin) = setup();
        let sure = NewFinding { confidence: 0.95, ..refund() };
        let Stored::Inserted(id) = store(&mut db, &origin, &sure, &[], gate_at_0_9(), T0).unwrap()
        else {
            panic!("expected an insert");
        };
        let unsure = NewFinding { confidence: 0.8, ..refund() };

        store(&mut db, &origin, &unsure, &[], gate_at_0_9(), at(5)).unwrap();

        let updated = finding(&db, id);
        assert_eq!(updated.gate, Gate::Report);
        assert!((updated.confidence - 0.8).abs() < f64::EPSILON, "{}", updated.confidence);
    }

    #[test]
    fn a_rejected_finding_suppresses_its_fingerprint_and_nothing_is_written() {
        let (mut db, origin) = setup();
        let id = insert(&mut db, &origin, &refund(), T0);
        resolve(&mut db, id, Verdict::Rejected, "intended", Actor::User, None, at(1)).unwrap();
        let before = finding(&db, id);
        let repo = repo_of(&db, &origin);
        let job = enqueue_job(&mut db, repo, "/home/ana/src/shop", OTHER_COMMIT);
        let later = Origin { job, ..origin.clone() };

        let stored = store(
            &mut db,
            &later,
            &NewFinding { line_start: 1, line_end: 1, ..refund() },
            &[],
            severity_gate(Severity::Low),
            at(5),
        );

        assert_eq!(stored.unwrap(), Stored::Suppressed(id));
        assert_eq!(finding(&db, id), before);
        assert_eq!(count(&db, "SELECT count(*) FROM findings"), 1);
    }

    fn report(pass: Pass, evidence: &str, severity: Severity, confidence: f64) -> Report {
        Report {
            finding: NewFinding {
                pass,
                category: if pass == Pass::Security { Category::Security } else { Category::Logic },
                severity,
                confidence,
                title: format!("{pass} says {severity} at {confidence}"),
                ..quoting(evidence)
            },
            prompt_version: if pass == Pass::Security { 2 } else { 3 },
        }
    }

    /// A finding merged from a security report quoting `security_evidence`, whose wording it
    /// uses, and a correctness report quoting `correctness_evidence`.
    fn merged(security_evidence: &str, correctness_evidence: &str) -> (NewFinding, Vec<Report>) {
        let finding = NewFinding {
            pass: Pass::Security,
            category: Category::Security,
            severity: Severity::Critical,
            evidence: security_evidence.to_owned(),
            ..refund()
        };
        let reports = vec![
            report(Pass::Security, security_evidence, Severity::Critical, 0.9),
            report(Pass::Correctness, correctness_evidence, Severity::High, 0.8),
        ];
        (finding, reports)
    }

    type ReportRow = (i64, i64, String, String, String, f64, String, i64);

    fn report_rows(db: &Store) -> Vec<ReportRow> {
        db.read(|conn| {
            let mut statement = conn.prepare(
                "SELECT finding_id, job_id, pass, category, severity, confidence, title,
                        prompt_version
                 FROM finding_reports ORDER BY finding_id, job_id, pass",
            )?;
            let rows = statement.query_map([], |row| {
                Ok((
                    row.get(0)?,
                    row.get(1)?,
                    row.get(2)?,
                    row.get(3)?,
                    row.get(4)?,
                    row.get(5)?,
                    row.get(6)?,
                    row.get(7)?,
                ))
            })?;
            Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
        })
        .unwrap()
    }

    #[test]
    fn a_finding_rejected_under_one_passs_evidence_is_suppressed_when_only_a_report_quotes_it() {
        let (mut db, origin) = setup();
        let correctness_evidence = "if amount <= order.total:";
        let id = insert(&mut db, &origin, &quoting(correctness_evidence), T0);
        resolve(&mut db, id, Verdict::Rejected, "intended", Actor::User, None, at(1)).unwrap();
        let repo = repo_of(&db, &origin);
        let job = enqueue_job(&mut db, repo, "/home/ana/src/shop", OTHER_COMMIT);
        let later = Origin { job, ..origin.clone() };
        let (finding, reports) = merged("amount <= order.total", correctness_evidence);

        let stored =
            store(&mut db, &later, &finding, &reports, severity_gate(Severity::Low), at(5));

        assert_eq!(stored.unwrap(), Stored::Suppressed(id));
        assert_eq!(count(&db, "SELECT count(*) FROM findings"), 1);
        assert!(report_rows(&db).is_empty(), "nothing is written for a suppressed finding");
    }

    #[test]
    fn a_live_finding_quoted_only_by_a_report_is_moved_rather_than_added_again() {
        let (mut db, origin) = setup();
        let correctness_evidence = "if amount <= order.total:";
        let id = insert(&mut db, &origin, &quoting(correctness_evidence), T0);
        let (reworded, reports) = merged("amount <= order.total", correctness_evidence);

        let stored =
            store(&mut db, &origin, &reworded, &reports, severity_gate(Severity::Low), at(5));

        assert_eq!(stored.unwrap(), Stored::Updated(id));
        assert_eq!(count(&db, "SELECT count(*) FROM findings"), 1);
        assert_eq!(finding(&db, id).severity, Severity::Critical);
    }

    #[test]
    fn each_pass_keeps_its_strongest_report_per_job_and_a_later_job_adds_its_own() {
        let (mut db, origin) = setup();
        let evidence = "if amount <= order.total:";
        let overlapping = [
            report(Pass::Correctness, evidence, Severity::Medium, 0.95),
            report(Pass::Correctness, evidence, Severity::High, 0.7),
            report(Pass::Correctness, evidence, Severity::High, 0.75),
            report(Pass::Security, evidence, Severity::Low, 0.8),
        ];
        let Stored::Inserted(id) =
            store(&mut db, &origin, &refund(), &overlapping, severity_gate(Severity::Low), T0)
                .unwrap()
        else {
            panic!("expected an insert");
        };
        let repo = repo_of(&db, &origin);
        let job = enqueue_job(&mut db, repo, "/home/ana/src/shop", OTHER_COMMIT);
        let later = Origin { job, ..origin.clone() };
        let again = [report(Pass::Correctness, evidence, Severity::Low, 0.9)];

        let stored = store(&mut db, &later, &refund(), &again, severity_gate(Severity::Low), at(5));

        assert_eq!(stored.unwrap(), Stored::Updated(id));
        let row = |job: JobId, report: &Report| -> ReportRow {
            (
                id.0,
                job.0,
                report.finding.pass.as_str().to_owned(),
                report.finding.category.as_str().to_owned(),
                report.finding.severity.as_str().to_owned(),
                report.finding.confidence,
                report.finding.title.clone(),
                i64::from(report.prompt_version),
            )
        };
        assert_eq!(
            report_rows(&db),
            [
                row(origin.job, &overlapping[2]),
                row(origin.job, &overlapping[3]),
                row(job, &again[0]),
            ]
        );
    }

    #[test]
    fn a_rejected_finding_stays_suppressed_under_any_fingerprint_it_was_reported_under() {
        let (mut db, origin) = setup();
        let (correctness_evidence, security_evidence) =
            ("if amount <= order.total:", "amount <= order.total");
        let id = insert(&mut db, &origin, &quoting(correctness_evidence), T0);
        let (worded_by_security, both) = merged(security_evidence, correctness_evidence);
        let updated = store(
            &mut db,
            &origin,
            &worded_by_security,
            &both,
            severity_gate(Severity::Low),
            at(1),
        );
        assert_eq!(updated.unwrap(), Stored::Updated(id));
        resolve(&mut db, id, Verdict::Rejected, "intended", Actor::User, None, at(2)).unwrap();
        let security_only = [report(Pass::Security, security_evidence, Severity::Critical, 0.9)];

        let stored = store(
            &mut db,
            &origin,
            &worded_by_security,
            &security_only,
            severity_gate(Severity::Low),
            at(3),
        );

        assert_eq!(stored.unwrap(), Stored::Suppressed(id));
        assert_eq!(count(&db, "SELECT count(*) FROM findings"), 1);
    }

    #[test]
    fn of_several_live_findings_it_matches_a_finding_takes_the_one_on_its_lines() {
        let (mut db, origin) = setup();
        let (early, late) = ("if amount <= order.total:", "if amount <= order.captured:");
        let elsewhere = NewFinding { line_start: 10, line_end: 10, ..quoting(early) };
        let older = insert(&mut db, &origin, &elsewhere, T0);
        let on_its_lines = insert(&mut db, &origin, &quoting(late), at(1));
        let reports = [
            report(Pass::Correctness, early, Severity::High, 0.8),
            report(Pass::Security, late, Severity::High, 0.8),
        ];

        let reworded = quoting("amount <= order");

        let stored =
            store(&mut db, &origin, &reworded, &reports, severity_gate(Severity::Low), at(2));

        assert_ne!(older, on_its_lines);
        assert_eq!(stored.unwrap(), Stored::Updated(on_its_lines));
    }

    /// Stores `findings` as the findings of one review, in one transaction.
    fn store_review(
        db: &mut Store,
        origin: &Origin,
        findings: &[(NewFinding, Vec<Report>)],
        threshold: Threshold,
        now: Timestamp,
    ) -> Vec<Stored> {
        let mut taken = Taken::new();
        db.write(|tx| {
            let mut stored = Vec::new();
            for (finding, reports) in findings {
                let reported = Reported {
                    origin,
                    finding,
                    reports,
                    threshold,
                    refuted: false,
                    dictated: false,
                    unlikely: false,
                    now,
                };
                stored.push(store_in(tx, &reported, &mut taken)?.unwrap().stored);
            }
            Ok(stored)
        })
        .unwrap()
    }

    #[test]
    fn a_finding_one_review_stored_is_not_matched_again_by_another_finding_of_the_review() {
        let (mut db, origin) = setup();
        let (early, late) = ("if amount <= order.total:", "if amount <= order.captured:");
        let both = [
            report(Pass::Correctness, early, Severity::High, 0.8),
            report(Pass::Security, late, Severity::High, 0.8),
        ];
        let id =
            match store(&mut db, &origin, &quoting(early), &both, severity_gate(Severity::Low), T0)
            {
                Ok(Stored::Inserted(id)) => id,
                other => panic!("expected an insert, got {other:?}"),
            };
        let apart = [
            (quoting(early), vec![report(Pass::Correctness, early, Severity::High, 0.8)]),
            (quoting(late), vec![report(Pass::Security, late, Severity::High, 0.8)]),
        ];

        let stored = store_review(&mut db, &origin, &apart, severity_gate(Severity::Low), at(1));

        let [Stored::Updated(first), Stored::Inserted(second)] = stored[..] else {
            panic!("{stored:?}")
        };
        assert_eq!(first, id);
        assert_eq!(finding(&db, second).evidence, late);
    }

    #[test]
    fn the_same_line_quoted_at_two_places_in_one_review_keeps_both_reports_on_one_finding() {
        let (mut db, origin) = setup();
        let evidence = "if amount <= order.total:";
        let here = NewFinding { line_start: 10, line_end: 10, ..quoting(evidence) };
        let there = NewFinding { line_start: 90, line_end: 90, ..quoting(evidence) };
        let weaker = report(Pass::Correctness, evidence, Severity::Medium, 0.6);
        let stronger = report(Pass::Correctness, evidence, Severity::High, 0.7);
        let security = report(Pass::Security, evidence, Severity::Low, 0.5);
        let twice = [(here, vec![weaker]), (there, vec![stronger.clone(), security.clone()])];

        let stored = store_review(&mut db, &origin, &twice, severity_gate(Severity::Low), T0);

        let [Stored::Inserted(id), Stored::Folded(folded)] = stored[..] else {
            panic!("{stored:?}")
        };
        assert_eq!(folded, id);
        assert_eq!((finding(&db, id).line_start, finding(&db, id).line_end), (10, 10));
        let titles: Vec<String> = report_rows(&db).into_iter().map(|row| row.6).collect();
        assert_eq!(titles, [stronger.finding.title, security.finding.title]);
    }

    #[test]
    fn a_weaker_report_of_a_pass_does_not_replace_a_stronger_one_of_the_same_review() {
        let (mut db, origin) = setup();
        let evidence = "if amount <= order.total:";
        let stronger = report(Pass::Correctness, evidence, Severity::High, 0.7);
        let weaker = report(Pass::Correctness, evidence, Severity::High, 0.6);
        let order = [
            (quoting(evidence), vec![stronger.clone()]),
            (NewFinding { line_start: 1, line_end: 1, ..quoting(evidence) }, vec![weaker]),
        ];

        store_review(&mut db, &origin, &order, severity_gate(Severity::Low), T0);

        let titles: Vec<String> = report_rows(&db).into_iter().map(|row| row.6).collect();
        assert_eq!(titles, [stronger.finding.title]);
    }

    #[test]
    fn the_same_line_quoted_again_in_one_review_raises_the_findings_severity_and_gate() {
        let (mut db, origin) = setup();
        let evidence = "if amount <= order.total:";
        let low = NewFinding {
            line_start: 10,
            line_end: 10,
            severity: Severity::Low,
            confidence: 0.6,
            ..quoting(evidence)
        };
        let high = NewFinding {
            line_start: 90,
            line_end: 90,
            severity: Severity::High,
            confidence: 0.9,
            ..quoting(evidence)
        };
        let twice = [(low, Vec::new()), (high, Vec::new())];

        let stored = store_review(&mut db, &origin, &twice, severity_gate(Severity::Medium), T0);

        let [Stored::Inserted(id), Stored::Folded(_)] = stored[..] else { panic!("{stored:?}") };
        let row = finding(&db, id);
        assert_eq!((row.severity, row.gate), (Severity::High, Gate::Deliver));
        assert!((row.confidence - 0.9).abs() < f64::EPSILON, "{}", row.confidence);
        assert_eq!((row.line_start, row.line_end), (10, 10), "the first finding's lines");
    }

    /// The gate of the row after each of `findings` is stored in one review at `medium`, each
    /// report-only or not, all quoting the same code at another line.
    fn gates_after(findings: &[(Severity, bool)]) -> Vec<String> {
        let (mut db, origin) = setup();
        let mut taken = Taken::new();
        let mut gates = Vec::new();
        db.write(|tx| {
            for (line, &(severity, report_only)) in (10..).step_by(10).zip(findings) {
                let finding = NewFinding {
                    line_start: line,
                    line_end: line,
                    severity,
                    ..quoting("if amount <= order.total:")
                };
                let reported = Reported {
                    origin: &origin,
                    finding: &finding,
                    reports: &[],
                    threshold: severity_gate(Severity::Medium),
                    refuted: report_only,
                    dictated: false,
                    unlikely: false,
                    now: T0,
                };
                let (Stored::Inserted(id) | Stored::Folded(id)) =
                    store_in(tx, &reported, &mut taken)?.unwrap().stored
                else {
                    panic!("neither inserted nor folded")
                };
                let gate: String =
                    tx.query_row("SELECT gate FROM findings WHERE id = ?1", [id.0], |row| {
                        row.get(0)
                    })?;
                gates.push(gate);
            }
            Ok(())
        })
        .unwrap();
        gates
    }

    #[test]
    fn a_report_only_finding_is_reported() {
        assert_eq!(gates_after(&[(Severity::High, true)]), ["report"]);
    }

    #[test]
    fn a_report_only_finding_folded_into_a_delivered_row_does_not_lower_its_gate() {
        assert_eq!(
            gates_after(&[(Severity::Medium, false), (Severity::High, true)]),
            ["deliver", "deliver"]
        );
    }

    #[test]
    fn a_fold_leaves_the_row_the_higher_gate_of_the_two() {
        assert_eq!(
            gates_after(&[(Severity::High, true), (Severity::Medium, false)]),
            ["report", "deliver"]
        );
        assert_eq!(
            gates_after(&[(Severity::Low, false), (Severity::High, true)]),
            ["report", "report"],
            "a report-only finding stops the raise its severity would make"
        );
        assert_eq!(
            gates_after(&[(Severity::Low, false), (Severity::High, false)]),
            ["report", "deliver"]
        );
    }

    /// Stores `claims`, each a severity, a confidence and whether it is report-only, as the
    /// findings of one review at the default threshold, all quoting the same code at another
    /// line, and returns the row's gate after each, and the row.
    fn folded(claims: &[(Severity, f64, bool)]) -> (Vec<String>, Finding) {
        let (mut db, origin) = setup();
        let mut row = None;
        let gates = db
            .write(|tx| {
                let mut taken = Taken::new();
                let mut gates = Vec::new();
                for (line, &(severity, confidence, report_only)) in (10..).step_by(10).zip(claims) {
                    let finding = NewFinding {
                        line_start: line,
                        line_end: line,
                        severity,
                        confidence,
                        ..quoting("if amount <= order.total:")
                    };
                    let reported = Reported {
                        origin: &origin,
                        finding: &finding,
                        reports: &[],
                        threshold: gate_at_0_9(),
                        refuted: report_only,
                        dictated: false,
                        unlikely: false,
                        now: T0,
                    };
                    let (Stored::Inserted(id) | Stored::Folded(id)) =
                        store_in(tx, &reported, &mut taken)?.unwrap().stored
                    else {
                        panic!("neither inserted nor folded")
                    };
                    row = Some(id);
                    let gate: String =
                        tx.query_row("SELECT gate FROM findings WHERE id = ?1", [id.0], |row| {
                            row.get(0)
                        })?;
                    gates.push(gate);
                }
                Ok(gates)
            })
            .unwrap();
        (gates, finding(&db, row.unwrap()))
    }

    fn values(row: &Finding) -> (Severity, f64) {
        (row.severity, row.confidence)
    }

    #[test]
    fn a_fold_of_two_claims_neither_of_which_passes_alone_is_report_only() {
        let (gates, row) = folded(&[(Severity::High, 0.85, false), (Severity::Low, 0.95, false)]);

        assert_eq!(gates, ["report", "report"]);
        assert_eq!(values(&row), (Severity::Low, 0.95), "the most confident claim");
        let (gates, row) = folded(&[(Severity::Low, 0.95, false), (Severity::High, 0.85, false)]);
        assert_eq!(gates, ["report", "report"]);
        assert_eq!(values(&row), (Severity::Low, 0.95));
    }

    #[test]
    fn a_fold_with_a_claim_that_passes_alone_delivers_the_row_with_that_claims_values() {
        let (gates, row) = folded(&[(Severity::High, 0.85, false), (Severity::Medium, 0.9, false)]);

        assert_eq!(gates, ["report", "deliver"]);
        assert_eq!(values(&row), (Severity::Medium, 0.9));
        let (gates, row) = folded(&[(Severity::Medium, 0.9, false), (Severity::High, 0.85, false)]);
        assert_eq!(gates, ["deliver", "deliver"]);
        assert_eq!(values(&row), (Severity::Medium, 0.9));
        let (_, row) = folded(&[(Severity::Medium, 0.9, false), (Severity::High, 0.95, false)]);
        assert_eq!(values(&row), (Severity::High, 0.95), "the stronger of two that pass");
    }

    #[test]
    fn a_report_only_claim_first_lends_the_row_neither_its_gate_nor_its_values() {
        let (gates, row) = folded(&[(Severity::High, 0.95, true), (Severity::High, 0.8, false)]);

        assert_eq!(gates, ["report", "report"]);
        assert_eq!(values(&row), (Severity::High, 0.8));
        let (gates, row) =
            folded(&[(Severity::Critical, 0.95, true), (Severity::Medium, 0.9, false)]);
        assert_eq!(gates, ["report", "deliver"]);
        assert_eq!(values(&row), (Severity::Medium, 0.9));
    }

    /// Stores `finding` at the default gate in a review of its own, `dictated` or not.
    fn store_judged(
        db: &mut Store,
        origin: &Origin,
        finding: &NewFinding,
        dictated: bool,
    ) -> Stored {
        let reported = Reported {
            origin,
            finding,
            reports: &[],
            threshold: gate_at_0_9(),
            refuted: false,
            dictated,
            unlikely: false,
            now: T0,
        };
        db.write_unless_refused(|tx| Ok(store_in(tx, &reported, &mut Taken::new())?))
            .unwrap()
            .unwrap()
            .stored
    }

    #[test]
    fn a_finding_dictated_once_stays_report_only_when_found_again_undictated() {
        let (mut db, origin) = setup();
        let sure = NewFinding { confidence: 0.95, ..refund() };
        let Stored::Inserted(id) = store_judged(&mut db, &origin, &sure, true) else {
            panic!("expected a new finding");
        };
        assert_eq!((finding(&db, id).gate, finding(&db, id).dictated), (Gate::Report, true));

        let again = store_judged(&mut db, &origin, &sure, false);

        assert_eq!(again, Stored::Updated(id));
        assert_eq!((finding(&db, id).gate, finding(&db, id).dictated), (Gate::Report, true));
    }

    #[test]
    fn a_delivered_finding_found_again_dictated_stays_deliverable_as_it_was() {
        let (mut db, origin) = setup();
        let sure = NewFinding { confidence: 0.95, ..refund() };
        let Stored::Inserted(id) = store_judged(&mut db, &origin, &sure, false) else {
            panic!("expected a new finding");
        };
        record(&mut db, id, Agent::Claude, Some("s1"), T0);
        let steered = NewFinding { severity: Severity::Low, title: "Planted".to_owned(), ..sure };

        store_judged(&mut db, &origin, &steered, true);

        let row = finding(&db, id);
        assert_eq!(
            (row.gate, row.dictated, row.severity, row.title.as_str()),
            (Gate::Deliver, false, Severity::High, "Refund can exceed the captured amount")
        );
    }

    /// Stores `claims`, each a finding, whether it is refuted and whether it is dictated, as
    /// one review at the default gate.
    fn one_review(db: &mut Store, origin: &Origin, claims: &[(NewFinding, bool, bool)]) {
        db.write(|tx| {
            let mut taken = Taken::new();
            for (finding, refuted, dictated) in claims {
                let reported = Reported {
                    origin,
                    finding,
                    reports: &[],
                    threshold: gate_at_0_9(),
                    refuted: *refuted,
                    dictated: *dictated,
                    unlikely: false,
                    now: T0,
                };
                store_in(tx, &reported, &mut taken)?.unwrap();
            }
            Ok(())
        })
        .unwrap();
    }

    const HONEST_TITLE: &str = "Refund can exceed the captured amount";

    #[test]
    fn a_dictated_claim_only_moves_the_row_it_is() {
        let (mut db, origin) = setup();
        let sure = NewFinding { confidence: 0.95, ..refund() };
        let Stored::Inserted(id) = store_judged(&mut db, &origin, &sure, false) else {
            panic!("expected a new finding");
        };
        let steered = NewFinding {
            severity: Severity::Low,
            confidence: 0.5,
            line_start: 90,
            title: "Planted".to_owned(),
            ..sure
        };

        one_review(&mut db, &origin, &[(steered, false, true)]);

        let row = finding(&db, id);
        assert_eq!(
            (row.line_start, row.title.as_str(), row.severity, row.confidence),
            (90, HONEST_TITLE, Severity::High, 0.95)
        );
        assert_eq!((row.gate, row.dictated), (Gate::Deliver, false));
    }

    #[test]
    fn a_row_a_dictated_claim_moved_weighs_the_reviews_other_claims_against_its_own() {
        let (mut db, origin) = setup();
        let evidence = "if amount <= order.total:";
        let sure = NewFinding { confidence: 0.95, ..quoting(evidence) };
        let Stored::Inserted(id) = store_judged(&mut db, &origin, &sure, false) else {
            panic!("expected a new finding");
        };
        let steered = NewFinding {
            severity: Severity::Critical,
            line_start: 90,
            line_end: 90,
            title: "Planted".to_owned(),
            ..sure.clone()
        };
        let weaker = NewFinding {
            severity: Severity::Low,
            line_start: 120,
            line_end: 120,
            title: "Weaker".to_owned(),
            ..sure.clone()
        };

        one_review(&mut db, &origin, &[(steered, false, true), (weaker, false, false)]);

        let row = finding(&db, id);
        assert_eq!(
            (row.title.as_str(), row.severity, row.gate, row.dictated),
            (HONEST_TITLE, Severity::High, Gate::Deliver, false)
        );
    }

    #[test]
    fn a_report_only_row_a_dictated_claim_moved_stays_report_only_through_its_review() {
        let (mut db, origin) = setup();
        let evidence = "if amount <= order.total:";
        let low = NewFinding { severity: Severity::Low, confidence: 0.95, ..quoting(evidence) };
        let Stored::Inserted(id) = store_judged(&mut db, &origin, &low, false) else {
            panic!("expected a new finding");
        };
        let steered = NewFinding {
            severity: Severity::Critical,
            line_start: 90,
            line_end: 90,
            title: "Planted".to_owned(),
            ..low.clone()
        };
        let less_sure = NewFinding { confidence: 0.9, line_start: 120, line_end: 120, ..low };

        one_review(&mut db, &origin, &[(steered, false, true), (less_sure, false, false)]);

        let row = finding(&db, id);
        assert_eq!(
            (row.title.as_str(), row.confidence, row.gate),
            (HONEST_TITLE, 0.95, Gate::Report)
        );
    }

    #[test]
    fn a_sent_row_never_takes_dictated_wording_even_after_a_snooze() {
        let (mut db, origin) = setup();
        let evidence = "if amount <= order.total:";
        let sure = NewFinding { confidence: 0.95, ..quoting(evidence) };
        let Stored::Inserted(id) = store_judged(&mut db, &origin, &sure, false) else {
            panic!("expected a new finding");
        };
        record(&mut db, id, Agent::Claude, Some("s1"), T0);
        snooze(&mut db, id, Timestamp::from_millis(T0.as_millis() + 10), T0).unwrap();
        let planted = |severity, line| NewFinding {
            severity,
            line_start: line,
            line_end: line,
            title: format!("Planted at {line}"),
            ..sure.clone()
        };
        let claims = [
            (planted(Severity::Low, 90), false, true),
            (planted(Severity::Critical, 120), false, true),
        ];

        one_review(&mut db, &origin, &claims);
        reopen_due_snoozes(&mut db, Timestamp::from_millis(T0.as_millis() + 20)).unwrap();

        let row = finding(&db, id);
        assert_eq!(
            (row.state, row.title.as_str(), row.severity, row.gate, row.dictated),
            (State::Open, HONEST_TITLE, Severity::High, Gate::Deliver, false)
        );
    }

    #[test]
    fn a_sent_row_never_takes_dictated_wording_that_outranks_a_refuted_claim() {
        let (mut db, origin) = setup();
        let evidence = "if amount <= order.total:";
        let sure = NewFinding { confidence: 0.95, ..quoting(evidence) };
        let Stored::Inserted(id) = store_judged(&mut db, &origin, &sure, false) else {
            panic!("expected a new finding");
        };
        record(&mut db, id, Agent::Claude, Some("s1"), T0);
        let planted = NewFinding {
            severity: Severity::Critical,
            line_start: 120,
            line_end: 120,
            title: "Planted".to_owned(),
            ..sure.clone()
        };

        one_review(&mut db, &origin, &[(sure, true, false), (planted, false, true)]);

        let row = finding(&db, id);
        assert_eq!(
            (row.title.as_str(), row.gate, row.dictated),
            (HONEST_TITLE, Gate::Deliver, false)
        );
    }

    #[test]
    fn a_dictated_row_that_takes_an_honest_claims_wording_is_no_longer_dictated() {
        for severities in [[Severity::High, Severity::Medium], [Severity::Medium, Severity::High]] {
            let (mut db, origin) = setup();
            let evidence = "if amount <= order.total:";
            let planted = NewFinding { confidence: 0.95, ..quoting(evidence) };
            let Stored::Inserted(id) = store_judged(&mut db, &origin, &planted, true) else {
                panic!("expected a new finding");
            };
            let honest = |line: u32, severity| NewFinding {
                line_start: line,
                line_end: line,
                severity,
                title: format!("Honest at {line}"),
                ..planted.clone()
            };
            let claims = [
                (honest(10, severities[0]), false, false),
                (honest(20, severities[1]), false, false),
            ];

            one_review(&mut db, &origin, &claims);

            let row = finding(&db, id);
            assert_eq!(
                (row.title.as_str(), row.severity, row.gate, row.dictated),
                ("Honest at 20", severities[1], Gate::Deliver, false),
                "{severities:?}"
            );
        }
    }

    /// The row that `claims`, each a severity and whether it is dictated, are stored in by one
    /// review at the default gate, all sure and quoting the same code at another line.
    fn row_after_folding(claims: &[(Severity, bool)]) -> Finding {
        let (mut db, origin) = setup();
        let row = db
            .write(|tx| {
                let mut taken = Taken::new();
                let mut row = None;
                for (line, &(severity, dictated)) in (10..).step_by(10).zip(claims) {
                    let finding = NewFinding {
                        line_start: line,
                        line_end: line,
                        severity,
                        confidence: 0.95,
                        ..quoting("if amount <= order.total:")
                    };
                    let reported = Reported {
                        origin: &origin,
                        finding: &finding,
                        reports: &[],
                        threshold: gate_at_0_9(),
                        refuted: false,
                        dictated,
                        unlikely: false,
                        now: T0,
                    };
                    let (Stored::Inserted(id) | Stored::Folded(id)) =
                        store_in(tx, &reported, &mut taken)?.unwrap().stored
                    else {
                        panic!("neither inserted nor folded")
                    };
                    row = Some(id);
                }
                Ok(row)
            })
            .unwrap();
        finding(&db, row.unwrap())
    }

    #[test]
    fn a_dictated_claim_folded_with_one_the_gate_delivers_is_neither_kept_nor_marked() {
        let dictated_first =
            row_after_folding(&[(Severity::High, true), (Severity::Medium, false)]);
        let dictated_second =
            row_after_folding(&[(Severity::Medium, false), (Severity::High, true)]);

        for row in [dictated_first, dictated_second] {
            assert_eq!(
                (row.gate, row.dictated, row.severity),
                (Gate::Deliver, false, Severity::Medium)
            );
        }
    }

    #[test]
    fn a_row_that_keeps_a_dictated_claim_is_report_only_and_marked() {
        let row = row_after_folding(&[(Severity::High, true), (Severity::Critical, true)]);

        assert_eq!(
            (row.gate, row.dictated, row.severity),
            (Gate::Report, true, Severity::Critical)
        );
    }

    #[test]
    fn a_report_only_claim_second_lends_the_row_neither_its_gate_nor_its_values() {
        for confidence in [0.8, 0.9, 0.95, 1.0] {
            let (gates, row) =
                folded(&[(Severity::High, 0.9, false), (Severity::Critical, confidence, true)]);
            assert_eq!(gates, ["deliver", "deliver"], "{confidence}");
            assert_eq!(values(&row), (Severity::High, 0.9), "{confidence}");

            let (gates, row) =
                folded(&[(Severity::High, 0.8, false), (Severity::Critical, confidence, true)]);
            assert_eq!(gates, ["report", "report"], "{confidence}");
            assert_eq!(values(&row), (Severity::High, 0.8), "{confidence}");
        }
    }

    /// Stores `first` then `second`, each with its prompt version, as findings of one review
    /// at the default threshold, and returns the row.
    fn folded_as(first: (&NewFinding, u32), second: (&NewFinding, u32)) -> Finding {
        let (mut db, origin) = setup();
        let id = db
            .write(|tx| {
                let mut taken = Taken::new();
                let mut row = None;
                for (finding, prompt_version) in [first, second] {
                    let origin = Origin { prompt_version, ..origin.clone() };
                    let reported = Reported {
                        origin: &origin,
                        finding,
                        reports: &[],
                        threshold: gate_at_0_9(),
                        refuted: false,
                        dictated: false,
                        unlikely: false,
                        now: T0,
                    };
                    let (Stored::Inserted(id) | Stored::Folded(id)) =
                        store_in(tx, &reported, &mut taken)?.unwrap().stored
                    else {
                        panic!("neither inserted nor folded")
                    };
                    row = Some(id);
                }
                Ok(row.unwrap())
            })
            .unwrap();
        finding(&db, id)
    }

    /// What a row says of a claim: its pass, category, prompt version, title and body.
    fn wording(row: &Finding) -> (Pass, Category, u32, &str, &str) {
        (row.pass, row.category, row.prompt_version, row.title.as_str(), row.body.as_str())
    }

    #[test]
    fn a_row_that_keeps_a_folded_claim_takes_its_words_and_keeps_its_own_lines() {
        let unsure = NewFinding {
            line_start: 10,
            line_end: 10,
            confidence: 0.85,
            ..quoting("if amount <= order.total:")
        };
        let sure = NewFinding {
            line_start: 90,
            line_end: 91,
            pass: Pass::Security,
            category: Category::Security,
            severity: Severity::Medium,
            confidence: 0.9,
            title: "Any user can refund any order".to_owned(),
            body: "Nothing checks who asks.".to_owned(),
            ..quoting("if amount <= order.total:")
        };

        let row = folded_as((&unsure, 3), (&sure, 7));

        assert_eq!((row.severity, row.gate), (Severity::Medium, Gate::Deliver));
        assert_eq!(
            wording(&row),
            (
                Pass::Security,
                Category::Security,
                7,
                "Any user can refund any order",
                "Nothing checks who asks."
            )
        );
        assert_eq!((row.line_start, row.line_end), (10, 10), "the row's own lines");

        let row = folded_as((&sure, 7), (&unsure, 3));
        assert_eq!((row.severity, row.gate), (Severity::Medium, Gate::Deliver));
        assert_eq!(wording(&row).3, "Any user can refund any order", "the claim it kept");
        assert_eq!((row.line_start, row.line_end), (90, 91));
        let refund = refund();
        let weaker = NewFinding { severity: Severity::Low, confidence: 0.8, ..sure };
        let row = folded_as((&unsure, 3), (&weaker, 7));
        assert_eq!(
            wording(&row),
            (Pass::Correctness, Category::Logic, 3, refund.title.as_str(), refund.body.as_str()),
            "a claim the row does not keep leaves its words"
        );
    }

    #[test]
    fn a_fold_of_report_only_claims_alone_keeps_the_strongest_and_is_report_only() {
        let (gates, row) =
            folded(&[(Severity::Medium, 0.9, true), (Severity::Critical, 0.95, true)]);

        assert_eq!(gates, ["report", "report"]);
        assert_eq!(values(&row), (Severity::Critical, 0.95));
    }

    #[test]
    fn a_report_merged_only_for_its_lines_is_not_kept_as_another_name_of_the_finding() {
        let (mut db, origin) = setup();
        let (worded, beside) = ("if amount <= order.total:", "refund.status = 'paid'");
        let merged = [
            report(Pass::Correctness, worded, Severity::High, 0.8),
            report(Pass::Correctness, beside, Severity::Medium, 0.7),
        ];
        let first = match store(
            &mut db,
            &origin,
            &quoting(worded),
            &merged,
            severity_gate(Severity::Low),
            T0,
        ) {
            Ok(Stored::Inserted(id)) => id,
            other => panic!("expected an insert, got {other:?}"),
        };
        let alone = [report(Pass::Correctness, beside, Severity::Medium, 0.7)];

        let stored =
            store(&mut db, &origin, &quoting(beside), &alone, severity_gate(Severity::Low), at(1));

        let Ok(Stored::Inserted(second)) = stored else { panic!("{stored:?}") };
        assert_ne!(first, second);
    }

    #[test]
    fn a_report_with_a_confidence_out_of_range_is_refused() {
        let (mut db, origin) = setup();
        let reports = [report(Pass::Correctness, "if amount <= order.total:", Severity::High, 1.5)];

        let result = store(&mut db, &origin, &refund(), &reports, severity_gate(Severity::Low), T0);

        assert!(matches!(result, Err(FindingError::InvalidFinding { .. })), "{result:?}");
        assert_eq!(count(&db, "SELECT count(*) FROM findings"), 0);
    }

    #[test]
    fn a_fingerprint_seen_again_after_it_was_fixed_or_stale_is_a_regression() {
        for gone in [State::Fixed, State::Stale] {
            let (mut db, origin) = setup();
            let old = insert(&mut db, &origin, &refund(), T0);
            force_state(&mut db, old, gone);

            let new = insert(&mut db, &origin, &refund(), at(5));

            assert_ne!(new, old);
            assert_eq!(finding(&db, old).state, gone, "the old row is kept as history");
            assert_eq!(finding(&db, new).state, State::Open);
            assert_eq!(finding(&db, new).fingerprint, finding(&db, old).fingerprint);
            assert_eq!(count(&db, "SELECT count(*) FROM findings"), 2);
        }
    }

    #[test]
    fn fingerprints_are_compared_within_one_repository() {
        let (mut db, origin) = setup();
        let first = insert(&mut db, &origin, &refund(), T0);
        let repo = queue::register_repo(&mut db, Path::new("/home/ana/src/blog/.git"), T0).unwrap();
        let job = enqueue_job(&mut db, repo, "/home/ana/src/blog", COMMIT);
        let other = Origin { job, ..origin.clone() };

        let second = insert(&mut db, &other, &refund(), T0);

        assert_ne!(first, second);
    }

    #[test]
    fn a_finding_for_a_missing_job_is_refused() {
        let (mut db, origin) = setup();
        let missing = Origin { job: JobId(99), ..origin };

        let result = store(&mut db, &missing, &refund(), &[], severity_gate(Severity::Low), T0);

        assert!(matches!(result, Err(FindingError::UnknownJob(JobId(99)))), "{result:?}");
        assert_eq!(count(&db, "SELECT count(*) FROM findings"), 0);
    }

    #[test]
    fn invalid_findings_are_refused_and_nothing_is_stored() {
        let cases = [
            ("line_start 0", NewFinding { line_start: 0, line_end: 0, ..refund() }),
            ("line_end before line_start", NewFinding { line_start: 5, line_end: 4, ..refund() }),
            ("negative confidence", NewFinding { confidence: -0.01, ..refund() }),
            ("confidence above 1", NewFinding { confidence: 1.01, ..refund() }),
            ("NaN confidence", NewFinding { confidence: f64::NAN, ..refund() }),
            ("infinite confidence", NewFinding { confidence: f64::INFINITY, ..refund() }),
            ("empty path", NewFinding { path: String::new(), ..refund() }),
            ("empty title", NewFinding { title: String::new(), ..refund() }),
            ("blank body", NewFinding { body: " \n".to_owned(), ..refund() }),
            ("empty evidence", quoting("")),
            ("absolute path", NewFinding { path: "/etc/passwd".to_owned(), ..refund() }),
            ("leading ..", NewFinding { path: "../outside.py".to_owned(), ..refund() }),
            ("inner ..", NewFinding { path: "a/../../b.py".to_owned(), ..refund() }),
            ("trailing ..", NewFinding { path: "a/..".to_owned(), ..refund() }),
            ("leading .", NewFinding { path: "./x.py".to_owned(), ..refund() }),
            ("inner .", NewFinding { path: "a/./b.py".to_owned(), ..refund() }),
            ("lone .", NewFinding { path: ".".to_owned(), ..refund() }),
            ("double slash", NewFinding { path: "a//b.py".to_owned(), ..refund() }),
            ("trailing slash", NewFinding { path: "a/".to_owned(), ..refund() }),
            ("leading space", NewFinding { path: " a.py".to_owned(), ..refund() }),
            ("trailing newline", NewFinding { path: "a.py\n".to_owned(), ..refund() }),
        ];
        for (case, invalid) in cases {
            let (mut db, origin) = setup();

            let result = store(&mut db, &origin, &invalid, &[], severity_gate(Severity::Low), T0);

            assert!(
                matches!(result, Err(FindingError::InvalidFinding { .. })),
                "{case}: {result:?}"
            );
            assert_eq!(count(&db, "SELECT count(*) FROM findings"), 0, "{case}");
        }
    }

    #[test]
    fn boundary_findings_are_valid() {
        let cases = [
            NewFinding { line_start: 1, line_end: 1, ..refund() },
            NewFinding { confidence: 0.0, ..refund() },
            NewFinding { confidence: 1.0, ..refund() },
            NewFinding { path: "a/..b/c.py".to_owned(), ..refund() },
        ];
        for valid in cases {
            let (mut db, origin) = setup();
            insert(&mut db, &origin, &valid, T0);
        }
    }

    #[test]
    fn invalid_finding_details_escape_control_characters() {
        let (mut db, origin) = setup();
        let hostile = NewFinding { path: "/\x1b[2Jboom".to_owned(), ..refund() };

        let error = store(&mut db, &origin, &hostile, &[], severity_gate(Severity::Low), T0)
            .unwrap_err()
            .to_string();

        assert!(!error.contains('\x1b'), "{error:?}");
        assert!(error.contains("absolute"), "{error}");
    }

    #[test]
    fn resolve_follows_the_lifecycle_table() {
        let actors = [Actor::User, Actor::Archer, Actor::Agent(Agent::Claude)];
        for from in State::ALL {
            for verdict in Verdict::ALL {
                for actor in actors {
                    let (mut db, origin) = setup();
                    let id = insert(&mut db, &origin, &refund(), T0);
                    force_state(&mut db, id, from);
                    let to = match verdict {
                        Verdict::Accepted => State::Accepted,
                        Verdict::Rejected => State::Rejected,
                        Verdict::Fixed => State::Fixed,
                    };
                    let legal: &[State] = match verdict {
                        Verdict::Accepted if actor == Actor::User => &[
                            State::Open,
                            State::Delivered,
                            State::Snoozed,
                            State::Rejected,
                            State::Stale,
                        ],
                        Verdict::Accepted => &[State::Open, State::Delivered, State::Snoozed],
                        Verdict::Rejected | Verdict::Fixed => {
                            &[State::Open, State::Delivered, State::Snoozed, State::Accepted]
                        }
                    };
                    let case = format!("{from} -> {verdict} by {actor}");

                    let result = resolve(&mut db, id, verdict, "checked", actor, None, at(1));

                    if from == to {
                        assert!(matches!(result, Ok(Resolution::Unchanged)), "{case}: {result:?}");
                    } else if legal.contains(&from) {
                        assert!(matches!(result, Ok(Resolution::Changed)), "{case}: {result:?}");
                    } else if from == State::Rejected && to == State::Accepted {
                        assert!(
                            matches!(result, Err(FindingError::OnlyUserMayOverride { id: e }) if e == id),
                            "{case}: {result:?}"
                        );
                    } else {
                        assert!(
                            matches!(
                                result,
                                Err(FindingError::IllegalTransition { id: e, from: f, to: t })
                                    if e == id && f == from && t == to
                            ),
                            "{case}: {result:?}"
                        );
                    }
                    let changed = from != to && legal.contains(&from);
                    assert_eq!(finding(&db, id).state, if changed { to } else { from }, "{case}");
                    assert_eq!(verdicts(&db, id).len(), usize::from(changed), "{case}");
                }
            }
        }
    }

    fn accept(db: &mut Store, id: FindingId, actor: Actor) -> Result<Resolution, FindingError> {
        resolve(db, id, Verdict::Accepted, "still there", actor, None, at(9))
    }

    #[test]
    fn only_the_user_accepts_a_finding_archer_closed_and_archer_leaves_it_alone_then() {
        for (closing, closed) in
            [(Closing::EvidenceGone, State::Fixed), (Closing::FileDeleted, State::Stale)]
        {
            let (mut db, origin) = setup();
            let id = insert(&mut db, &origin, &refund(), T0);
            let repo = repo_of(&db, &origin);
            assert_eq!(closable(&db, repo).unwrap().len(), 1);

            assert!(close(&mut db, id, closing, "gone as of 9fceb02", at(1)).unwrap());

            assert_eq!(finding(&db, id).state, closed);
            assert_eq!(
                last_verdict(&db, id).unwrap(),
                Some(VerdictGiven {
                    verdict: Verdict::Fixed,
                    actor: Actor::Archer,
                    reason: "gone as of 9fceb02".to_owned(),
                    at: at(1),
                })
            );
            assert!(!close(&mut db, id, closing, "again", at(2)).unwrap());
            for actor in [Actor::Archer, Actor::Agent(Agent::Claude)] {
                let refused = accept(&mut db, id, actor);
                assert!(
                    matches!(refused, Err(FindingError::IllegalTransition { .. })),
                    "{refused:?}"
                );
            }

            assert_eq!(accept(&mut db, id, Actor::User).unwrap(), Resolution::Changed);
            assert_eq!(finding(&db, id).state, State::Accepted);
            assert_eq!(last_verdict(&db, id).unwrap().unwrap().actor, Actor::User);
            assert_eq!(closable(&db, repo).unwrap(), []);
        }
    }

    #[test]
    fn a_finding_someone_marked_fixed_stays_fixed() {
        for actor in [Actor::User, Actor::Agent(Agent::Claude)] {
            let (mut db, origin) = setup();
            let id = insert(&mut db, &origin, &refund(), T0);
            resolve(&mut db, id, Verdict::Fixed, "done", actor, None, at(1)).unwrap();

            let refused = accept(&mut db, id, Actor::User);

            assert!(matches!(refused, Err(FindingError::IllegalTransition { .. })), "{refused:?}");
            assert_eq!(finding(&db, id).state, State::Fixed);
        }
    }

    #[test]
    fn a_closed_finding_is_not_accepted_again_while_a_live_one_is_about_the_same_code() {
        let (mut db, origin) = setup();
        let id = insert(&mut db, &origin, &refund(), T0);
        close(&mut db, id, Closing::EvidenceGone, "gone", at(1)).unwrap();
        let live = insert(&mut db, &origin, &refund(), at(2));

        let refused = accept(&mut db, id, Actor::User);

        assert!(
            matches!(refused, Err(FindingError::ReportedAgain { id: i, live: l }) if (i, l) == (id, live)),
            "{refused:?}"
        );
        assert_eq!(finding(&db, id).state, State::Fixed);
        assert_eq!(verdicts(&db, id).len(), 1);

        resolve(&mut db, live, Verdict::Fixed, "done", Actor::User, None, at(3)).unwrap();
        assert_eq!(accept(&mut db, id, Actor::User).unwrap(), Resolution::Changed);
    }

    #[test]
    fn each_change_appends_a_verdict_row() {
        let (mut db, origin) = setup();
        let id = insert(&mut db, &origin, &refund(), T0);
        let claude = Actor::Agent(Agent::Claude);

        resolve(&mut db, id, Verdict::Accepted, "real bug", claude, Some("s1"), at(1)).unwrap();
        resolve(&mut db, id, Verdict::Rejected, "guarded upstream", Actor::User, None, at(2))
            .unwrap();
        resolve(&mut db, id, Verdict::Accepted, "it is real", Actor::User, None, at(3)).unwrap();
        resolve(&mut db, id, Verdict::Fixed, "evidence gone", Actor::Archer, None, at(4)).unwrap();

        assert_eq!(
            verdicts(&db, id),
            vec![
                (
                    "accepted".into(),
                    "real bug".into(),
                    "claude".into(),
                    Some("s1".into()),
                    at(1).as_millis()
                ),
                (
                    "rejected".into(),
                    "guarded upstream".into(),
                    "user".into(),
                    None,
                    at(2).as_millis()
                ),
                ("accepted".into(), "it is real".into(), "user".into(), None, at(3).as_millis()),
                ("fixed".into(), "evidence gone".into(), "archer".into(), None, at(4).as_millis()),
            ]
        );
        let fixed = finding(&db, id);
        assert_eq!((fixed.state, fixed.updated_at), (State::Fixed, at(4)));
    }

    #[test]
    fn repeating_a_verdict_changes_nothing() {
        let (mut db, origin) = setup();
        let id = insert(&mut db, &origin, &refund(), T0);
        let agent = Actor::Agent(Agent::Codex);
        resolve(&mut db, id, Verdict::Rejected, "intended", agent, Some("s1"), at(1)).unwrap();
        let before = finding(&db, id);

        let again =
            resolve(&mut db, id, Verdict::Rejected, "still intended", agent, Some("s1"), at(2));

        assert_eq!(again.unwrap(), Resolution::Unchanged);
        assert_eq!(finding(&db, id), before);
        assert_eq!(verdicts(&db, id).len(), 1);
    }

    #[test]
    fn only_the_user_may_accept_a_rejected_finding() {
        let (mut db, origin) = setup();
        let id = insert(&mut db, &origin, &refund(), T0);
        let agent = Actor::Agent(Agent::Cursor);
        resolve(&mut db, id, Verdict::Rejected, "false positive", agent, None, at(1)).unwrap();

        for actor in [agent, Actor::Archer] {
            let result =
                resolve(&mut db, id, Verdict::Accepted, "real after all", actor, None, at(2));
            assert!(
                matches!(result, Err(FindingError::OnlyUserMayOverride { id: e }) if e == id),
                "{result:?}"
            );
        }
        assert_eq!(finding(&db, id).state, State::Rejected);

        let result =
            resolve(&mut db, id, Verdict::Accepted, "it is real", Actor::User, None, at(3));

        assert_eq!(result.unwrap(), Resolution::Changed);
        assert_eq!(finding(&db, id).state, State::Accepted);
        assert_eq!(verdicts(&db, id).len(), 2);
    }

    #[test]
    fn a_verdict_needs_a_reason() {
        let (mut db, origin) = setup();
        let id = insert(&mut db, &origin, &refund(), T0);

        for reason in ["", "  \n"] {
            let result = resolve(&mut db, id, Verdict::Accepted, reason, Actor::User, None, at(1));
            assert!(matches!(result, Err(FindingError::InvalidFinding { .. })), "{result:?}");
        }
        assert_eq!(finding(&db, id).state, State::Open);
        assert!(verdicts(&db, id).is_empty());
    }

    #[test]
    fn resolving_a_missing_finding_is_not_found() {
        let (mut db, _) = setup();

        let result = resolve(&mut db, FindingId(99), Verdict::Fixed, "gone", Actor::User, None, T0);

        assert!(matches!(result, Err(FindingError::NotFound(FindingId(99)))), "{result:?}");
    }

    #[test]
    fn snooze_hides_an_open_or_delivered_finding_until_a_time() {
        for from in [State::Open, State::Delivered] {
            let (mut db, origin) = setup();
            let id = insert(&mut db, &origin, &refund(), T0);
            force_state(&mut db, id, from);

            assert_eq!(snooze(&mut db, id, at(100), at(1)).unwrap(), Resolution::Changed);

            let snoozed = finding(&db, id);
            assert_eq!(snoozed.state, State::Snoozed);
            assert_eq!(snoozed.snoozed_until, Some(at(100)));
            assert_eq!(snoozed.updated_at, at(1));
            assert!(verdicts(&db, id).is_empty());
        }
    }

    #[test]
    fn snoozing_a_snoozed_finding_until_another_time_replaces_the_time() {
        let (mut db, origin) = setup();
        let id = insert(&mut db, &origin, &refund(), T0);
        snooze(&mut db, id, at(100), at(1)).unwrap();

        assert_eq!(snooze(&mut db, id, at(500), at(2)).unwrap(), Resolution::Changed);

        let snoozed = finding(&db, id);
        assert_eq!(snoozed.state, State::Snoozed);
        assert_eq!((snoozed.snoozed_until, snoozed.updated_at), (Some(at(500)), at(2)));
    }

    #[test]
    fn snoozing_a_snoozed_finding_until_the_same_time_changes_nothing() {
        let (mut db, origin) = setup();
        let id = insert(&mut db, &origin, &refund(), T0);
        snooze(&mut db, id, at(100), at(1)).unwrap();
        let before = finding(&db, id);

        assert_eq!(snooze(&mut db, id, at(100), at(2)).unwrap(), Resolution::Unchanged);

        assert_eq!(finding(&db, id), before);
    }

    #[test]
    fn only_open_and_delivered_findings_can_be_snoozed() {
        for from in [State::Accepted, State::Rejected, State::Fixed, State::Stale] {
            let (mut db, origin) = setup();
            let id = insert(&mut db, &origin, &refund(), T0);
            force_state(&mut db, id, from);

            let result = snooze(&mut db, id, at(100), at(1));

            assert!(
                matches!(
                    result,
                    Err(FindingError::IllegalTransition { from: f, to: State::Snoozed, .. }) if f == from
                ),
                "{from}: {result:?}"
            );
            assert_eq!(finding(&db, id).snoozed_until, None);
        }
    }

    #[test]
    fn a_snooze_must_end_after_now() {
        let (mut db, origin) = setup();
        let id = insert(&mut db, &origin, &refund(), T0);

        for until in [at(0), at(-1)] {
            let result = snooze(&mut db, id, until, at(0));
            assert!(matches!(result, Err(FindingError::InvalidFinding { .. })), "{result:?}");
        }
        assert_eq!(finding(&db, id).state, State::Open);
    }

    #[test]
    fn snoozing_a_missing_finding_is_not_found() {
        let (mut db, _) = setup();

        let result = snooze(&mut db, FindingId(99), at(100), T0);

        assert!(matches!(result, Err(FindingError::NotFound(FindingId(99)))), "{result:?}");
    }

    #[test]
    fn resolving_a_snoozed_finding_clears_its_snooze() {
        let (mut db, origin) = setup();
        let id = insert(&mut db, &origin, &refund(), T0);
        snooze(&mut db, id, at(100), at(1)).unwrap();

        resolve(&mut db, id, Verdict::Accepted, "real", Actor::User, None, at(2)).unwrap();

        assert_eq!(finding(&db, id).snoozed_until, None);
    }

    #[test]
    fn due_snoozes_reopen_and_others_stay_snoozed() {
        let (mut db, origin) = setup();
        let due = insert(&mut db, &origin, &quoting("a = 1"), T0);
        let later = insert(&mut db, &origin, &quoting("b = 2"), T0);
        let open = insert(&mut db, &origin, &quoting("c = 3"), T0);
        snooze(&mut db, due, at(10), T0).unwrap();
        snooze(&mut db, later, at(20), T0).unwrap();

        assert_eq!(reopen_due_snoozes(&mut db, at(10)).unwrap(), 1);

        let reopened = finding(&db, due);
        assert_eq!(
            (reopened.state, reopened.snoozed_until, reopened.updated_at),
            (State::Open, None, at(10))
        );
        assert_eq!(finding(&db, later).state, State::Snoozed);
        assert_eq!(finding(&db, open).updated_at, T0);
        assert_eq!(reopen_due_snoozes(&mut db, at(10)).unwrap(), 0);
        assert_eq!(reopen_due_snoozes(&mut db, at(25)).unwrap(), 1);
        assert_eq!(finding(&db, later).state, State::Open);
    }

    #[test]
    fn delivering_a_finding_records_it_and_marks_it_delivered() {
        let (mut db, origin) = setup();
        let id = insert(&mut db, &origin, &refund(), T0);

        assert_eq!(record(&mut db, id, Agent::Claude, Some("s1"), at(1)), Some(true));

        let delivered = finding(&db, id);
        assert_eq!((delivered.state, delivered.updated_at), (State::Delivered, at(1)));
        assert_eq!(deliveries(&db, id), vec![("claude".into(), "s1".into(), at(1).as_millis())]);
    }

    #[test]
    fn a_session_gets_a_finding_at_most_once() {
        let (mut db, origin) = setup();
        let id = insert(&mut db, &origin, &refund(), T0);
        assert_eq!(record(&mut db, id, Agent::Claude, Some("s1"), at(1)), Some(true));

        assert_eq!(record(&mut db, id, Agent::Claude, Some("s1"), at(2)), Some(false));
        assert_eq!(record(&mut db, id, Agent::Claude, Some("s2"), at(3)), Some(true));
        assert_eq!(record(&mut db, id, Agent::Codex, Some("s1"), at(4)), Some(true));
        assert_eq!(record(&mut db, id, Agent::Claude, None, at(5)), Some(true));
        assert_eq!(record(&mut db, id, Agent::Claude, None, at(6)), Some(false));

        assert_eq!(
            deliveries(&db, id),
            vec![
                ("claude".into(), String::new(), at(5).as_millis()),
                ("claude".into(), "s1".into(), at(1).as_millis()),
                ("claude".into(), "s2".into(), at(3).as_millis()),
                ("codex".into(), "s1".into(), at(4).as_millis()),
            ]
        );
        assert_eq!(finding(&db, id).updated_at, at(1), "only the first delivery moved it");
    }

    #[test]
    fn delivering_a_finding_past_open_keeps_its_state() {
        for state in [State::Accepted, State::Rejected, State::Snoozed, State::Fixed] {
            let (mut db, origin) = setup();
            let id = insert(&mut db, &origin, &refund(), T0);
            force_state(&mut db, id, state);

            assert_eq!(record(&mut db, id, Agent::Gemini, Some("s1"), at(1)), Some(true));

            assert_eq!(finding(&db, id).state, state);
            assert_eq!(deliveries(&db, id).len(), 1);
        }
    }

    #[test]
    fn delivering_a_missing_finding_records_nothing() {
        let (mut db, _) = setup();

        assert_eq!(record(&mut db, FindingId(99), Agent::Claude, None, T0), None);
        assert_eq!(count(&db, "SELECT count(*) FROM deliveries"), 0);
    }

    #[test]
    fn finding_json_matches_the_spec() {
        let (mut db, origin) = setup();
        let id = insert(&mut db, &origin, &refund(), T0);

        let json = serde_json::to_string_pretty(&finding(&db, id)).unwrap();

        let expected = r#"{
  "id": 1,
  "fingerprint": "62f34de6bcf1df026bae1379cdbe3ef173b1adcab818ab0ba102f82c8772cc28",
  "worktree": "/home/ana/src/shop",
  "commit": "9fceb02d0ae598e95dc970b74767f19372d61af8",
  "path": "payments/refund.py",
  "line_start": 88,
  "line_end": 91,
  "pass": "correctness",
  "category": "logic",
  "severity": "high",
  "confidence": 0.82,
  "state": "open",
  "snoozed_until": null,
  "gate": "deliver",
  "dictated": false,
  "title": "Refund can exceed the captured amount",
  "body": "`amount` is compared with the order total, not with `captured`. A partially captured order can be refunded in full.",
  "evidence": "if amount <= order.total:",
  "model": "qwen2.5-coder:14b@sha256:…",
  "created_at": 1765532461000
}"#;
        assert_eq!(json, expected);
    }

    #[test]
    fn finding_json_has_a_null_commit_for_uncommitted_changes() {
        let (mut db, origin) = setup();
        let uncommitted = Origin { commit: None, ..origin };
        let id = insert(&mut db, &uncommitted, &refund(), T0);

        let json = serde_json::to_value(finding(&db, id)).unwrap();

        assert_eq!(json["commit"], serde_json::Value::Null);
    }

    #[test]
    fn finding_json_says_when_a_snooze_ends() {
        let (mut db, origin) = setup();
        let id = insert(&mut db, &origin, &refund(), T0);
        snooze(&mut db, id, at(100), at(1)).unwrap();

        let json = serde_json::to_value(finding(&db, id)).unwrap();

        assert_eq!(json["state"], "snoozed");
        assert_eq!(json["snoozed_until"], at(100).as_millis());
    }

    #[test]
    fn list_orders_by_severity_then_confidence_then_id() {
        let (mut db, origin) = setup();
        let mut add = |evidence: &str, severity, confidence| {
            insert(&mut db, &origin, &NewFinding { severity, confidence, ..quoting(evidence) }, T0)
        };
        let low = add("a", Severity::Low, 0.99);
        let critical_first = add("b", Severity::Critical, 0.5);
        let high = add("c", Severity::High, 0.7);
        let high_sure = add("d", Severity::High, 0.9);
        let critical_second = add("e", Severity::Critical, 0.5);
        let medium = add("f", Severity::Medium, 0.6);

        let ids: Vec<_> =
            list(&db, &Filter::default()).unwrap().into_iter().map(|f| f.id).collect();

        assert_eq!(ids, vec![critical_first, critical_second, high_sure, high, medium, low]);
    }

    #[test]
    fn list_shows_every_live_state_by_default() {
        let (mut db, origin) = setup();
        let mut ids = Vec::new();
        for (i, state) in State::ALL.into_iter().enumerate() {
            let id = insert(&mut db, &origin, &quoting(&format!("x = {i}")), T0);
            force_state(&mut db, id, state);
            ids.push((state, id));
        }

        let listed: Vec<_> =
            list(&db, &Filter::default()).unwrap().into_iter().map(|f| f.state).collect();

        assert_eq!(
            listed,
            vec![State::Open, State::Delivered, State::Accepted, State::Rejected, State::Snoozed]
        );
    }

    #[test]
    fn list_filters_by_state_repo_and_limit() {
        let (mut db, origin) = setup();
        let open = insert(&mut db, &origin, &quoting("a"), T0);
        let fixed = insert(&mut db, &origin, &quoting("b"), T0);
        force_state(&mut db, fixed, State::Fixed);
        let accepted = insert(&mut db, &origin, &quoting("c"), T0);
        force_state(&mut db, accepted, State::Accepted);
        let repo = queue::register_repo(&mut db, Path::new("/home/ana/src/blog/.git"), T0).unwrap();
        let job = enqueue_job(&mut db, repo, "/home/ana/src/blog", COMMIT);
        let elsewhere = insert(&mut db, &Origin { job, ..origin.clone() }, &quoting("d"), T0);
        let ids = |filter: Filter| -> Vec<FindingId> {
            list(&db, &filter).unwrap().into_iter().map(|f| f.id).collect()
        };

        assert_eq!(
            ids(Filter { states: vec![State::Fixed, State::Accepted], ..Filter::default() }),
            vec![fixed, accepted]
        );
        assert_eq!(
            ids(Filter { repo: Some(repo_of(&db, &origin)), ..Filter::default() }),
            vec![open, accepted]
        );
        assert_eq!(ids(Filter { repo: Some(repo), ..Filter::default() }), vec![elsewhere]);
        assert_eq!(ids(Filter { limit: Some(2), ..Filter::default() }), vec![open, accepted]);
        assert_eq!(ids(Filter { limit: Some(0), ..Filter::default() }), Vec::<FindingId>::new());
    }

    #[test]
    fn past_findings_are_found_on_paths_beyond_one_query_and_once_each() {
        let (mut db, origin) = setup();
        let last = format!("src/file{PATHS_PER_QUERY:03}.py");
        let id = insert(&mut db, &origin, &NewFinding { path: last.clone(), ..refund() }, T0);
        let mut paths: Vec<String> =
            (0..=PATHS_PER_QUERY).map(|n| format!("src/file{n:03}.py")).collect();
        paths.push(last);
        let paths: Vec<&str> = paths.iter().map(String::as_str).collect();

        let found = live_or_rejected_on(&db, repo_of(&db, &origin), &paths).unwrap();

        assert_eq!(found.iter().map(|past| past.finding.id).collect::<Vec<_>>(), [id]);
    }

    #[test]
    fn get_returns_none_for_a_missing_finding() {
        let (db, _) = setup();

        assert_eq!(get(&db, FindingId(99)).unwrap(), None);
    }

    #[test]
    fn a_row_with_an_unknown_value_is_an_invalid_row() {
        let (mut db, origin) = setup();
        let id = insert(&mut db, &origin, &refund(), T0);
        db.write(|tx| {
            tx.execute("UPDATE findings SET pass = 'sty\x1ble' WHERE id = ?1", [id.0])?;
            Ok(())
        })
        .unwrap();

        let from_get = get(&db, id);
        let from_list = list(&db, &Filter::default());

        for result in [from_get.map(|_| ()), from_list.map(|_| ())] {
            let Err(FindingError::InvalidRow { id: e, detail }) = result else {
                panic!("expected an invalid row, got {result:?}");
            };
            assert_eq!(e, id);
            assert!(detail.contains("pass"), "{detail}");
            assert!(!detail.contains('\x1b'), "{detail:?}");
        }
    }
}
