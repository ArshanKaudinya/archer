//! Claude Code's session transcripts: what the user typed and what the agent answered.
//!
//! A transcript is JSON Lines in an undocumented format that changes between versions, so the
//! reader is lenient: a line it does not understand is skipped, never an error.

use std::fs::{self, File};
use std::io;
use std::path::{Path, PathBuf};

use serde::Deserialize;

use crate::time::Timestamp;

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
pub(crate) enum TranscriptError {
    /// Nothing exists at the transcript's path.
    #[error(
        "the agent's transcript {} does not exist; the session may have been deleted",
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

/// Opens the transcript at `path`, which may be a symlink but must lead to a regular file.
///
/// # Errors
///
/// [`TranscriptError::NotFound`] when nothing is at `path`, [`TranscriptError::NotAFile`] when
/// it is not a regular file, and [`TranscriptError::Read`] when it cannot be opened.
pub(crate) fn open(path: &Path) -> Result<File, TranscriptError> {
    // Checked before opening, because opening a pipe would wait for a writer.
    if !fs::metadata(path).map_err(|source| TranscriptError::of(path, source))?.is_file() {
        return Err(TranscriptError::NotAFile { path: path.to_owned() });
    }
    File::open(path).map_err(|source| TranscriptError::of(path, source))
}

impl TranscriptError {
    /// `source`, met while reading the transcript at `path`.
    pub(crate) fn of(path: &Path, source: io::Error) -> TranscriptError {
        let path = path.to_owned();
        if source.kind() == io::ErrorKind::NotFound {
            TranscriptError::NotFound { path }
        } else {
            TranscriptError::Read { path, source }
        }
    }
}

/// What a line of a transcript says.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Said {
    pub(crate) at: Timestamp,
    pub(crate) by: By,
    pub(crate) text: String,
}

/// Who said it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum By {
    /// The user, in a prompt that began a turn of the agent.
    UserPrompt,
    /// The user, while the agent was working on an earlier prompt.
    UserMeanwhile,
    /// The agent.
    Agent,
}

/// What `line` says, when the user typed it or the agent answered it.
///
/// Such a line is a JSON object with a `timestamp` in RFC 3339 form and one of three shapes:
/// `type` and `message.role` are both `user`, or both `assistant`, or, for what the user sent
/// while the agent was working, `type` is `attachment` and `attachment.type` is
/// `queued_command`. Its text is `message.content` or `attachment.prompt`: a string, or the
/// `text` items of an array joined with a blank line. Left out are:
///
/// - lines marked `isMeta`, `isSidechain` (a subagent's), `isCompactSummary` or
///   `isApiErrorMessage`;
/// - lines whose `origin.kind` is present and is not `human`, such as task notifications;
/// - queued commands whose `commandMode` is present and is not `prompt`;
/// - content items other than text, such as `tool_result` and images;
/// - text of the user's that, after leading whitespace, opens with one of Claude Code's own
///   tags, such as `<command-name>`, `<local-command-stdout>`, `<bash-input>`,
///   `<task-notification>` or `<system-reminder>`;
/// - text that is empty or only whitespace, and lines that are not valid UTF-8.
pub(crate) fn said(line: &[u8]) -> Option<Said> {
    let line: Line = serde_json::from_str(std::str::from_utf8(line).ok()?).ok()?;
    if line.is_meta || line.is_sidechain || line.is_compact_summary || line.is_api_error_message {
        return None;
    }
    let (by, content, origin) = match line.kind {
        LineKind::User => {
            let message = line.message.filter(|message| message.role == Speaker::User)?;
            (By::UserPrompt, message.content, line.origin)
        }
        LineKind::Assistant => {
            let message = line.message.filter(|message| message.role == Speaker::Assistant)?;
            (By::Agent, message.content, None)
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
            (By::UserMeanwhile, queued.prompt?, queued.origin)
        }
        LineKind::Other => return None,
    };
    if origin.is_some_and(|origin| origin.kind != OriginKind::Human) {
        return None;
    }
    let is_said = |text: &str| match by {
        By::UserPrompt | By::UserMeanwhile => is_typed(text),
        By::Agent => !text.trim().is_empty(),
    };
    let text = match content {
        Content::Text(text) => text,
        Content::Items(items) => items
            .into_iter()
            .filter_map(|item| match item {
                Item::Text { text } if is_said(&text) => Some(text),
                Item::Text { .. } | Item::Other => None,
            })
            .collect::<Vec<_>>()
            .join("\n\n"),
    };
    is_said(&text).then_some(())?;
    Some(Said { at: Timestamp::parse_rfc3339(&line.timestamp)?, by, text })
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
#[expect(
    clippy::struct_excessive_bools,
    reason = "Claude Code marks a line with a flag of its own for each"
)]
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
    #[serde(default)]
    is_api_error_message: bool,
    origin: Option<Origin>,
}

#[derive(Deserialize)]
#[serde(rename_all = "lowercase")]
enum LineKind {
    User,
    Assistant,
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
    Assistant,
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
