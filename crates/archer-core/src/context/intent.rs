//! What the change was meant to do: the `intent` item, built from the user's requests to
//! their coding agent, the commit messages, the branch and, when the user opts in, the
//! linked issue.
//!
//! The requests are read from the agent's session transcript. Claude Code's transcript is JSON Lines in an undocumented format that changes between
//! versions, so the reader is lenient: a line it does not understand is skipped, never an
//! error.

use std::collections::VecDeque;
use std::ffi::OsStr;
use std::fmt::{self, Write as _};
use std::fs::{self, File};
use std::io::{self, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::Deserialize;

use super::issue;
pub(crate) use super::issue::IssueError;
use super::item::Item as ContextItem;
use crate::diff::escape_for_prompt;
use crate::escape;
use crate::git::{CommitId, CommitInfo, GitError, Repo};
use crate::time::Timestamp;
use crate::truncate;

/// How much of the end of a transcript is read. Older requests matter less than the cost of
/// reading a transcript of tens of megabytes.
const TAIL_BYTES: u64 = 8 * 1024 * 1024;

/// The longest request kept, in bytes; a longer one is cut and marked with [`CUT_MARKER`].
const REQUEST_BYTES: usize = 2048;

const CUT_MARKER: &str = " (cut)";

/// Tags that open text Claude Code writes into the user's turn on its own: slash-command
/// echoes, shell-mode input and output, background task notices and reminders.
const SCAFFOLDING_TAGS: [&str; 11] = [
    "command-name",
    "command-message",
    "command-args",
    "local-command-caveat",
    "local-command-stdout",
    "local-command-stderr",
    "bash-input",
    "bash-stdout",
    "bash-stderr",
    "task-notification",
    "system-reminder",
];

/// Why a transcript could not be read.
#[derive(Debug, thiserror::Error)]
pub(crate) enum IntentError {
    /// Nothing exists at the transcript's path.
    #[error(
        "the agent's transcript {} does not exist; the session may have been deleted, so its \
         requests are left out",
        path.display()
    )]
    NotFound {
        /// The path that was given.
        path: PathBuf,
    },
    /// The path leads to something other than a regular file, such as a directory or a pipe.
    #[error("{} is not a regular file, so Archer does not read it as a transcript", path.display())]
    NotAFile {
        /// The path that was given.
        path: PathBuf,
    },
    /// The transcript exists but could not be read.
    #[error("could not read the agent's transcript {}: {source}", path.display())]
    Read {
        /// The path that was given.
        path: PathBuf,
        /// The underlying error.
        #[source]
        source: io::Error,
    },
}

/// The requests the user typed in the Claude Code session whose transcript is at `path`,
/// oldest first: the last `limit` of those sent before `before_ms`, in Unix milliseconds.
/// Only the last 8 MiB of the transcript is read, and a request over 2 KiB is cut, ending
/// with `(cut)`. The path may be a symlink, but must lead to a regular file.
///
/// A line is a request when it is a JSON object with a `timestamp` in RFC 3339 form and one
/// of two shapes: `type` and `message.role` are both `user`, or, for what the user sent while
/// the agent was working, `type` is `attachment` and `attachment.type` is `queued_command`.
/// Its text is `message.content` or `attachment.prompt`: a string, or the `text` items of an
/// array joined with a blank line. Left out are:
///
/// - lines marked `isMeta`, `isSidechain` (a subagent's) or `isCompactSummary`;
/// - lines whose `origin.kind` is present and is not `human`, such as task notifications;
/// - queued commands whose `commandMode` is present and is not `prompt`;
/// - content items other than text, such as `tool_result` and images;
/// - text that, after leading whitespace, opens with one of Claude Code's own tags, such as
///   `<command-name>`, `<local-command-stdout>`, `<bash-input>`, `<task-notification>` or
///   `<system-reminder>`;
/// - text that is empty or only whitespace, and lines that are not valid UTF-8.
///
/// # Errors
///
/// [`IntentError::NotFound`] when nothing is at `path`, [`IntentError::NotAFile`] when it is
/// not a regular file, and [`IntentError::Read`] when it cannot be read.
fn requests(path: &Path, before_ms: i64, limit: usize) -> Result<Vec<String>, IntentError> {
    let tail = read_tail(path)?;
    let mut latest = VecDeque::new();
    for line in tail.split(|&byte| byte == b'\n') {
        if let Some(request) = request_in(line, before_ms) {
            latest.push_back(request);
            if latest.len() > limit {
                latest.pop_front();
            }
        }
    }
    Ok(latest.into_iter().map(|request| cut(request, REQUEST_BYTES)).collect())
}

/// The last [`TAIL_BYTES`] of the file at `path`, starting at the first whole line in them.
fn read_tail(path: &Path) -> Result<Vec<u8>, IntentError> {
    let failed = |source: io::Error| {
        if source.kind() == io::ErrorKind::NotFound {
            IntentError::NotFound { path: path.to_owned() }
        } else {
            IntentError::Read { path: path.to_owned(), source }
        }
    };
    // Checked before opening, because opening a pipe would wait for a writer.
    if !fs::metadata(path).map_err(failed)?.is_file() {
        return Err(IntentError::NotAFile { path: path.to_owned() });
    }
    let mut file = File::open(path).map_err(failed)?;
    let length = file.metadata().map_err(failed)?.len();
    let start = length.saturating_sub(TAIL_BYTES);
    // Starting one byte early shows whether the tail begins on a line boundary.
    let from = start.saturating_sub(1);
    file.seek(SeekFrom::Start(from)).map_err(failed)?;
    let mut bytes = Vec::new();
    file.take(TAIL_BYTES + 1).read_to_end(&mut bytes).map_err(failed)?;
    if start > 0 {
        let partial = bytes.iter().position(|&byte| byte == b'\n').map_or(bytes.len(), |i| i + 1);
        bytes.drain(..partial);
    }
    Ok(bytes)
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Line {
    #[serde(rename = "type")]
    kind: LineKind,
    message: Option<Message>,
    attachment: Option<Attachment>,
    timestamp: String,
    #[serde(default)]
    is_meta: bool,
    #[serde(default)]
    is_sidechain: bool,
    #[serde(default)]
    is_compact_summary: bool,
    origin: Option<Origin>,
}

#[derive(Deserialize)]
#[serde(rename_all = "lowercase")]
enum LineKind {
    User,
    Attachment,
    #[serde(other)]
    Other,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Attachment {
    #[serde(rename = "type")]
    kind: AttachmentKind,
    prompt: Option<Content>,
    command_mode: Option<CommandMode>,
    #[serde(default)]
    is_meta: bool,
    origin: Option<Origin>,
}

#[derive(Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
enum AttachmentKind {
    QueuedCommand,
    #[serde(other)]
    Other,
}

#[derive(Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
enum CommandMode {
    Prompt,
    #[serde(other)]
    Other,
}

#[derive(Deserialize)]
struct Message {
    role: Speaker,
    content: Content,
}

#[derive(Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
enum Speaker {
    User,
    #[serde(other)]
    Other,
}

#[derive(Deserialize)]
struct Origin {
    kind: OriginKind,
}

#[derive(Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
enum OriginKind {
    Human,
    #[serde(other)]
    Other,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum Content {
    Text(String),
    Items(Vec<Item>),
}

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum Item {
    Text {
        text: String,
    },
    #[serde(other)]
    Other,
}

fn request_in(line: &[u8], before_ms: i64) -> Option<String> {
    let line: Line = serde_json::from_str(std::str::from_utf8(line).ok()?).ok()?;
    if line.is_meta || line.is_sidechain || line.is_compact_summary {
        return None;
    }
    let (content, origin) = match line.kind {
        LineKind::User => {
            let message = line.message.filter(|message| message.role == Speaker::User)?;
            (message.content, line.origin)
        }
        LineKind::Attachment => {
            let queued = line.attachment.filter(|attachment| {
                attachment.kind == AttachmentKind::QueuedCommand
                    && !attachment.is_meta
                    && attachment
                        .command_mode
                        .as_ref()
                        .is_none_or(|mode| *mode == CommandMode::Prompt)
            })?;
            (queued.prompt?, queued.origin)
        }
        LineKind::Other => return None,
    };
    if origin.is_some_and(|origin| origin.kind != OriginKind::Human) {
        return None;
    }
    let sent = Timestamp::parse_rfc3339(&line.timestamp)?;
    if sent.as_millis() >= before_ms {
        return None;
    }
    let text = match content {
        Content::Text(text) => text,
        Content::Items(items) => items
            .into_iter()
            .filter_map(|item| match item {
                Item::Text { text } if is_typed(&text) => Some(text),
                Item::Text { .. } | Item::Other => None,
            })
            .collect::<Vec<_>>()
            .join("\n\n"),
    };
    is_typed(&text).then_some(text)
}

/// Whether `text` could have been typed by a person: it has something in it, and it is
/// not one of Claude Code's own messages.
fn is_typed(text: &str) -> bool {
    let text = text.trim_start();
    let opens_with_scaffolding = text.strip_prefix('<').is_some_and(|tag| {
        SCAFFOLDING_TAGS.iter().any(|name| {
            tag.strip_prefix(name)
                .is_some_and(|rest| rest.starts_with('>') || rest.starts_with(char::is_whitespace))
        })
    });
    !text.is_empty() && !opens_with_scaffolding
}

/// `text`, or its first `max_bytes` cut on a character boundary and marked with
/// [`CUT_MARKER`].
pub(super) fn cut(mut text: String, max_bytes: usize) -> String {
    if text.len() <= max_bytes {
        return text;
    }
    let end = truncate::to_bytes(&text, max_bytes).len();
    text.truncate(end);
    text.push_str(CUT_MARKER);
    text
}

/// What was reviewed.
#[derive(Debug, Clone, Copy)]
pub(crate) enum Reviewed<'a> {
    /// Commits, oldest first.
    Commits(&'a [CommitId]),
    /// Uncommitted changes, made on `base`: `HEAD` when they were taken, or `None` while it
    /// was unborn.
    Uncommitted {
        /// The commit the changes were made on.
        base: Option<&'a CommitId>,
    },
}

/// What the intent item is built from.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Request<'a> {
    /// The repository.
    pub(crate) repo: &'a Repo,
    /// The commits, or the uncommitted changes, under review.
    pub(crate) reviewed: Reviewed<'a>,
    /// The session transcript of the agent that made the change, if one is known.
    pub(crate) transcript: Option<&'a Path>,
    /// Whether the user turned on `context.github_issues`, letting `gh` fetch the linked
    /// issue over the network.
    pub(crate) github_issues: bool,
    /// Where to look for `gh`, in the form of `PATH`. Relative folders, and folders inside
    /// the repository, are skipped.
    pub(crate) search_path: &'a OsStr,
    /// Now, which bounds the requests read for uncommitted changes.
    pub(crate) now: Timestamp,
}

/// The intent item, and what was left out of it.
#[derive(Debug)]
pub(crate) struct IntentContext {
    /// The one `intent` item. It is never empty.
    pub(crate) item: ContextItem,
    /// Whether the item says what the change is for, in a request the user sent the agent, a
    /// commit message or the linked issue, which code can contradict. The branch's name alone
    /// does not.
    pub(crate) states_purpose: bool,
    /// What the item lacks, in the order it was found.
    pub(crate) left_out: Vec<LeftOut>,
}

/// Something about the change's intent that the item lacks.
#[derive(Debug)]
pub(crate) enum LeftOut {
    /// The transcript could not be read, so the agent's requests are missing.
    Requests(IntentError),
    /// The linked issue could not be fetched.
    Issue(IssueError),
    /// The agent's older requests, dropped to keep the item within its size.
    OlderRequests {
        /// How many.
        count: usize,
    },
    /// The messages of the oldest commits, dropped to keep the messages within 8 KiB or the
    /// item within its size.
    OlderMessages {
        /// How many commits.
        count: usize,
    },
    /// The end of the item, cut to keep it within its size once only the newest request and
    /// message were left.
    End {
        /// The size it was cut to, in bytes.
        max_bytes: usize,
    },
}

impl fmt::Display for LeftOut {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            LeftOut::Requests(error) => write!(
                f,
                "the agent's requests could not be read: {}",
                escape::for_display(&error.to_string())
            ),
            LeftOut::Issue(error) => write!(f, "{error}"),
            LeftOut::OlderRequests { count } => write!(
                f,
                "the {count} oldest of the agent's latest requests, to keep the intent within its \
                 size"
            ),
            LeftOut::OlderMessages { count } => write!(
                f,
                "the messages of the {count} oldest commits, to keep the intent within its size"
            ),
            LeftOut::End { max_bytes } => {
                write!(f, "the end of the intent, to keep it within {max_bytes} bytes")
            }
        }
    }
}

/// The latest requests to the agent shown.
const MAX_REQUESTS: usize = 3;
/// The longest commit message shown, once escaped.
const MAX_MESSAGE_BYTES: usize = 2 * 1024;
/// All commit messages shown together, once escaped; the newest are kept.
const MAX_MESSAGES_BYTES: usize = 8 * 1024;
const MAX_BRANCH_BYTES: usize = 256;
/// The whole item. The budget never drops intent, so it must leave room for the diff: 12 KiB
/// is about 4,000 tokens at the 3 bytes per token assumed before measuring, a quarter of the
/// default 16,384-token window. The newest request, the newest message, the branch and the
/// issue always fit in it, so only older requests and messages are ever cut.
pub(super) const MAX_ITEM_BYTES: usize = 12 * 1024;
const SHORT_ID_LEN: usize = 12;

const REQUESTS_LABEL: &str = "The user's latest requests to the coding agent, newest last:";
const MESSAGES_LABEL: &str = "Commit messages, oldest first:";
const NOTHING_SAID: &str =
    "No commit message, and no request to a coding agent, says what this change is for.";

/// [`item_within`] at the item's full size, with `gh`'s usual time limit.
#[cfg(test)]
fn item(request: &Request<'_>) -> Result<IntentContext, GitError> {
    item_within(request, MAX_ITEM_BYTES, issue::TIME_LIMIT)
}

/// Builds the `intent` item: what the change was meant to do. Each part is a labelled
/// block, escaped for the prompt, in this order:
///
/// - **Requests:** the last 3 the user sent the agent before the newest reviewed commit was
///   made, or before `now` for uncommitted changes, from `transcript`. A transcript that
///   cannot be read gives one line saying so.
/// - **Commit messages:** each reviewed commit's, oldest first, each cut to 2 KiB, and the
///   newest kept within 8 KiB.
/// - **Branch:** the checked-out branch, when it holds the newest commit, or for
///   uncommitted changes the branch they were made on. Left out on a detached `HEAD`.
/// - **Linked issue:** with `github_issues` on, the issue the newest message or the branch
///   names, fetched with `gh`, its body cut to 4 KiB; or one line saying why it could not be.
///
/// With no commit and no request found, one line says so, so the item is never empty. Past
/// `max_bytes`, and never past [`MAX_ITEM_BYTES`], the oldest requests and then the oldest
/// messages are dropped, keeping the newest of each, and then the end is cut. `gh` is
/// stopped once it has run for `issue_time_limit`.
///
/// # Errors
///
/// A [`GitError`] when a reviewed commit, or the branch holding it, cannot be read.
pub(super) fn item_within(
    request: &Request<'_>,
    max_bytes: usize,
    issue_time_limit: Duration,
) -> Result<IntentContext, GitError> {
    let repo = request.repo;
    let mut left_out = Vec::new();
    let (messages, branch_of) = match request.reviewed {
        Reviewed::Commits(ids) => (Messages::read(repo, ids)?, ids.last()),
        Reviewed::Uncommitted { base } => (Messages::default(), base),
    };
    let newest = messages.newest.as_ref();
    let branch = branch_of.map(|commit| repo.branch_containing(commit)).transpose()?.flatten();

    let before_ms = newest.map_or(request.now.as_millis(), |newest| newest.committer_time_ms);
    let mut unreadable = None;
    let requests = match request.transcript.map(|path| requests(path, before_ms, MAX_REQUESTS)) {
        None => Vec::new(),
        // The reader already cut each request; this cuts only what escaping lengthened.
        Some(Ok(found)) => {
            found.iter().map(|text| for_prompt(text, REQUEST_BYTES + CUT_MARKER.len())).collect()
        }
        Some(Err(error)) => {
            unreadable = Some(format!(
                "The agent's requests could not be read: {}",
                escape_for_prompt(&error.to_string())
            ));
            left_out.push(LeftOut::Requests(error));
            Vec::new()
        }
    };

    let mut issue = None;
    let mut issue_found = false;
    let message = newest.map(full_message);
    let linked = issue::linked_number(message.as_deref(), branch.as_deref());
    if let Some(number) = linked.filter(|_| request.github_issues) {
        issue = Some(match issue::fetch(number, repo, request.search_path, issue_time_limit) {
            Ok(found) => {
                issue_found = true;
                found.render()
            }
            Err(error) => {
                let line = escape_for_prompt(&error.to_string()).into_owned();
                left_out.push(LeftOut::Issue(error));
                line
            }
        });
    }

    let states_purpose = !requests.is_empty() || newest.is_some() || issue_found;
    let mut blocks = Blocks {
        nothing_said: newest.is_none() && requests.is_empty() && unreadable.is_none(),
        requests,
        unreadable,
        messages: messages.shown,
        branch: branch.map(|branch| for_prompt(&branch, MAX_BRANCH_BYTES)),
        issue,
    };
    let max_bytes = max_bytes.min(MAX_ITEM_BYTES);
    let (older_requests, older_messages) = blocks.fit(max_bytes);
    if older_requests > 0 {
        left_out.push(LeftOut::OlderRequests { count: older_requests });
    }
    let older_messages = messages.dropped + older_messages;
    if older_messages > 0 {
        left_out.push(LeftOut::OlderMessages { count: older_messages });
    }
    let mut text = blocks.render();
    if text.len() > max_bytes {
        text = cut(text, max_bytes.saturating_sub(CUT_MARKER.len()));
        left_out.push(LeftOut::End { max_bytes });
    }
    let requests_end = blocks.requests_block().map_or(0, |block| block.len()).min(text.len());
    let item = ContextItem::intent(text, 0..requests_end);
    Ok(IntentContext { item, states_purpose, left_out })
}

/// The reviewed commits' messages that fit, ready for the prompt.
#[derive(Default)]
struct Messages {
    /// Each `id: message`, oldest first.
    shown: Vec<String>,
    /// How many older commits' messages did not fit, and were not read.
    dropped: usize,
    /// The newest commit, if any.
    newest: Option<CommitInfo>,
}

impl Messages {
    /// Reads the messages of `ids`, oldest first, from the newest back while they fit in
    /// [`MAX_MESSAGES_BYTES`].
    fn read(repo: &Repo, ids: &[CommitId]) -> Result<Self, GitError> {
        let mut messages = Messages::default();
        let mut bytes = 0;
        for (read, id) in ids.iter().rev().enumerate() {
            let commit = repo.commit_info(id)?;
            let message = for_prompt(&full_message(&commit), MAX_MESSAGE_BYTES);
            if read > 0 && bytes + message.len() > MAX_MESSAGES_BYTES {
                messages.dropped = ids.len() - read;
                break;
            }
            bytes += message.len();
            let short_id = id.as_str().get(..SHORT_ID_LEN).unwrap_or(id.as_str());
            messages.shown.push(format!("{short_id}: {message}"));
            messages.newest.get_or_insert(commit);
        }
        messages.shown.reverse();
        Ok(messages)
    }
}

fn full_message(commit: &CommitInfo) -> String {
    if commit.body.is_empty() {
        commit.subject.clone()
    } else {
        format!("{}\n\n{}", commit.subject, commit.body)
    }
}

/// `text` escaped for the prompt, then cut to `max_bytes`.
fn for_prompt(text: &str, max_bytes: usize) -> String {
    cut(escape_for_prompt(text).into_owned(), max_bytes)
}

/// The parts of the item, each already escaped and cut.
struct Blocks {
    nothing_said: bool,
    /// Oldest first.
    requests: Vec<String>,
    unreadable: Option<String>,
    /// Oldest first.
    messages: Vec<String>,
    branch: Option<String>,
    issue: Option<String>,
}

impl Blocks {
    /// Drops the oldest requests, then the oldest messages, keeping the newest of each,
    /// until the item is within `max_bytes`. Returns how many of each were dropped.
    fn fit(&mut self, max_bytes: usize) -> (usize, usize) {
        let (mut requests, mut messages) = (0, 0);
        while self.render().len() > max_bytes {
            if self.requests.len() > 1 {
                self.requests.remove(0);
                requests += 1;
            } else if self.messages.len() > 1 {
                self.messages.remove(0);
                messages += 1;
            } else {
                break;
            }
        }
        (requests, messages)
    }

    /// The block of the user's requests, which [`Blocks::render`] puts first.
    fn requests_block(&self) -> Option<String> {
        (!self.requests.is_empty()).then(|| labelled_list(REQUESTS_LABEL, &self.requests))
    }

    fn render(&self) -> String {
        let mut blocks = Vec::new();
        if self.nothing_said {
            blocks.push(NOTHING_SAID.to_owned());
        }
        blocks.extend(self.requests_block());
        blocks.extend(self.unreadable.clone());
        if !self.messages.is_empty() {
            blocks.push(labelled_list(MESSAGES_LABEL, &self.messages));
        }
        if let Some(branch) = &self.branch {
            blocks.push(format!("Branch: {branch}"));
        }
        blocks.extend(self.issue.clone());
        blocks.join("\n\n")
    }
}

fn labelled_list(label: &str, entries: &[String]) -> String {
    let mut block = label.to_owned();
    for entry in entries {
        let _ = write!(block, "\n- {entry}");
    }
    block
}

#[cfg(test)]
mod tests {
    use std::io::Write;
    use std::process::Command;

    use serde_json::{Value, json};
    use tempfile::TempDir;

    use super::*;
    use crate::context::item::Source;

    const NOON: &str = "2026-12-12T12:00:00.000Z";
    const AFTER_EVERYTHING: i64 = i64::MAX;

    /// A user line in the shape Claude Code writes, with `fields` merged over the defaults.
    fn user_line(timestamp: &str, content: Value, fields: &Value) -> String {
        let mut line = json!({
            "parentUuid": null,
            "isSidechain": false,
            "userType": "external",
            "cwd": "/work/repo",
            "sessionId": "5f0c3c1e-0000-0000-0000-000000000000",
            "version": "2.1.0",
            "gitBranch": "main",
            "type": "user",
            "message": {"role": "user", "content": null},
            "uuid": "9a1d0000-0000-0000-0000-000000000000",
            "timestamp": timestamp,
            "promptId": "p-1",
        });
        line["message"]["content"] = content;
        if let (Some(line), Some(fields)) = (line.as_object_mut(), fields.as_object()) {
            line.extend(fields.clone());
        }
        line.to_string()
    }

    fn prompt(timestamp: &str, text: &str) -> String {
        user_line(timestamp, json!(text), &json!({"origin": {"kind": "human"}}))
    }

    fn at_second(second: u32) -> String {
        format!("2026-12-12T12:00:{second:02}.000Z")
    }

    fn millis_at_second(second: u32) -> i64 {
        Timestamp::parse_rfc3339(&at_second(second)).unwrap().as_millis()
    }

    fn transcript(lines: &[String]) -> (TempDir, PathBuf) {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("session.jsonl");
        fs::write(&path, lines.join("\n") + "\n").unwrap();
        (dir, path)
    }

    #[test]
    fn a_prompt_with_string_content_is_a_request() {
        let (_dir, path) = transcript(&[prompt(NOON, "Add a retry to the uploader")]);

        assert_eq!(requests(&path, AFTER_EVERYTHING, 10).unwrap(), ["Add a retry to the uploader"]);
    }

    #[test]
    fn array_content_keeps_its_text_items_joined_by_a_blank_line() {
        let content = json!([
            {"type": "text", "text": "Look at this screenshot"},
            {"type": "image", "source": {"type": "base64", "media_type": "image/png", "data": "iVBO"}},
            {"type": "tool_result", "tool_use_id": "toolu_1", "content": "file contents", "is_error": false},
            {"type": "text", "text": "and fix the layout"},
        ]);
        let (_dir, path) = transcript(&[user_line(NOON, content, &json!({}))]);

        assert_eq!(
            requests(&path, AFTER_EVERYTHING, 10).unwrap(),
            ["Look at this screenshot\n\nand fix the layout"]
        );
    }

    #[test]
    fn tool_results_alone_are_not_requests() {
        let content = json!([
            {"type": "tool_result", "tool_use_id": "toolu_1", "content": [{"type": "text", "text": "ok"}]},
        ]);
        let fields = json!({"toolUseResult": {"stdout": "ok"}, "sourceToolAssistantUUID": "a-1"});
        let (_dir, path) = transcript(&[user_line(NOON, content, &fields)]);

        assert_eq!(requests(&path, AFTER_EVERYTHING, 10).unwrap(), [] as [String; 0]);
    }

    #[test]
    fn meta_sidechain_compaction_and_non_human_lines_are_left_out() {
        let skipped = [
            user_line(NOON, json!("Caveat: generated by a local command"), &json!({"isMeta": true})),
            user_line(NOON, json!("Explore the parser"), &json!({"isSidechain": true})),
            user_line(
                NOON,
                json!("This session is being continued from a previous conversation."),
                &json!({"isCompactSummary": true, "isVisibleInTranscriptOnly": true}),
            ),
            user_line(NOON, json!("Report from a peer"), &json!({"origin": {"kind": "peer"}})),
            user_line(NOON, json!([{"type": "text", "text": "Expanded skill"}]), &json!({"isMeta": true})),
            json!({"type": "assistant", "timestamp": NOON, "message": {"role": "assistant", "content": [{"type": "text", "text": "Done"}]}}).to_string(),
        ];
        let mut lines = skipped.to_vec();
        lines.push(prompt(NOON, "Kept"));
        let (_dir, path) = transcript(&lines);

        assert_eq!(requests(&path, AFTER_EVERYTHING, 10).unwrap(), ["Kept"]);
    }

    /// A message Claude Code took while it was working, in the shape it writes, with `fields`
    /// merged over the attachment's defaults.
    fn queued_line(timestamp: &str, prompt: Value, fields: &Value) -> String {
        let mut attachment = json!({
            "type": "queued_command",
            "prompt": null,
            "source_uuid": "352a0000-0000-0000-0000-000000000000",
            "commandMode": "prompt",
            "origin": {"kind": "human"},
            "timestamp": timestamp,
            "humanTurn": true,
        });
        attachment["prompt"] = prompt;
        if let (Some(attachment), Some(fields)) = (attachment.as_object_mut(), fields.as_object()) {
            attachment.extend(fields.clone());
        }
        json!({
            "parentUuid": "884c0000-0000-0000-0000-000000000000",
            "isSidechain": false,
            "attachment": attachment,
            "type": "attachment",
            "uuid": "28f10000-0000-0000-0000-000000000000",
            "timestamp": timestamp,
            "rendered": [{"content": "<system-reminder>The user sent a new message</system-reminder>"}],
            "renderedRole": "system",
            "userType": "external",
            "version": "2.1.354",
        })
        .to_string()
    }

    #[test]
    fn a_message_typed_while_the_agent_works_is_a_request_in_its_place() {
        let with_image = json!([
            {"type": "text", "text": "and match this"},
            {"type": "image", "source": {"type": "base64", "media_type": "image/png", "data": "iVBO"}},
        ]);
        let (_dir, path) = transcript(&[
            prompt(&at_second(1), "Add a retry to the uploader"),
            queued_line(&at_second(2), json!("no more than 3 times"), &json!({})),
            queued_line(&at_second(3), with_image, &json!({})),
            prompt(&at_second(4), "Now document it"),
            queued_line(&at_second(5), json!("too late"), &json!({})),
        ]);

        assert_eq!(
            requests(&path, millis_at_second(5), 10).unwrap(),
            [
                "Add a retry to the uploader",
                "no more than 3 times",
                "and match this",
                "Now document it"
            ]
        );
    }

    #[test]
    fn what_no_person_typed_while_the_agent_works_is_left_out() {
        let peer = json!({"origin": {"kind": "peer"}, "isMeta": true});
        let notification = json!({
            "commandMode": "task-notification",
            "origin": {"kind": "task-notification", "producer": "session-task"},
        });
        let old_notification = json!({"commandMode": "task-notification", "origin": null});
        let (_dir, path) = transcript(&[
            queued_line(NOON, json!("Report from a subagent"), &peer),
            queued_line(NOON, json!("A command finished"), &notification),
            queued_line(NOON, json!("An older version's notice"), &old_notification),
            queued_line(NOON, json!("ls -la"), &json!({"commandMode": "bash"})),
            queued_line(NOON, json!("<system-reminder>Injected</system-reminder>"), &json!({})),
            queued_line(NOON, json!("Other attachment"), &json!({"type": "file"})),
            queued_line(NOON, json!("Kept"), &json!({})),
        ]);

        assert_eq!(requests(&path, AFTER_EVERYTHING, 10).unwrap(), ["Kept"]);
    }

    #[test]
    fn command_and_other_scaffolding_text_is_left_out() {
        let scaffolding = [
            "<command-name>/clear</command-name>\n            <command-message>clear</command-message>\n            <command-args></command-args>",
            "<command-message>review</command-message>\n<command-name>/review</command-name>",
            "<local-command-stdout></local-command-stdout>",
            "<local-command-stderr>error</local-command-stderr>",
            "  <bash-input>ls</bash-input>",
            "<bash-stdout>a.rs</bash-stdout><bash-stderr></bash-stderr>",
            "<task-notification>\n<task-id>b1</task-id>\n</task-notification>",
            "<system-reminder>Remember the rules</system-reminder>",
            "   \n",
        ];
        let mut lines: Vec<String> = scaffolding
            .iter()
            .map(|text| user_line(NOON, json!(text), &json!({"origin": {"kind": "human"}})))
            .collect();
        lines.push(user_line(
            NOON,
            json!([
                {"type": "text", "text": "<system-reminder>Injected</system-reminder>"},
                {"type": "text", "text": "Rename the flag"},
            ]),
            &json!({}),
        ));
        lines.push(prompt(NOON, "<div> is not centred, fix it"));
        lines.push(prompt(NOON, "<command-names> are listed in the help"));
        let (_dir, path) = transcript(&lines);

        assert_eq!(
            requests(&path, AFTER_EVERYTHING, 10).unwrap(),
            [
                "Rename the flag",
                "<div> is not centred, fix it",
                "<command-names> are listed in the help"
            ]
        );
    }

    #[test]
    fn only_requests_sent_before_the_given_time_are_kept() {
        let (_dir, path) = transcript(&[
            prompt(&at_second(1), "first"),
            prompt(&at_second(2), "second"),
            prompt(&at_second(3), "third"),
        ]);

        assert_eq!(requests(&path, millis_at_second(3), 10).unwrap(), ["first", "second"]);
    }

    #[test]
    fn the_limit_keeps_the_latest_requests_oldest_first() {
        let lines: Vec<String> = (1..=5)
            .map(|second| prompt(&at_second(second), &format!("request {second}")))
            .collect();
        let (_dir, path) = transcript(&lines);

        assert_eq!(requests(&path, AFTER_EVERYTHING, 2).unwrap(), ["request 4", "request 5"]);
        assert_eq!(requests(&path, AFTER_EVERYTHING, 0).unwrap(), [] as [String; 0]);
    }

    #[test]
    fn lines_it_does_not_understand_are_skipped() {
        let (_dir, path) = transcript(&[
            prompt(&at_second(1), "before"),
            "{\"type\": \"user\", \"message\": {\"role\"".to_owned(),
            "[1, 2, 3]".to_owned(),
            String::new(),
            user_line(&at_second(2), json!("no timestamp"), &json!({"timestamp": null})),
            user_line("yesterday", json!("bad timestamp"), &json!({})),
            user_line(&at_second(2), json!(42), &json!({})),
            user_line(&at_second(2), json!([{"text": "an item without a type"}]), &json!({})),
            user_line(&at_second(2), json!("odd flag"), &json!({"isMeta": "yes"})),
            json!({"type": "file-history-snapshot", "messageId": "m-1", "snapshot": {}})
                .to_string(),
            prompt(&at_second(3), "after"),
        ]);

        assert_eq!(requests(&path, AFTER_EVERYTHING, 10).unwrap(), ["before", "after"]);
    }

    #[test]
    fn a_line_that_is_not_utf8_is_skipped() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("session.jsonl");
        let mut file = File::create(&path).unwrap();
        writeln!(file, "{}", prompt(&at_second(1), "before")).unwrap();
        let broken = prompt(&at_second(2), "broken here");
        let (head, tail) = broken.split_at(broken.find("here").unwrap());
        file.write_all(head.as_bytes()).unwrap();
        file.write_all(&[0xff]).unwrap();
        writeln!(file, "{tail}").unwrap();
        writeln!(file, "{}", prompt(&at_second(3), "after")).unwrap();
        drop(file);

        assert_eq!(requests(&path, AFTER_EVERYTHING, 10).unwrap(), ["before", "after"]);
    }

    /// A transcript `TAIL_BYTES + head.len()` long, whose last [`TAIL_BYTES`] start right
    /// after `head` with a whole request line, and end with another.
    fn transcript_over_the_tail(head: &[u8]) -> (TempDir, PathBuf) {
        let at_tail_start = prompt(&at_second(1), "at the tail start");
        let last = prompt(&at_second(2), "last");
        let tail_len = usize::try_from(TAIL_BYTES).unwrap();
        let filler = tail_len - at_tail_start.len() - last.len() - 3;
        let mut bytes = head.to_vec();
        bytes.extend_from_slice(at_tail_start.as_bytes());
        bytes.push(b'\n');
        bytes.extend(std::iter::repeat_n(b'x', filler));
        bytes.push(b'\n');
        bytes.extend_from_slice(last.as_bytes());
        bytes.push(b'\n');
        assert_eq!(bytes.len(), head.len() + tail_len);
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("session.jsonl");
        fs::write(&path, bytes).unwrap();
        (dir, path)
    }

    #[test]
    fn a_line_cut_by_the_start_of_the_tail_is_dropped() {
        let (_dir, path) = transcript_over_the_tail(br#"{"padding": "cut mid-line"}"#);

        assert_eq!(requests(&path, AFTER_EVERYTHING, 10).unwrap(), ["last"]);
    }

    #[test]
    fn a_line_that_starts_exactly_at_the_tail_is_kept() {
        let (_dir, path) = transcript_over_the_tail(b"{\"padding\": \"whole line\"}\n");

        assert_eq!(requests(&path, AFTER_EVERYTHING, 10).unwrap(), ["at the tail start", "last"]);
    }

    #[test]
    fn a_long_request_is_cut_on_a_character_boundary() {
        let long = format!("{}é and more", "a".repeat(REQUEST_BYTES - 1));
        let (_dir, path) = transcript(&[prompt(NOON, &long)]);

        let found = requests(&path, AFTER_EVERYTHING, 10).unwrap();

        assert_eq!(found, [format!("{}{CUT_MARKER}", "a".repeat(REQUEST_BYTES - 1))]);
    }

    #[test]
    fn a_request_at_the_size_limit_is_whole() {
        let exact = "a".repeat(REQUEST_BYTES);
        let (_dir, path) = transcript(&[prompt(NOON, &exact)]);

        assert_eq!(requests(&path, AFTER_EVERYTHING, 10).unwrap(), [exact]);
    }

    #[test]
    fn a_missing_transcript_is_not_found() {
        let dir = TempDir::new().unwrap();

        let error = requests(&dir.path().join("gone.jsonl"), AFTER_EVERYTHING, 10).unwrap_err();

        assert!(matches!(error, IntentError::NotFound { .. }), "{error:?}");
    }

    #[test]
    fn a_directory_or_a_pipe_is_not_a_transcript() {
        let dir = TempDir::new().unwrap();
        let fifo = dir.path().join("fifo");
        assert!(Command::new("mkfifo").arg(&fifo).status().unwrap().success());

        for path in [dir.path().to_owned(), fifo] {
            let error = requests(&path, AFTER_EVERYTHING, 10).unwrap_err();

            assert!(matches!(error, IntentError::NotAFile { .. }), "{error:?}");
        }
    }

    #[test]
    fn a_symlink_to_a_transcript_is_followed() {
        let (dir, path) = transcript(&[prompt(NOON, "through a link")]);
        let link = dir.path().join("link.jsonl");
        std::os::unix::fs::symlink(&path, &link).unwrap();

        assert_eq!(requests(&link, AFTER_EVERYTHING, 10).unwrap(), ["through a link"]);
    }

    /// 2026-12-12T12:00:30Z, between [`at_second`] 30 and 31.
    const COMMITTED_AT: i64 = 1_797_076_830;

    fn git_at(dir: &Path, args: &[&str], time: i64) -> String {
        let date = format!("@{time} +0000");
        let output = Command::new("git")
            .args(args)
            .current_dir(dir)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_AUTHOR_NAME", "Ada")
            .env("GIT_AUTHOR_EMAIL", "ada@example.com")
            .env("GIT_AUTHOR_DATE", &date)
            .env("GIT_COMMITTER_NAME", "Ada")
            .env("GIT_COMMITTER_EMAIL", "ada@example.com")
            .env("GIT_COMMITTER_DATE", &date)
            .output()
            .unwrap();
        assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
        String::from_utf8(output.stdout).unwrap().trim_end().to_owned()
    }

    /// A repository on branch `branch` with no commits, and an empty folder for a fake `gh`.
    fn new_repo(branch: &str) -> (TempDir, Repo, TempDir) {
        let dir = TempDir::new().unwrap();
        git_at(dir.path(), &["init", "-q", "-b", branch], COMMITTED_AT);
        let repo = Repo::discover(dir.path()).unwrap();
        (dir, repo, TempDir::new().unwrap())
    }

    fn commit(dir: &Path, message: &str) -> CommitId {
        git_at(dir, &["commit", "-q", "--allow-empty", "-m", message], COMMITTED_AT);
        git_at(dir, &["rev-parse", "HEAD"], COMMITTED_AT).parse().unwrap()
    }

    fn short(id: &CommitId) -> &str {
        &id.as_str()[..12]
    }

    fn request<'a>(
        repo: &'a Repo,
        reviewed: Reviewed<'a>,
        transcript: Option<&'a Path>,
        bin: &'a TempDir,
    ) -> Request<'a> {
        Request {
            repo,
            reviewed,
            transcript,
            github_issues: false,
            search_path: bin.path().as_os_str(),
            now: Timestamp::from_millis(AFTER_EVERYTHING),
        }
    }

    /// Writes an executable shell script. A child process writes it, so that no thread of the
    /// tests holds it open for writing when another runs it.
    fn write_program(folder: &Path, name: &str, script: &str) {
        let status = Command::new("sh")
            .args(["-c", r#"printf '%s\n' "$2" > "$1" && chmod 755 "$1""#, "sh"])
            .arg(folder.join(name))
            .arg(format!("#!/bin/sh\n{script}"))
            .status()
            .unwrap();
        assert!(status.success());
    }

    fn left_out(context: &IntentContext) -> Vec<String> {
        context.left_out.iter().map(ToString::to_string).collect()
    }

    #[test]
    fn a_commit_gives_the_requests_before_it_its_message_and_its_branch() {
        let (dir, repo, bin) = new_repo("retry-uploads");
        let id = commit(
            dir.path(),
            "Retry uploads three times\n\nThe uploader gave up after one failure.",
        );
        let (_transcript_dir, transcript) = transcript(&[
            prompt(&at_second(1), "Add a retry to the uploader"),
            prompt(&at_second(2), "Make it three \u{7}attempts"),
            prompt(&at_second(31), "Now write the docs"),
        ]);
        let ids = [id.clone()];

        let context =
            item(&request(&repo, Reviewed::Commits(&ids), Some(&transcript), &bin)).unwrap();

        assert_eq!(
            context.item.text(),
            format!(
                "The user's latest requests to the coding agent, newest last:\n\
                 - Add a retry to the uploader\n\
                 - Make it three \\u{{7}}attempts\n\n\
                 Commit messages, oldest first:\n\
                 - {}: Retry uploads three times\\n\\nThe uploader gave up after one failure.\n\n\
                 Branch: retry-uploads",
                short(&id)
            )
        );
        assert_eq!(
            context.item.requests(),
            "The user's latest requests to the coding agent, newest last:\n\
             - Add a retry to the uploader\n\
             - Make it three \\u{7}attempts"
        );
        assert_eq!(context.item.source(), Source::Intent);
        assert_eq!(context.item.title(), "Intent");
        assert!(context.item.paths().is_empty());
        assert!(context.states_purpose, "a request to the agent states one");
        assert!(context.left_out.is_empty(), "{:?}", context.left_out);
    }

    #[test]
    fn only_the_latest_three_requests_are_shown() {
        let (dir, repo, bin) = new_repo("main");
        let id = commit(dir.path(), "Retry");
        let lines: Vec<String> = (1..=5)
            .map(|second| prompt(&at_second(second), &format!("request {second}")))
            .collect();
        let (_transcript_dir, transcript) = transcript(&lines);
        let ids = [id.clone()];

        let context =
            item(&request(&repo, Reviewed::Commits(&ids), Some(&transcript), &bin)).unwrap();

        assert_eq!(
            context.item.text(),
            format!(
                "The user's latest requests to the coding agent, newest last:\n\
                 - request 3\n- request 4\n- request 5\n\n\
                 Commit messages, oldest first:\n- {}: Retry\n\n\
                 Branch: main",
                short(&id)
            )
        );
    }

    #[test]
    fn a_range_lists_every_message_oldest_first_and_a_detached_head_has_no_branch() {
        let (dir, repo, bin) = new_repo("main");
        let first = commit(dir.path(), "Add the uploader");
        let second = commit(dir.path(), "Retry uploads");
        git_at(dir.path(), &["checkout", "-q", "--detach"], COMMITTED_AT);
        let ids = [first.clone(), second.clone()];

        let context = item(&request(&repo, Reviewed::Commits(&ids), None, &bin)).unwrap();

        assert_eq!(
            context.item.text(),
            format!(
                "Commit messages, oldest first:\n- {}: Add the uploader\n- {}: Retry uploads",
                short(&first),
                short(&second)
            )
        );
    }

    #[test]
    fn a_long_message_is_cut_to_2_kib() {
        let (dir, repo, bin) = new_repo("main");
        let id = commit(dir.path(), &"a".repeat(3000));
        let ids = [id.clone()];

        let context = item(&request(&repo, Reviewed::Commits(&ids), None, &bin)).unwrap();

        assert_eq!(
            context.item.text(),
            format!(
                "Commit messages, oldest first:\n- {}: {} (cut)\n\nBranch: main",
                short(&id),
                "a".repeat(2048)
            )
        );
    }

    #[test]
    fn messages_over_8_kib_keep_the_newest() {
        let (dir, repo, bin) = new_repo("main");
        let ids: Vec<CommitId> =
            (1..=5).map(|n| commit(dir.path(), &format!("{n}{}", "m".repeat(1999)))).collect();

        let context = item(&request(&repo, Reviewed::Commits(&ids), None, &bin)).unwrap();

        let shown: Vec<&str> = context
            .item
            .text()
            .lines()
            .filter_map(|line| line.strip_prefix("- "))
            .map(|line| &line[..15])
            .collect();
        let expected: Vec<String> =
            ids[1..].iter().zip(2..).map(|(id, n)| format!("{}: {n}", short(id))).collect();
        assert_eq!(shown, expected);
        assert_eq!(
            left_out(&context),
            ["the messages of the 1 oldest commits, to keep the intent within its size"]
        );
    }

    #[test]
    fn uncommitted_changes_without_a_transcript_say_so_in_one_line() {
        let (dir, repo, bin) = new_repo("main");

        let context =
            item(&request(&repo, Reviewed::Uncommitted { base: None }, None, &bin)).unwrap();

        assert_eq!(
            context.item.text(),
            "No commit message, and no request to a coding agent, says what this change is for."
        );
        assert!(context.left_out.is_empty(), "{:?}", context.left_out);

        let base = commit(dir.path(), "Start");
        let context =
            item(&request(&repo, Reviewed::Uncommitted { base: Some(&base) }, None, &bin)).unwrap();

        assert_eq!(
            context.item.text(),
            "No commit message, and no request to a coding agent, says what this change is for.\n\n\
             Branch: main"
        );
    }

    #[test]
    fn uncommitted_changes_show_the_requests_sent_before_now() {
        let (_dir, repo, bin) = new_repo("main");
        let (_transcript_dir, transcript) =
            transcript(&[prompt(&at_second(1), "first"), prompt(&at_second(2), "second")]);
        let request = Request {
            now: Timestamp::from_millis(millis_at_second(2)),
            ..request(&repo, Reviewed::Uncommitted { base: None }, Some(&transcript), &bin)
        };

        let context = item(&request).unwrap();

        assert_eq!(
            context.item.text(),
            "The user's latest requests to the coding agent, newest last:\n- first"
        );
    }

    #[test]
    fn a_transcript_that_cannot_be_read_is_one_line_and_left_out() {
        let (_dir, repo, bin) = new_repo("main");
        let gone = bin.path().join("gone\u{1b}.jsonl");

        let context =
            item(&request(&repo, Reviewed::Uncommitted { base: None }, Some(&gone), &bin)).unwrap();

        let reason = |escaped: &str| {
            format!(
                "the agent's transcript {}/gone{escaped}.jsonl does not exist; the session may \
                 have been deleted, so its requests are left out",
                bin.path().display()
            )
        };
        assert_eq!(
            context.item.text(),
            format!("The agent's requests could not be read: {}", reason("\\u{1b}"))
        );
        assert_eq!(
            left_out(&context),
            [format!("the agent's requests could not be read: {}", reason("\\u{001B}"))]
        );
    }

    /// Longer than any test needs, so a loaded machine cannot run `gh` out of time.
    const LONG_ENOUGH: Duration = Duration::from_secs(600);
    const GH_ANSWER: &str = r#"printf '%s\n' "$@" > "$0.called"
printf '%s' '{"number":12,"title":"Uploads fail","body":"On slow networks.","state":"OPEN"}'"#;

    #[test]
    fn the_linked_issue_is_fetched_when_github_issues_is_on() {
        let (dir, repo, bin) = new_repo("main");
        write_program(bin.path(), "gh", GH_ANSWER);
        let id = commit(dir.path(), "Retry uploads\n\nSee #3. Fixes #12.");
        let ids = [id.clone()];
        let request =
            Request { github_issues: true, ..request(&repo, Reviewed::Commits(&ids), None, &bin) };

        let context = item_within(&request, MAX_ITEM_BYTES, LONG_ENOUGH).unwrap();

        assert_eq!(
            context.item.text(),
            format!(
                "Commit messages, oldest first:\n- {}: Retry uploads\\n\\nSee #3. Fixes #12.\n\n\
                 Branch: main\n\n\
                 Linked issue #12 (open): Uploads fail\nOn slow networks.",
                short(&id)
            )
        );
        let called = fs::read_to_string(bin.path().join("gh.called")).unwrap();
        assert_eq!(called, "issue\nview\n12\n--json\nnumber,title,body,state\n");
        assert!(context.states_purpose);
    }

    #[test]
    fn the_branch_names_the_issue_of_uncommitted_changes() {
        let (dir, repo, bin) = new_repo("ana/12-retry");
        write_program(bin.path(), "gh", GH_ANSWER);
        let base = commit(dir.path(), "Start");
        let request = Request {
            github_issues: true,
            ..request(&repo, Reviewed::Uncommitted { base: Some(&base) }, None, &bin)
        };

        let context = item_within(&request, MAX_ITEM_BYTES, LONG_ENOUGH).unwrap();

        assert_eq!(
            context.item.text(),
            "No commit message, and no request to a coding agent, says what this change is for.\n\n\
             Branch: ana/12-retry\n\n\
             Linked issue #12 (open): Uploads fail\nOn slow networks."
        );
    }

    #[test]
    fn an_issue_that_cannot_be_fetched_is_one_line_and_left_out() {
        let (dir, repo, bin) = new_repo("main");
        write_program(
            bin.path(),
            "gh",
            "echo 'GraphQL: Could not resolve to an issue or pull request with the number of 12.' >&2\nexit 1",
        );
        let id = commit(dir.path(), "Fixes #12");
        let ids = [id.clone()];
        let request =
            Request { github_issues: true, ..request(&repo, Reviewed::Commits(&ids), None, &bin) };

        let context = item_within(&request, MAX_ITEM_BYTES, LONG_ENOUGH).unwrap();

        let reason = "issue #12 could not be fetched: gh failed (exit status: 1): GraphQL: Could \
                      not resolve to an issue or pull request with the number of 12.";
        assert_eq!(
            context.item.text(),
            format!(
                "Commit messages, oldest first:\n- {}: Fixes #12\n\nBranch: main\n\n{reason}",
                short(&id)
            )
        );
        assert_eq!(left_out(&context), [reason]);
    }

    #[test]
    fn with_github_issues_off_gh_is_never_run() {
        let (dir, repo, bin) = new_repo("main");
        write_program(bin.path(), "gh", GH_ANSWER);
        let id = commit(dir.path(), "Fixes #12");
        let ids = [id.clone()];

        let context = item(&request(&repo, Reviewed::Commits(&ids), None, &bin)).unwrap();

        assert_eq!(
            context.item.text(),
            format!("Commit messages, oldest first:\n- {}: Fixes #12\n\nBranch: main", short(&id))
        );
        assert!(!bin.path().join("gh.called").exists());
        assert!(context.states_purpose, "a commit message states one");
    }

    #[test]
    fn the_item_stays_within_12_kib_by_dropping_older_requests_then_older_messages() {
        let (dir, repo, bin) = new_repo("main");
        write_program(
            bin.path(),
            "gh",
            &format!(
                "printf '%s' '{{\"number\":12,\"title\":\"{}\",\"body\":\"{}\",\"state\":\"OPEN\"}}'",
                "t".repeat(300),
                "b".repeat(5000)
            ),
        );
        let ids: Vec<CommitId> = (1..=5)
            .map(|n| commit(dir.path(), &format!("Fixes #12 {n}{}", "m".repeat(3000))))
            .collect();
        let lines: Vec<String> = (1..=3)
            .map(|second| prompt(&at_second(second), &format!("{second}{}", "r".repeat(3000))))
            .collect();
        let (_transcript_dir, transcript) = transcript(&lines);
        let request = Request {
            github_issues: true,
            ..request(&repo, Reviewed::Commits(&ids), Some(&transcript), &bin)
        };

        let context = item_within(&request, MAX_ITEM_BYTES, LONG_ENOUGH).unwrap();

        let text = context.item.text();
        assert!(text.len() <= MAX_ITEM_BYTES, "{}", text.len());
        let kept: Vec<&str> = text.lines().filter_map(|line| line.strip_prefix("- ")).collect();
        assert_eq!(kept.len(), 3, "{kept:?}");
        assert!(kept[0].starts_with(&format!("3{}", "r".repeat(100))), "{}", &kept[0][..20]);
        assert!(kept[1].starts_with(&format!("{}: Fixes #12 4", short(&ids[3]))));
        assert!(kept[2].starts_with(&format!("{}: Fixes #12 5", short(&ids[4]))));
        assert!(text.ends_with(&format!("\n{} (cut)", "b".repeat(4096))));
        assert_eq!(
            left_out(&context),
            [
                "the 2 oldest of the agent's latest requests, to keep the intent within its size",
                "the messages of the 3 oldest commits, to keep the intent within its size",
            ]
        );
    }

    #[test]
    fn a_smaller_limit_cuts_the_end_once_only_the_newest_parts_are_left() {
        let (dir, repo, bin) = new_repo("main");
        let ids: Vec<CommitId> = (1..=2)
            .map(|n| commit(dir.path(), &format!("Change {n}{}", "m".repeat(1500))))
            .collect();
        let request = request(&repo, Reviewed::Commits(&ids), None, &bin);

        let context = item_within(&request, 1000, LONG_ENOUGH).unwrap();

        let text = context.item.text();
        assert!(text.len() <= 1000, "{}", text.len());
        assert!(text.ends_with(" (cut)"), "{text}");
        assert_eq!(
            left_out(&context),
            [
                "the messages of the 1 oldest commits, to keep the intent within its size",
                "the end of the intent, to keep it within 1000 bytes",
            ]
        );
    }
}
