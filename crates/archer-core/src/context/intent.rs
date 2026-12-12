//! What the author asked their coding agent for, read from the agent's session transcript.
//!
//! Claude Code's transcript is JSON Lines in an undocumented format that changes between
//! versions, so the reader is lenient: a line it does not understand is skipped, never an
//! error.

use std::collections::VecDeque;
use std::fs::{self, File};
use std::io::{self, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

use serde::Deserialize;

use crate::time::Timestamp;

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
pub enum IntentError {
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
/// A line is a request when it is a JSON object with `type` and `message.role` both `user`,
/// and a `timestamp` in RFC 3339 form. Its text is a string `message.content`, or the
/// `text` items of an array one joined with a blank line. Left out are:
///
/// - lines marked `isMeta`, `isSidechain` (a subagent's) or `isCompactSummary`;
/// - lines whose `origin.kind` is present and is not `human`, such as task notifications;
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
pub fn requests(path: &Path, before_ms: i64, limit: usize) -> Result<Vec<String>, IntentError> {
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
    Ok(latest.into_iter().map(capped).collect())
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
    kind: Speaker,
    message: Message,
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
    let typed_by_a_person = line.kind == Speaker::User
        && line.message.role == Speaker::User
        && !line.is_meta
        && !line.is_sidechain
        && !line.is_compact_summary
        && line.origin.is_none_or(|origin| origin.kind == OriginKind::Human);
    if !typed_by_a_person {
        return None;
    }
    let sent = Timestamp::parse_rfc3339(&line.timestamp)?;
    if sent.as_millis() >= before_ms {
        return None;
    }
    let text = match line.message.content {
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

fn capped(mut text: String) -> String {
    if text.len() <= REQUEST_BYTES {
        return text;
    }
    let mut end = REQUEST_BYTES;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    text.truncate(end);
    text.push_str(CUT_MARKER);
    text
}

#[cfg(test)]
mod tests {
    use std::io::Write;
    use std::process::Command;

    use serde_json::{Value, json};
    use tempfile::TempDir;

    use super::*;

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
}
