//! Events: what hooks and commands report, and their one-line JSON encoding.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Deserializer, Serialize};

use crate::agent::Agent;
use crate::git::CommitId;
use crate::time::Timestamp;
use crate::{closed_set, escape};

/// The most `(old, new)` pairs one rewrite event carries; [`rewrite_events`] splits longer
/// rewrites.
pub const MAX_REWRITES: usize = 256;

/// The longest line, in bytes, that [`Event::from_line`] accepts.
pub const MAX_LINE_BYTES: usize = 64 * 1024;

const VERSION: u64 = 2;
/// The version before the worktree's key was `worktree`. It is still read, so that events an
/// older Archer spooled are reviewed after an upgrade.
const REPO_KEY_VERSION: u64 = 1;
const MAX_PATH_BYTES: usize = 4096;
const MAX_SESSION_BYTES: usize = 256;
const MAX_QUOTED_CHARS: usize = 200;

/// Something that happened in a worktree, reported to the engine.
///
/// Every `Event` is valid: the constructors check the same rules as [`Event::from_line`], so
/// [`Event::to_line`] always produces a line that decodes back to the same event.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Event {
    worktree: PathBuf,
    agent: Option<Agent>,
    session: Option<String>,
    transcript: Option<PathBuf>,
    at: Timestamp,
    kind: EventKind,
}

/// What happened, with exactly the data each kind needs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EventKind {
    /// A commit was made.
    Commit(CommitId),
    /// Commits were amended or rebased: 1 to [`MAX_REWRITES`] `(old, new)` pairs.
    Rewrite(Vec<(CommitId, CommitId)>),
    /// An agent finished a turn; its uncommitted changes in the worktree are the target.
    TurnEnd,
    /// You asked for a review.
    Review {
        /// What to review.
        target: ReviewTarget,
        /// Review again even if already done.
        force: bool,
    },
}

/// What a review event asks to review. It serializes as an event's `target`:
/// `{"commit": …}`, `{"range": {"base": …, "head": …}}` or `{"worktree": null}`, with full
/// commit ids.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReviewTarget {
    /// One commit.
    Commit(CommitId),
    /// The commits after `base`, up to and including `head`. The two must differ.
    Range {
        /// The last commit not reviewed.
        base: CommitId,
        /// The last commit reviewed.
        head: CommitId,
    },
    /// The uncommitted changes in the event's worktree.
    Worktree,
}

/// An event that breaks the rules of the event format, or a line that is not one.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum EventError {
    /// The line is longer than [`MAX_LINE_BYTES`].
    #[error(
        "event line is {bytes} bytes, over the {MAX_LINE_BYTES}-byte limit; the sender must split it into smaller events"
    )]
    TooLong {
        /// The line's length in bytes.
        bytes: usize,
    },
    /// The line is not JSON of the event's shape.
    #[error(
        "event line is not a valid event: {detail}; the sender may be a different Archer version"
    )]
    Json {
        /// The parser's report, with control characters escaped and long text cut short.
        detail: String,
    },
    /// The line's `v` is missing, or not a version this Archer reads.
    #[error(
        "event protocol version {} is not supported; this Archer reads versions {REPO_KEY_VERSION} and {VERSION}, so upgrade whichever of Archer and the sender is older",
        found.as_deref().unwrap_or("(missing)")
    )]
    UnsupportedVersion {
        /// The `v` value as JSON, or `None` when the line has no `v`.
        found: Option<String>,
    },
    /// A value or a field breaks a rule of the event format.
    #[error("invalid event: {detail}")]
    Invalid {
        /// Which rule was broken, with control characters escaped and long text cut short.
        detail: String,
    },
}

impl Event {
    /// An event with no agent, session or transcript.
    ///
    /// # Errors
    ///
    /// [`EventError::Invalid`] when `worktree` is not an absolute UTF-8 path of at most 4096
    /// bytes without control characters, when a rewrite has no pairs or more than
    /// [`MAX_REWRITES`], when a review range is empty, or when the event's commit ids mix
    /// SHA-1 and SHA-256.
    pub fn new(worktree: PathBuf, kind: EventKind, at: Timestamp) -> Result<Self, EventError> {
        check_path("worktree", &worktree)?;
        check_kind(&kind)?;
        Ok(Self { worktree, agent: None, session: None, transcript: None, at, kind })
    }

    /// This event, caused by `agent`.
    #[must_use]
    pub fn with_agent(mut self, agent: Agent) -> Self {
        self.agent = Some(agent);
        self
    }

    /// This event, from the agent session `session`.
    ///
    /// # Errors
    ///
    /// [`EventError::Invalid`] when `session` is over 256 bytes or contains a control
    /// character.
    pub fn with_session(mut self, session: String) -> Result<Self, EventError> {
        check_session(&session)?;
        self.session = Some(session);
        Ok(self)
    }

    /// This event, with the transcript file of the agent's session at `transcript`.
    ///
    /// # Errors
    ///
    /// [`EventError::Invalid`] when the event has no agent or is a rewrite, or when
    /// `transcript` is not an absolute UTF-8 path of at most 4096 bytes without control
    /// characters.
    pub fn with_transcript(mut self, transcript: PathBuf) -> Result<Self, EventError> {
        if self.agent.is_none() {
            return Err(invalid(
                "`transcript` is only sent with `agent`, the agent whose session it records"
                    .to_owned(),
            ));
        }
        if matches!(self.kind, EventKind::Rewrite(_)) {
            return Err(invalid("a `rewrite` event takes no `transcript`".to_owned()));
        }
        check_path("transcript", &transcript)?;
        self.transcript = Some(transcript);
        Ok(self)
    }

    /// Absolute path of the worktree the event came from.
    #[must_use]
    pub fn worktree(&self) -> &Path {
        &self.worktree
    }

    /// The agent that caused it, when an adapter knows.
    #[must_use]
    pub fn agent(&self) -> Option<Agent> {
        self.agent
    }

    /// The agent's session id.
    #[must_use]
    pub fn session(&self) -> Option<&str> {
        self.session.as_deref()
    }

    /// Absolute path of the transcript file of the agent's session.
    #[must_use]
    pub fn transcript(&self) -> Option<&Path> {
        self.transcript.as_deref()
    }

    /// When it happened.
    #[must_use]
    pub fn at(&self) -> Timestamp {
        self.at
    }

    /// What happened.
    #[must_use]
    pub fn kind(&self) -> &EventKind {
        &self.kind
    }

    /// Encodes the event as one line of JSON of at most [`MAX_LINE_BYTES`], without a
    /// trailing newline. The encoding is deterministic and omits absent optional fields.
    #[must_use]
    pub fn to_line(&self) -> String {
        // Cannot fail: every field serializes to a string, a number, a boolean or an array.
        serde_json::to_string(&WireEvent::from_event(self)).unwrap_or_default()
    }

    /// Decodes one line produced by [`Event::to_line`], by any other version 2 sender, or by
    /// a version 1 sender, which named the worktree `repo`.
    ///
    /// # Errors
    ///
    /// [`EventError::TooLong`] before parsing a line over [`MAX_LINE_BYTES`], then
    /// [`EventError::UnsupportedVersion`] when `v` is not `1` or `2`, [`EventError::Json`]
    /// when the line does not have the event's shape, and [`EventError::Invalid`] when a value
    /// or a field breaks the rules for its kind.
    pub fn from_line(line: &str) -> Result<Self, EventError> {
        if line.len() > MAX_LINE_BYTES {
            return Err(EventError::TooLong { bytes: line.len() });
        }
        let object: serde_json::Map<String, serde_json::Value> =
            serde_json::from_str(line).map_err(json_error)?;
        let found = object.get("v");
        let Some(version) = found
            .and_then(serde_json::Value::as_u64)
            .filter(|v| [REPO_KEY_VERSION, VERSION].contains(v))
        else {
            return Err(EventError::UnsupportedVersion {
                found: found.map(|v| sanitize(&v.to_string())),
            });
        };
        // `WireEvent` takes the worktree under either key, so each version refuses the other's.
        let other_versions_key = if version == REPO_KEY_VERSION { "worktree" } else { "repo" };
        if object.contains_key(other_versions_key) {
            return Err(EventError::Json {
                detail: format!(
                    "unknown field `{other_versions_key}` in a version {version} event"
                ),
            });
        }
        let wire: WireEvent = serde_json::from_str(line).map_err(json_error)?;
        wire.into_event()
    }
}

/// Splits a rewrite into events of at most [`MAX_REWRITES`] pairs, each copying `base`'s
/// worktree, agent, session and time. `base`'s kind and transcript are ignored, because a
/// rewrite carries no transcript. No pairs gives no events.
///
/// # Errors
///
/// [`EventError::Invalid`] when the commit ids within one event mix SHA-1 and SHA-256.
pub fn rewrite_events(
    base: &Event,
    pairs: Vec<(CommitId, CommitId)>,
) -> Result<Vec<Event>, EventError> {
    let mut pairs = pairs.into_iter();
    let mut events = Vec::new();
    loop {
        let chunk: Vec<_> = pairs.by_ref().take(MAX_REWRITES).collect();
        if chunk.is_empty() {
            return Ok(events);
        }
        let mut event = Event::new(base.worktree.clone(), EventKind::Rewrite(chunk), base.at)?;
        event.agent = base.agent;
        event.session.clone_from(&base.session);
        events.push(event);
    }
}

fn check_path(field: &str, path: &Path) -> Result<(), EventError> {
    let Some(text) = path.to_str() else {
        return Err(invalid(format!(
            "`{field}` {} is not valid UTF-8; Archer needs UTF-8 paths",
            quote(&path.to_string_lossy())
        )));
    };
    if text.len() > MAX_PATH_BYTES {
        return Err(invalid(format!(
            "`{field}` is {} bytes, over the {MAX_PATH_BYTES}-byte limit",
            text.len()
        )));
    }
    if text.chars().any(char::is_control) {
        return Err(invalid(format!("`{field}` {} contains a control character", quote(text))));
    }
    if !path.is_absolute() {
        return Err(invalid(format!("`{field}` must be an absolute path, not {}", quote(text))));
    }
    Ok(())
}

fn check_kind(kind: &EventKind) -> Result<(), EventError> {
    match kind {
        EventKind::Rewrite(pairs) => {
            if !(1..=MAX_REWRITES).contains(&pairs.len()) {
                return Err(invalid(format!(
                    "`rewrites` has {} pairs; it needs 1 to {MAX_REWRITES}",
                    pairs.len()
                )));
            }
            check_same_length(pairs.iter().flat_map(|(old, new)| [old, new]))
        }
        EventKind::Review { target: ReviewTarget::Range { base, head }, .. } => {
            check_same_length([base, head])?;
            if base == head {
                return Err(invalid(format!(
                    "the review range from {} to itself is empty",
                    quote(base.as_str())
                )));
            }
            Ok(())
        }
        EventKind::Commit(_) | EventKind::TurnEnd | EventKind::Review { .. } => Ok(()),
    }
}

fn check_same_length<'a>(ids: impl IntoIterator<Item = &'a CommitId>) -> Result<(), EventError> {
    let mut lengths = ids.into_iter().map(|id| id.as_str().len());
    let first = lengths.next();
    if lengths.any(|length| Some(length) != first) {
        return Err(invalid(
            "the event mixes SHA-1 and SHA-256 commit ids; all must come from one repository"
                .to_owned(),
        ));
    }
    Ok(())
}

fn check_session(session: &str) -> Result<(), EventError> {
    if session.len() > MAX_SESSION_BYTES {
        return Err(invalid(format!(
            "`session` is {} bytes, over the {MAX_SESSION_BYTES}-byte limit",
            session.len()
        )));
    }
    if session.chars().any(char::is_control) {
        return Err(invalid(format!("`session` {} contains a control character", quote(session))));
    }
    Ok(())
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct WireEvent {
    v: u64,
    kind: EventType,
    #[serde(alias = "repo")]
    worktree: String,
    #[serde(default, deserialize_with = "present", skip_serializing_if = "Option::is_none")]
    target: Option<WireTarget>,
    #[serde(default, deserialize_with = "present", skip_serializing_if = "Option::is_none")]
    force: Option<bool>,
    #[serde(default, deserialize_with = "present", skip_serializing_if = "Option::is_none")]
    rewrites: Option<Vec<(String, String)>>,
    #[serde(default, deserialize_with = "present", skip_serializing_if = "Option::is_none")]
    agent: Option<Agent>,
    #[serde(default, deserialize_with = "present", skip_serializing_if = "Option::is_none")]
    session: Option<String>,
    #[serde(default, deserialize_with = "present", skip_serializing_if = "Option::is_none")]
    transcript: Option<String>,
    at: i64,
}

closed_set! {
    /// What kind of event arrived: an event's `kind`, which [`EventKind`] carries with its data.
    EventType as "event kind" {
        /// A commit was made.
        Commit = "commit",
        /// Commits were amended or rebased.
        Rewrite = "rewrite",
        /// An agent finished a turn.
        TurnEnd = "turn_end",
        /// You asked for a review.
        Review = "review",
    }
}

impl From<&EventKind> for EventType {
    fn from(kind: &EventKind) -> Self {
        match kind {
            EventKind::Commit(_) => EventType::Commit,
            EventKind::Rewrite(_) => EventType::Rewrite,
            EventKind::TurnEnd => EventType::TurnEnd,
            EventKind::Review { .. } => EventType::Review,
        }
    }
}

impl EventType {
    fn required_fields(self) -> &'static str {
        match self {
            EventType::Commit => {
                "a `commit` event needs a `{\"commit\": <sha>}` target and takes no `rewrites` or `force`"
            }
            EventType::Rewrite => {
                "a `rewrite` event needs `rewrites` and takes no `target` or `force`"
            }
            EventType::TurnEnd => {
                "a `turn_end` event needs a `{\"worktree\": null}` target and takes no `rewrites` or `force`"
            }
            EventType::Review => "a `review` event needs a `target` and takes no `rewrites`",
        }
    }
}

/// The one spelling of a target, in an event and wherever else Archer prints one.
#[derive(Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
enum WireTarget {
    Commit(String),
    Range { base: String, head: String },
    Worktree(()),
}

impl From<&ReviewTarget> for WireTarget {
    fn from(target: &ReviewTarget) -> Self {
        match target {
            ReviewTarget::Commit(id) => WireTarget::Commit(id.to_string()),
            ReviewTarget::Range { base, head } => {
                WireTarget::Range { base: base.to_string(), head: head.to_string() }
            }
            ReviewTarget::Worktree => WireTarget::Worktree(()),
        }
    }
}

impl Serialize for ReviewTarget {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        WireTarget::from(self).serialize(serializer)
    }
}

/// An optional field may be left out but not sent as `null`, so every event has one spelling.
fn present<'de, D, T>(deserializer: D) -> Result<Option<T>, D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de>,
{
    T::deserialize(deserializer).map(Some)
}

impl WireEvent {
    fn from_event(event: &Event) -> Self {
        let (target, force, rewrites) = match &event.kind {
            EventKind::Commit(id) => (Some(WireTarget::Commit(id.to_string())), None, None),
            EventKind::Rewrite(pairs) => {
                let pairs = pairs.iter().map(|(old, new)| (old.to_string(), new.to_string()));
                (None, None, Some(pairs.collect()))
            }
            EventKind::TurnEnd => (Some(WireTarget::Worktree(())), None, None),
            EventKind::Review { target, force } => {
                (Some(WireTarget::from(target)), force.then_some(true), None)
            }
        };
        Self {
            v: VERSION,
            kind: EventType::from(&event.kind),
            // Lossless: `check_path` admits only UTF-8 paths.
            worktree: event.worktree.to_string_lossy().into_owned(),
            target,
            force,
            rewrites,
            agent: event.agent,
            session: event.session.clone(),
            transcript: event.transcript.as_ref().map(|path| path.to_string_lossy().into_owned()),
            at: event.at.as_millis(),
        }
    }

    fn into_event(self) -> Result<Event, EventError> {
        let kind = match (self.kind, self.target, self.rewrites, self.force) {
            (EventType::Commit, Some(WireTarget::Commit(id)), None, None) => {
                EventKind::Commit(commit_id(&id)?)
            }
            (EventType::Rewrite, None, Some(pairs), None) => EventKind::Rewrite(
                pairs
                    .iter()
                    .map(|(old, new)| Ok((commit_id(old)?, commit_id(new)?)))
                    .collect::<Result<_, EventError>>()?,
            ),
            (EventType::TurnEnd, Some(WireTarget::Worktree(())), None, None) => EventKind::TurnEnd,
            (EventType::Review, Some(target), None, force) => {
                EventKind::Review { target: review_target(target)?, force: force.unwrap_or(false) }
            }
            (kind, ..) => return Err(invalid(kind.required_fields().to_owned())),
        };
        let mut event =
            Event::new(PathBuf::from(self.worktree), kind, Timestamp::from_millis(self.at))?;
        if let Some(agent) = self.agent {
            event = event.with_agent(agent);
        }
        if let Some(session) = self.session {
            event = event.with_session(session)?;
        }
        if let Some(transcript) = self.transcript {
            event = event.with_transcript(PathBuf::from(transcript))?;
        }
        Ok(event)
    }
}

fn review_target(target: WireTarget) -> Result<ReviewTarget, EventError> {
    Ok(match target {
        WireTarget::Commit(id) => ReviewTarget::Commit(commit_id(&id)?),
        WireTarget::Range { base, head } => {
            ReviewTarget::Range { base: commit_id(&base)?, head: commit_id(&head)? }
        }
        WireTarget::Worktree(()) => ReviewTarget::Worktree,
    })
}

fn commit_id(text: &str) -> Result<CommitId, EventError> {
    text.parse().map_err(|_| {
        invalid(format!(
            "{} is not a commit id: expected 40 or 64 lowercase hexadecimal characters",
            quote(text)
        ))
    })
}

fn invalid(detail: String) -> EventError {
    EventError::Invalid { detail }
}

#[expect(clippy::needless_pass_by_value, reason = "used as a `map_err` callback")]
fn json_error(error: serde_json::Error) -> EventError {
    EventError::Json { detail: sanitize(&error.to_string()) }
}

fn quote(untrusted: &str) -> String {
    format!("`{}`", sanitize(untrusted))
}

/// Event text comes from other programs and ends up in logs and on the terminal, so it must
/// not carry escape sequences or flood the output.
fn sanitize(untrusted: &str) -> String {
    escape::for_display_truncated(untrusted, MAX_QUOTED_CHARS).into_owned()
}

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};

    use super::*;

    const SPEC_LINE: &str = r#"{"v":2,"kind":"commit","worktree":"/home/ana/src/shop","target":{"commit":"9fceb02d0ae598e95dc970b74767f19372d61af8"},"agent":"claude","session":"5f1c…","at":1765532400000}"#;
    const WORKTREE: &str = "/home/ana/src/shop";
    const TRANSCRIPT: &str = "/home/ana/.claude/projects/shop/5f1c.jsonl";
    const AT: i64 = 1_765_532_400_000;
    const SHA_A: &str = "9fceb02d0ae598e95dc970b74767f19372d61af8";
    const SHA_B: &str = "e83c5163316f89bfbde7d9ab23ca2e25604af290";
    const SHA_256_A: &str = "2d711642b726b04401627ca9fbac32f5c8530fb1903cc4db02258717921a4881";
    const SHA_256_B: &str = "af1349b9f5f9a1a6a0404dea36dcc9499bcb25c9adc112b7cc9a93cae41f3262";

    fn id(text: &str) -> CommitId {
        text.parse().unwrap()
    }

    fn new(worktree: &str, kind: EventKind) -> Result<Event, EventError> {
        Event::new(PathBuf::from(worktree), kind, Timestamp::from_millis(AT))
    }

    fn event(kind: EventKind) -> Event {
        new(WORKTREE, kind)
            .unwrap()
            .with_agent(Agent::Claude)
            .with_session("5f1c…".to_owned())
            .unwrap()
    }

    fn pairs(count: usize) -> Vec<(CommitId, CommitId)> {
        (0..count).map(|n| (id(&format!("{n:040x}")), id(&format!("{:040x}", n + 1)))).collect()
    }

    fn sha256_pairs(count: usize) -> Vec<(CommitId, CommitId)> {
        (0..count).map(|n| (id(&format!("{n:064x}")), id(&format!("{:064x}", n + 1)))).collect()
    }

    fn review(target: ReviewTarget) -> EventKind {
        EventKind::Review { target, force: false }
    }

    fn range(base: &str, head: &str) -> ReviewTarget {
        ReviewTarget::Range { base: id(base), head: id(head) }
    }

    fn commit_json() -> Value {
        serde_json::from_str(SPEC_LINE).unwrap()
    }

    fn decode(value: &Value) -> Result<Event, EventError> {
        Event::from_line(&value.to_string())
    }

    fn with(mut value: Value, field: &str, field_value: Value) -> Value {
        value[field] = field_value;
        value
    }

    fn without(mut value: Value, field: &str) -> Value {
        value.as_object_mut().unwrap().remove(field);
        value
    }

    fn assert_invalid(value: &Value) {
        assert!(
            matches!(decode(value), Err(EventError::Invalid { .. })),
            "expected Invalid for {value}, got {:?}",
            decode(value)
        );
    }

    fn assert_json_error(value: &Value) {
        assert!(
            matches!(decode(value), Err(EventError::Json { .. })),
            "expected Json for {value}, got {:?}",
            decode(value)
        );
    }

    fn assert_invalid_because(value: &Value, detail: &str) {
        assert_eq!(decode(value), Err(EventError::Invalid { detail: detail.to_owned() }));
    }

    fn assert_rejected(result: Result<Event, EventError>) {
        match result {
            Err(EventError::Invalid { .. }) => {}
            other => panic!("expected Invalid, got {other:?}"),
        }
    }

    fn assert_round_trips(event: &Event) {
        let line = event.to_line();
        assert!(!line.contains('\n'), "{line}");
        assert_eq!(Event::from_line(&line).as_ref(), Ok(event));
    }

    #[test]
    fn spec_example_decodes_and_reencodes_to_the_same_line() {
        let decoded = Event::from_line(SPEC_LINE).unwrap();
        assert_eq!(decoded, event(EventKind::Commit(id(SHA_A))));
        assert_eq!(decoded.worktree(), Path::new(WORKTREE));
        assert_eq!(decoded.agent(), Some(Agent::Claude));
        assert_eq!(decoded.session(), Some("5f1c…"));
        assert_eq!(decoded.at(), Timestamp::from_millis(AT));
        assert_eq!(decoded.kind(), &EventKind::Commit(id(SHA_A)));
        assert_eq!(serde_json::from_str::<Value>(&decoded.to_line()).unwrap(), commit_json());
        assert_eq!(decoded.to_line(), SPEC_LINE);
    }

    #[test]
    fn every_constructed_event_round_trips() {
        let longest_worktree = format!("/{}", "\"".repeat(MAX_PATH_BYTES - 1));
        let worktrees: [&str; 8] = [
            WORKTREE,
            "/",
            "/a \"quoted\" \\ path/é",
            &longest_worktree,
            "relative",
            "/a\0b",
            "/a\nb",
            &format!("/{}", "a".repeat(MAX_PATH_BYTES)),
        ];
        let mut kinds = vec![
            EventKind::Commit(id(SHA_A)),
            EventKind::Commit(id(SHA_256_A)),
            EventKind::Rewrite(pairs(1)),
            EventKind::Rewrite(pairs(MAX_REWRITES)),
            EventKind::Rewrite(sha256_pairs(MAX_REWRITES)),
            EventKind::Rewrite(Vec::new()),
            EventKind::Rewrite(pairs(MAX_REWRITES + 1)),
            EventKind::Rewrite(vec![(id(SHA_A), id(SHA_256_A))]),
            EventKind::TurnEnd,
        ];
        for target in [
            ReviewTarget::Commit(id(SHA_A)),
            range(SHA_A, SHA_B),
            range(SHA_256_A, SHA_256_B),
            range(SHA_A, SHA_A),
            range(SHA_A, SHA_256_A),
            ReviewTarget::Worktree,
        ] {
            for force in [false, true] {
                kinds.push(EventKind::Review { target: target.clone(), force });
            }
        }
        let sessions: [&str; 5] = [
            "",
            "5f1c…",
            &"\\".repeat(MAX_SESSION_BYTES),
            &"x".repeat(MAX_SESSION_BYTES + 1),
            "a\nb",
        ];
        let transcripts: [&str; 5] = [
            TRANSCRIPT,
            &longest_worktree,
            "relative.jsonl",
            "/a\nb",
            &format!("/{}", "a".repeat(MAX_PATH_BYTES)),
        ];

        let mut accepted = 0;
        let mut rejected = 0;
        let mut check = |result: Result<Event, EventError>| match result {
            Ok(event) => {
                assert_round_trips(&event);
                accepted += 1;
            }
            Err(_) => rejected += 1,
        };
        for worktree in worktrees {
            for kind in &kinds {
                check(new(worktree, kind.clone()));
            }
        }
        for session in sessions {
            for agent in Agent::ALL {
                for at in [i64::MIN, -1, 0, i64::MAX] {
                    let base =
                        Event::new(WORKTREE.into(), EventKind::TurnEnd, Timestamp::from_millis(at));
                    check(base.unwrap().with_agent(agent).with_session(session.to_owned()));
                }
            }
        }
        for transcript in transcripts {
            for kind in &kinds {
                let base = new(WORKTREE, kind.clone()).map(|event| event.with_agent(Agent::Claude));
                check(base.and_then(|event| event.with_transcript(transcript.into())));
            }
        }
        assert!(accepted > 0 && rejected > 0, "{accepted} accepted, {rejected} rejected");
    }

    #[test]
    fn the_constructors_reject_what_the_decoder_rejects() {
        assert_rejected(new("src/shop", EventKind::TurnEnd));
        assert_rejected(new("", EventKind::TurnEnd));
        assert_rejected(new("/a\0b", EventKind::TurnEnd));
        assert_rejected(new("/a\u{1b}[31m", EventKind::TurnEnd));
        assert_rejected(new(&format!("/{}", "a".repeat(MAX_PATH_BYTES)), EventKind::TurnEnd));
        assert!(new(&format!("/{}", "a".repeat(MAX_PATH_BYTES - 1)), EventKind::TurnEnd).is_ok());

        assert_rejected(new(WORKTREE, EventKind::Rewrite(Vec::new())));
        assert_rejected(new(WORKTREE, EventKind::Rewrite(pairs(MAX_REWRITES + 1))));
        let mut mixed = pairs(2);
        mixed.extend(sha256_pairs(1));
        assert_rejected(new(WORKTREE, EventKind::Rewrite(mixed)));
        assert_rejected(new(WORKTREE, EventKind::Rewrite(vec![(id(SHA_256_A), id(SHA_A))])));
        assert_rejected(new(WORKTREE, review(range(SHA_A, SHA_256_A))));
        assert_rejected(new(WORKTREE, review(range(SHA_A, SHA_A))));

        let base = new(WORKTREE, EventKind::TurnEnd).unwrap();
        assert_rejected(base.clone().with_session("x".repeat(MAX_SESSION_BYTES + 1)));
        assert_rejected(base.clone().with_session("a\nb".to_owned()));

        assert_rejected(base.clone().with_transcript(TRANSCRIPT.into()));
        let claude = base.with_agent(Agent::Claude);
        assert!(claude.clone().with_transcript(TRANSCRIPT.into()).is_ok());
        assert_rejected(claude.clone().with_transcript("5f1c.jsonl".into()));
        assert_rejected(claude.clone().with_transcript("/a\nb".into()));
        assert_rejected(claude.with_transcript(format!("/{}", "a".repeat(MAX_PATH_BYTES)).into()));
        let rewrite =
            new(WORKTREE, EventKind::Rewrite(pairs(1))).unwrap().with_agent(Agent::Claude);
        assert_rejected(rewrite.with_transcript(TRANSCRIPT.into()));
    }

    #[cfg(unix)]
    #[test]
    fn a_non_utf8_worktree_is_rejected() {
        use std::ffi::OsStr;
        use std::os::unix::ffi::OsStrExt;

        let worktree = PathBuf::from(OsStr::from_bytes(b"/home/\xff"));
        assert_rejected(Event::new(
            worktree.clone(),
            EventKind::TurnEnd,
            Timestamp::from_millis(AT),
        ));
        assert_eq!(
            event(EventKind::TurnEnd).with_transcript(worktree),
            Err(EventError::Invalid {
                detail:
                    "`transcript` `/home/\u{FFFD}` is not valid UTF-8; Archer needs UTF-8 paths"
                        .to_owned()
            })
        );
    }

    #[test]
    fn encoding_omits_absent_fields_and_a_false_force() {
        let bare = new(WORKTREE, review(ReviewTarget::Worktree)).unwrap();
        assert_eq!(
            bare.to_line(),
            r#"{"v":2,"kind":"review","worktree":"/home/ana/src/shop","target":{"worktree":null},"at":1765532400000}"#
        );
        let forced =
            event(EventKind::Review { target: ReviewTarget::Commit(id(SHA_A)), force: true });
        let value: Value = serde_json::from_str(&forced.to_line()).unwrap();
        assert_eq!(value["force"], json!(true));
        let rewrite: Value =
            serde_json::from_str(&event(EventKind::Rewrite(pairs(1))).to_line()).unwrap();
        assert_eq!(rewrite.get("target"), None);
        assert_eq!(rewrite["rewrites"], json!([[format!("{:040x}", 0), format!("{:040x}", 1)]]));
    }

    #[test]
    fn a_missing_or_unknown_version_is_unsupported() {
        let cases = [
            (without(commit_json(), "v"), None),
            (with(commit_json(), "v", json!(3)), Some("3")),
            (with(commit_json(), "v", json!(0)), Some("0")),
            (with(commit_json(), "v", json!("2")), Some("\"2\"")),
            (with(commit_json(), "v", json!(2.0)), Some("2.0")),
            (with(commit_json(), "v", Value::Null), Some("null")),
        ];
        for (value, found) in cases {
            assert_eq!(
                decode(&value),
                Err(EventError::UnsupportedVersion { found: found.map(str::to_owned) })
            );
        }
    }

    #[test]
    fn the_version_is_checked_before_any_other_rule() {
        let future = json!({"v": 3, "kind": "teleport", "worktree": "relative", "new_field": [1]});
        assert!(matches!(decode(&future), Err(EventError::UnsupportedVersion { .. })));
    }

    #[test]
    fn a_review_target_serializes_as_an_events_target() {
        let targets = [
            (ReviewTarget::Commit(id(SHA_A)), json!({"commit": SHA_A})),
            (range(SHA_A, SHA_B), json!({"range": {"base": SHA_A, "head": SHA_B}})),
            (ReviewTarget::Worktree, json!({"worktree": null})),
        ];
        for (target, expected) in targets {
            let line: Value =
                serde_json::from_str(&event(review(target.clone())).to_line()).unwrap();

            assert_eq!(serde_json::to_value(&target).unwrap(), expected);
            assert_eq!(line["target"], expected);
        }
    }

    #[test]
    fn an_unsupported_version_names_the_versions_this_archer_reads() {
        let message = decode(&with(commit_json(), "v", json!(3))).unwrap_err().to_string();

        assert_eq!(
            message,
            "event protocol version 3 is not supported; this Archer reads versions 1 and 2, so \
             upgrade whichever of Archer and the sender is older"
        );
    }

    #[test]
    fn a_version_1_line_from_an_older_sender_names_the_worktree_repo_and_decodes() {
        let line = r#"{"v":1,"kind":"commit","repo":"/home/ana/src/shop","target":{"commit":"9fceb02d0ae598e95dc970b74767f19372d61af8"},"agent":"claude","session":"5f1c…","at":1765532400000}"#;

        let decoded = Event::from_line(line).unwrap();

        assert_eq!(decoded, event(EventKind::Commit(id(SHA_A))));
        assert_eq!(decoded.to_line(), SPEC_LINE);
    }

    #[test]
    fn each_version_names_the_worktree_with_its_own_key_only() {
        let version_1 =
            with(with(without(commit_json(), "worktree"), "v", json!(1)), "repo", json!(WORKTREE));
        assert_eq!(decode(&version_1), Ok(event(EventKind::Commit(id(SHA_A)))));
        let cases = [
            (
                with(version_1, "worktree", json!(WORKTREE)),
                "unknown field `worktree` in a version 1 event",
            ),
            (
                with(commit_json(), "repo", json!(WORKTREE)),
                "unknown field `repo` in a version 2 event",
            ),
            (
                with(without(commit_json(), "worktree"), "repo", json!(WORKTREE)),
                "unknown field `repo` in a version 2 event",
            ),
        ];
        for (value, detail) in cases {
            assert_eq!(decode(&value), Err(EventError::Json { detail: detail.to_owned() }));
        }
    }

    #[test]
    fn a_line_at_the_limit_is_measured_and_one_byte_more_is_too_long() {
        let line = format!("{}{}", event(EventKind::TurnEnd).to_line(), " ".repeat(MAX_LINE_BYTES));
        let at_limit = &line[..MAX_LINE_BYTES];
        assert_eq!(Event::from_line(at_limit), Ok(event(EventKind::TurnEnd)));
        let over = &line[..=MAX_LINE_BYTES];
        assert_eq!(Event::from_line(over), Err(EventError::TooLong { bytes: MAX_LINE_BYTES + 1 }));
    }

    #[test]
    fn the_longest_valid_event_fits_in_one_line() {
        // With control characters refused, `"` and `\` are the only characters JSON
        // escapes, each to 2 bytes. A rewrite carries the most commit ids and every other
        // kind the longest target, but only the others may carry a transcript, so the
        // longest line a valid event encodes to is one of these two.
        let longest_path = || PathBuf::from(format!("/{}", "\"".repeat(MAX_PATH_BYTES - 1)));
        let longest = |kind| {
            Event::new(longest_path(), kind, Timestamp::from_millis(i64::MIN))
                .unwrap()
                .with_agent(Agent::Claude)
                .with_session("\\".repeat(MAX_SESSION_BYTES))
                .unwrap()
        };
        let rewrite = longest(EventKind::Rewrite(sha256_pairs(MAX_REWRITES)));
        let with_transcript =
            longest(EventKind::Review { target: range(SHA_256_A, SHA_256_B), force: true })
                .with_transcript(longest_path())
                .unwrap();
        for event in [rewrite, with_transcript] {
            let line = event.to_line();
            assert!(line.len() <= MAX_LINE_BYTES, "{} bytes", line.len());
            assert_eq!(Event::from_line(&line), Ok(event));
        }
    }

    #[test]
    fn a_line_that_is_not_an_event_object_is_a_json_error() {
        for line in ["", "not json", "[1]", "1", "null", "{\"v\":1", r#"{"v":1}{"v":1}"#] {
            assert!(
                matches!(Event::from_line(line), Err(EventError::Json { .. })),
                "{line:?} gave {:?}",
                Event::from_line(line)
            );
        }
        let positional = json!([1, "turn_end", "/r", {"worktree": null}, 0]);
        assert_json_error(&positional);
    }

    #[test]
    fn unknown_fields_null_optionals_and_wrong_types_are_json_errors() {
        assert_json_error(&with(commit_json(), "extra", json!(1)));
        assert_json_error(&with(commit_json(), "kind", json!("teleport")));
        assert_json_error(&with(commit_json(), "agent", json!("aider")));
        assert_json_error(&with(commit_json(), "at", json!("yesterday")));
        assert_json_error(&with(commit_json(), "worktree", json!(7)));
        assert_json_error(&without(commit_json(), "worktree"));
        assert_json_error(&without(commit_json(), "at"));
        for field in ["target", "agent", "session", "transcript", "force", "rewrites"] {
            assert_json_error(&with(commit_json(), field, Value::Null));
        }
    }

    #[test]
    fn malformed_targets_and_pairs_are_json_errors() {
        assert_json_error(&with(commit_json(), "target", json!({"worktree": {}})));
        assert_json_error(&with(
            commit_json(),
            "target",
            json!({"commit": SHA_A, "worktree": null}),
        ));
        assert_json_error(&with(commit_json(), "target", json!({"tree": SHA_A})));
        let review = with(commit_json(), "kind", json!("review"));
        assert_json_error(&with(
            review,
            "target",
            json!({"range": {"base": SHA_A, "head": SHA_B, "tip": SHA_B}}),
        ));
        let rewrite = without(with(commit_json(), "kind", json!("rewrite")), "target");
        assert_json_error(&with(rewrite.clone(), "rewrites", json!([[SHA_A]])));
        assert_json_error(&with(rewrite, "rewrites", json!([[SHA_A, SHA_B, SHA_A]])));
    }

    #[test]
    fn worktree_must_be_absolute_short_and_free_of_control_characters() {
        assert_invalid(&with(commit_json(), "worktree", json!("src/shop")));
        assert_invalid(&with(commit_json(), "worktree", json!("")));
        assert_invalid(&with(commit_json(), "worktree", json!("/a\u{0}b")));
        assert_invalid(&with(commit_json(), "worktree", json!("/a\u{1b}[31m")));
        assert_invalid(&with(
            commit_json(),
            "worktree",
            json!(format!("/{}", "a".repeat(MAX_PATH_BYTES))),
        ));
    }

    #[test]
    fn rewrites_must_have_between_one_and_max_pairs() {
        let rewrite = without(with(commit_json(), "kind", json!("rewrite")), "target");
        let pairs_json = |count: usize| {
            Value::Array(
                pairs(count).iter().map(|(old, new)| json!([old.as_str(), new.as_str()])).collect(),
            )
        };
        assert_invalid(&with(rewrite.clone(), "rewrites", pairs_json(0)));
        assert!(decode(&with(rewrite.clone(), "rewrites", pairs_json(MAX_REWRITES))).is_ok());
        assert_invalid(&with(rewrite, "rewrites", pairs_json(MAX_REWRITES + 1)));
    }

    #[test]
    fn commit_ids_in_one_event_must_have_the_same_length() {
        let rewrite = without(with(commit_json(), "kind", json!("rewrite")), "target");
        assert_invalid(&with(
            rewrite.clone(),
            "rewrites",
            json!([[SHA_A, SHA_B], [SHA_256_A, SHA_256_B]]),
        ));
        assert_invalid(&with(rewrite, "rewrites", json!([[SHA_A, SHA_256_A]])));
        let review = with(commit_json(), "kind", json!("review"));
        assert_invalid(&with(
            review.clone(),
            "target",
            json!({"range": {"base": SHA_A, "head": SHA_256_A}}),
        ));
        assert!(
            decode(&with(
                review,
                "target",
                json!({"range": {"base": SHA_256_A, "head": SHA_256_B}})
            ))
            .is_ok()
        );
    }

    #[test]
    fn a_review_range_must_not_be_empty() {
        let review = with(commit_json(), "kind", json!("review"));
        assert_invalid(&with(review, "target", json!({"range": {"base": SHA_A, "head": SHA_A}})));
    }

    #[test]
    fn session_is_limited_in_length_and_free_of_control_characters() {
        let longest = "é".repeat(MAX_SESSION_BYTES / 2);
        assert!(decode(&with(commit_json(), "session", json!(longest))).is_ok());
        assert_invalid(&with(commit_json(), "session", json!(format!("{longest}x"))));
        for control in ["a\nb", "a\rb", "\u{1b}[31m", "\u{7f}", "\u{85}"] {
            assert_invalid(&with(commit_json(), "session", json!(control)));
        }
    }

    #[test]
    fn a_transcript_round_trips_after_the_session() {
        let line = r#"{"v":2,"kind":"turn_end","worktree":"/home/ana/src/shop","target":{"worktree":null},"agent":"claude","session":"5f1c…","transcript":"/home/ana/.claude/projects/shop/5f1c.jsonl","at":1765532400000}"#;
        let expected = event(EventKind::TurnEnd).with_transcript(TRANSCRIPT.into()).unwrap();

        let decoded = Event::from_line(line).unwrap();

        assert_eq!(decoded, expected);
        assert_eq!(decoded.transcript(), Some(Path::new(TRANSCRIPT)));
        assert_eq!(decoded.to_line(), line);
        assert_eq!(event(EventKind::TurnEnd).transcript(), None);
    }

    #[test]
    fn a_transcript_must_be_absolute() {
        assert_invalid_because(
            &with(commit_json(), "transcript", json!("projects/5f1c.jsonl")),
            "`transcript` must be an absolute path, not `projects/5f1c.jsonl`",
        );
    }

    #[test]
    fn a_transcript_is_at_most_4096_bytes() {
        let longest = format!("/{}", "é".repeat((MAX_PATH_BYTES - 2) / 2));
        assert_eq!(longest.len(), MAX_PATH_BYTES - 1);
        assert!(decode(&with(commit_json(), "transcript", json!(format!("{longest}x")))).is_ok());
        assert_invalid_because(
            &with(commit_json(), "transcript", json!(format!("{longest}xy"))),
            "`transcript` is 4097 bytes, over the 4096-byte limit",
        );
    }

    #[test]
    fn a_transcript_has_no_control_characters() {
        assert_invalid_because(
            &with(commit_json(), "transcript", json!("/a\nb\u{1b}[31m")),
            r"`transcript` `/a\nb\u{001B}[31m` contains a control character",
        );
    }

    #[test]
    fn a_transcript_is_only_sent_with_an_agent() {
        assert_invalid_because(
            &with(without(commit_json(), "agent"), "transcript", json!(TRANSCRIPT)),
            "`transcript` is only sent with `agent`, the agent whose session it records",
        );
    }

    #[test]
    fn a_rewrite_never_carries_a_transcript() {
        let rewrite = with(
            without(with(commit_json(), "kind", json!("rewrite")), "target"),
            "rewrites",
            json!([[SHA_A, SHA_B]]),
        );
        assert!(decode(&rewrite).is_ok());
        assert_invalid_because(
            &with(rewrite, "transcript", json!(TRANSCRIPT)),
            "a `rewrite` event takes no `transcript`",
        );
    }

    #[test]
    fn a_session_with_a_newline_can_never_split_a_line() {
        let base = new(WORKTREE, EventKind::TurnEnd).unwrap();
        assert_rejected(base.with_session("a\n{\"v\":1}".to_owned()));
        let line = with(commit_json(), "session", json!("a\n{\"v\":1}")).to_string();
        assert!(!line.contains('\n'));
        assert!(matches!(Event::from_line(&line), Err(EventError::Invalid { .. })));
    }

    #[test]
    fn fields_that_do_not_belong_to_the_kind_are_invalid() {
        let commit = commit_json();
        let range = json!({"range": {"base": SHA_A, "head": SHA_B}});
        let worktree = json!({"worktree": null});
        let one_pair = json!([[SHA_A, SHA_B]]);
        assert_invalid(&with(commit.clone(), "target", range.clone()));
        assert_invalid(&with(commit.clone(), "target", worktree.clone()));
        assert_invalid(&with(commit.clone(), "rewrites", one_pair.clone()));
        assert_invalid(&with(commit.clone(), "force", json!(true)));
        assert_invalid(&with(commit.clone(), "force", json!(false)));
        assert_invalid(&without(commit.clone(), "target"));

        let rewrite = with(commit.clone(), "kind", json!("rewrite"));
        assert_invalid(&with(rewrite.clone(), "rewrites", one_pair.clone()));
        let rewrite = without(rewrite, "target");
        assert_invalid(&rewrite);
        assert_invalid(&with(with(rewrite, "rewrites", one_pair.clone()), "force", json!(true)));

        let turn_end = with(commit.clone(), "kind", json!("turn_end"));
        assert_invalid(&turn_end);
        assert_invalid(&with(turn_end.clone(), "target", range));
        assert_invalid(&without(turn_end.clone(), "target"));
        let turn_end = with(turn_end, "target", worktree);
        assert!(decode(&turn_end).is_ok());
        assert_invalid(&with(turn_end.clone(), "force", json!(false)));
        assert_invalid(&with(turn_end, "rewrites", one_pair.clone()));

        let review = with(commit, "kind", json!("review"));
        assert!(decode(&review).is_ok());
        assert_invalid(&with(review.clone(), "rewrites", one_pair));
        assert_invalid(&without(review, "target"));
    }

    #[test]
    fn review_force_defaults_to_false() {
        let review = with(commit_json(), "kind", json!("review"));
        let decoded = decode(&review).unwrap();
        assert_eq!(
            decoded.kind(),
            &EventKind::Review { target: ReviewTarget::Commit(id(SHA_A)), force: false }
        );
        let forced = decode(&with(review, "force", json!(true))).unwrap();
        assert_eq!(
            forced.kind(),
            &EventKind::Review { target: ReviewTarget::Commit(id(SHA_A)), force: true }
        );
    }

    #[test]
    fn bad_commit_ids_are_invalid() {
        for bad in ["9FCEB02D0AE598E95DC970B74767F19372D61AF8", "9fceb02", "", "HEAD"] {
            assert_invalid(&with(commit_json(), "target", json!({"commit": bad})));
        }
        let review = with(commit_json(), "kind", json!("review"));
        assert_invalid(&with(review, "target", json!({"range": {"base": SHA_A, "head": "main"}})));
        let rewrite = without(with(commit_json(), "kind", json!("rewrite")), "target");
        assert_invalid(&with(rewrite, "rewrites", json!([[SHA_A, "nope"]])));
    }

    #[test]
    fn error_messages_escape_control_characters() {
        let hostile = "\u{1b}[31m\n";
        let errors = [
            decode(&with(commit_json(), hostile, json!(1))),
            decode(&with(commit_json(), "target", json!({"commit": hostile}))),
            decode(&with(commit_json(), "worktree", json!(hostile))),
            decode(&with(commit_json(), "session", json!(hostile))),
            decode(&with(commit_json(), "transcript", json!(hostile))),
            decode(&with(commit_json(), "v", json!(hostile))),
        ];
        for error in errors {
            let message = error.unwrap_err().to_string();
            assert!(!message.chars().any(char::is_control), "{message:?}");
        }
    }

    #[test]
    fn error_messages_cut_long_untrusted_text_short() {
        let long = "x".repeat(10_000);
        let errors = [
            decode(&with(commit_json(), &long, json!(1))),
            decode(&with(commit_json(), "target", json!({"commit": long}))),
            decode(&with(commit_json(), "worktree", json!(&long[..MAX_PATH_BYTES]))),
            decode(&with(commit_json(), "v", json!(long))),
        ];
        for error in errors {
            let message = error.unwrap_err().to_string();
            assert!(message.contains('…'), "{message}");
            assert!(message.chars().count() < MAX_QUOTED_CHARS + 200, "{message}");
        }
        assert_eq!(sanitize(&"é".repeat(MAX_QUOTED_CHARS)), "é".repeat(MAX_QUOTED_CHARS));
        assert_eq!(
            sanitize(&"é".repeat(MAX_QUOTED_CHARS + 1)),
            format!("{}…", "é".repeat(MAX_QUOTED_CHARS))
        );
    }

    #[test]
    fn rewrite_events_split_into_chunks_of_at_most_max_rewrites() {
        let base = event(EventKind::TurnEnd);
        assert_eq!(rewrite_events(&base, Vec::new()), Ok(Vec::new()));
        for (count, sizes) in [
            (1, vec![1]),
            (MAX_REWRITES, vec![MAX_REWRITES]),
            (MAX_REWRITES + 1, vec![MAX_REWRITES, 1]),
        ] {
            let all = pairs(count);
            let events = rewrite_events(&base, all.clone()).unwrap();
            assert_eq!(events.len(), sizes.len());
            let mut rejoined = Vec::new();
            for (event, size) in events.iter().zip(&sizes) {
                assert_eq!(event.worktree(), base.worktree());
                assert_eq!(event.agent(), base.agent());
                assert_eq!(event.session(), base.session());
                assert_eq!(event.at(), base.at());
                let EventKind::Rewrite(chunk) = event.kind() else {
                    panic!("not a rewrite: {event:?}")
                };
                assert_eq!(chunk.len(), *size);
                rejoined.extend(chunk.iter().cloned());
                assert_round_trips(event);
            }
            assert_eq!(rejoined, all);
        }
    }

    #[test]
    fn rewrite_events_reject_mixed_commit_ids() {
        let base = event(EventKind::TurnEnd);
        let mut mixed = pairs(1);
        mixed.extend(sha256_pairs(1));
        assert!(matches!(rewrite_events(&base, mixed), Err(EventError::Invalid { .. })));
    }

    #[test]
    fn no_prefix_of_a_valid_line_panics_or_decodes() {
        let line =
            event(EventKind::Review { target: range(SHA_256_A, SHA_256_B), force: true }).to_line();
        assert!(Event::from_line(&line).is_ok());
        for end in (0..line.len()).filter(|&end| line.is_char_boundary(end)) {
            assert!(Event::from_line(&line[..end]).is_err(), "{:?}", &line[..end]);
        }
    }
}
