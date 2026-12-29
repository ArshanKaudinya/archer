//! One turn of an agent's session, read from its transcript.

use std::io::{BufRead, BufReader};
use std::path::Path;

use crate::time::Timestamp;
use crate::transcript::{self, By, Said, TranscriptError};

/// What was said in one turn: from a prompt of yours to the next.
#[derive(Debug, PartialEq, Eq)]
pub(super) struct Turn {
    /// When you sent the prompt.
    pub(super) started_at: Timestamp,
    /// The agent's last message before it, which a short prompt such as "yes" answers.
    pub(super) answers: Option<String>,
    /// The prompt, then what you sent while the agent worked on it.
    pub(super) requests: Vec<String>,
    /// The agent's last message of the turn.
    pub(super) report: Option<String>,
    /// Whether the agent said something after the turn was taken to have ended, because a hook
    /// or a background task kept it going.
    pub(super) went_on: bool,
}

/// The turn that had begun in the session at `path` by `ended_at`, or `None` when you had sent
/// no prompt by then. The whole transcript is read, because a long turn is worth checking most.
pub(super) fn read(path: &Path, ended_at: Timestamp) -> Result<Option<Turn>, TranscriptError> {
    let mut lines = BufReader::new(transcript::open(path)?);
    let mut line = Vec::new();
    let mut last_answer = None;
    let mut turn: Option<Turn> = None;
    loop {
        line.clear();
        let read = lines
            .read_until(b'\n', &mut line)
            .map_err(|source| TranscriptError::of(path, source))?;
        if read == 0 {
            return Ok(turn);
        }
        let Some(Said { at, by, text }) = transcript::said(&line) else { continue };
        match (by, &mut turn) {
            (By::UserPrompt, _) if at > ended_at => return Ok(turn),
            (By::UserPrompt, _) => {
                turn = Some(Turn {
                    started_at: at,
                    answers: last_answer.take(),
                    requests: vec![text],
                    report: None,
                    went_on: false,
                });
            }
            (By::UserMeanwhile, Some(turn)) => turn.requests.push(text),
            (By::UserMeanwhile, None) => {}
            (By::Agent, turn) => {
                if let Some(turn) = turn {
                    turn.went_on |= at > ended_at;
                    turn.report = Some(text.clone());
                }
                last_answer = Some(text);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::fs;

    use serde_json::json;
    use tempfile::TempDir;

    use super::*;

    fn time(second: u32) -> String {
        format!("2026-01-02T03:04:{second:02}.000Z")
    }

    fn at(second: u32) -> Timestamp {
        Timestamp::parse_rfc3339(&time(second)).unwrap()
    }

    fn typed(second: u32, text: &str) -> String {
        json!({ "type": "user", "timestamp": time(second),
                "message": { "role": "user", "content": text } })
        .to_string()
    }

    fn meanwhile(second: u32, text: &str) -> String {
        json!({ "type": "attachment", "timestamp": time(second),
                "attachment": { "type": "queued_command", "prompt": text } })
        .to_string()
    }

    fn answered(second: u32, text: &str) -> String {
        json!({ "type": "assistant", "timestamp": time(second),
                "message": { "role": "assistant", "content": [{ "type": "text", "text": text }] } })
        .to_string()
    }

    fn read_lines(lines: &[String], ended_at: Timestamp) -> Option<Turn> {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("session.jsonl");
        fs::write(&path, lines.join("\n")).unwrap();
        read(&path, ended_at).unwrap()
    }

    #[test]
    fn a_turn_holds_what_it_answers_every_request_and_the_last_message() {
        let lines = [
            typed(1, "Look for bugs"),
            answered(2, "I found two bugs. Fix both?"),
            typed(3, "yes"),
            answered(4, "Starting."),
            meanwhile(5, "and add a test"),
            answered(6, "Fixed both."),
        ];

        let turn = read_lines(&lines, at(7)).unwrap();

        assert_eq!(
            turn,
            Turn {
                started_at: at(3),
                answers: Some("I found two bugs. Fix both?".to_owned()),
                requests: vec!["yes".to_owned(), "and add a test".to_owned()],
                report: Some("Fixed both.".to_owned()),
                went_on: false,
            }
        );
    }

    #[test]
    fn a_later_prompt_ends_the_turn() {
        let lines = [
            typed(1, "Add a cap"),
            answered(2, "Added."),
            typed(9, "Now the docs"),
            answered(10, "Done."),
        ];

        let turn = read_lines(&lines, at(3)).unwrap();

        assert_eq!(turn.requests, ["Add a cap"]);
        assert_eq!(turn.report.as_deref(), Some("Added."));
        assert!(!turn.went_on);
    }

    #[test]
    fn an_answer_after_the_end_shows_that_the_turn_went_on() {
        let lines = [typed(1, "Add a cap"), answered(2, "Added."), answered(5, "Fixed a finding.")];

        assert!(read_lines(&lines, at(3)).unwrap().went_on);
        assert!(!read_lines(&lines, at(5)).unwrap().went_on);
    }

    #[test]
    fn what_a_subagent_said_and_an_api_error_are_not_the_report() {
        let marked = |second, field: &str| {
            let mut line: serde_json::Value =
                serde_json::from_str(&answered(second, "Not the agent.")).unwrap();
            line[field] = json!(true);
            line.to_string()
        };
        let lines = [
            typed(1, "Add a cap"),
            answered(2, "Added."),
            marked(3, "isSidechain"),
            marked(4, "isApiErrorMessage"),
        ];

        assert_eq!(read_lines(&lines, at(5)).unwrap().report.as_deref(), Some("Added."));
    }

    #[test]
    fn a_session_without_a_prompt_has_no_turn() {
        assert_eq!(read_lines(&[answered(1, "Hello")], at(2)), None);
        assert_eq!(read_lines(&[typed(3, "Add a cap")], at(2)), None);
    }
}
