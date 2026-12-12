//! `archer notify`: run by git hooks to record a commit or rewrite.
//!
//! A hook must never slow down or fail a git command, so this prints nothing and always
//! exits 0. A failure goes to the log instead.

use std::error::Error;
use std::fs::OpenOptions;
use std::io::{self, Read, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::time::Instant;

use archer_core::agent::Agent;
use archer_core::event::{self, Event, EventError, EventKind};
use archer_core::git::{CommitId, Repo};
use archer_core::ipc::{self, SEND_DEADLINE};
use archer_core::paths::Paths;
use archer_core::time::Timestamp;

use crate::output::{Failure, Message, Output};

const PRIVATE_FILE_MODE: u32 = 0o600;

/// Arguments of `archer notify`. Clap takes them as they are and [`parse`] reads them, so
/// that no argument a hook passes can make `notify` fail.
#[derive(Debug, clap::Args)]
#[command(override_usage = "archer notify [--agent <AGENT>] [--session <ID>] commit\n       \
                            archer notify [--agent <AGENT>] [--session <ID>] rewrite <amend|rebase>")]
pub(crate) struct Args {
    /// `commit` after a commit, or `rewrite amend|rebase` after a rewrite, with git's
    /// `<old> <new>` lines on stdin. `--agent <claude|codex|cursor|gemini>` and
    /// `--session <id>` name the agent session that caused it.
    #[arg(trailing_var_arg = true, allow_hyphen_values = true, value_name = "ARGS")]
    args: Vec<String>,
}

/// What a hook reported, read from its arguments.
#[derive(Debug, PartialEq, Eq)]
struct Notice {
    event: GitEvent,
    agent: Option<Agent>,
    session: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum GitEvent {
    /// A commit was made: the `post-commit` hook.
    Commit,
    /// Commits were amended or rebased: the `post-rewrite` hook.
    Rewrite,
}

#[expect(clippy::unnecessary_wraps, reason = "main runs every command through one signature")]
pub(crate) fn run(args: Args, _out: &mut Output) -> Result<(), Failure> {
    let Args { args } = args;
    // Without a home directory there is no log either, so there is nowhere to report to.
    let Ok(paths) = Paths::from_env() else {
        return Ok(());
    };
    if let Err(failure) =
        parse(&args).map_err(Failure::from).and_then(|notice| notify(&paths, notice))
    {
        log_failure(&paths, &args, failure.as_ref());
    }
    Ok(())
}

/// Reads `notify`'s arguments. `--agent` and `--session` may come anywhere. Once the
/// event's own arguments are complete, anything else is ignored, because a later git may
/// pass more to its hooks.
fn parse(args: &[String]) -> Result<Notice, Message> {
    let mut agent = None;
    let mut session = None;
    let mut words = Vec::new();
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        let (option, inline) = match arg.split_once('=') {
            Some((option, value)) => (option, Some(value)),
            None => (arg.as_str(), None),
        };
        if matches!(option, "--agent" | "--session") {
            let value = inline
                .or_else(|| args.next().map(String::as_str))
                .ok_or_else(|| Message(format!("`{option}` needs a value")))?;
            if option == "--agent" {
                agent = Some(value.parse::<Agent>().map_err(|error| Message(error.to_string()))?);
            } else {
                session = Some(value.to_owned());
            }
        } else if !is_complete(&words) {
            if arg.starts_with('-') {
                return Err(Message(format!("`{arg}` is not an option of `archer notify`")));
            }
            words.push(arg.as_str());
        }
    }
    let event = match words.as_slice() {
        ["commit"] => GitEvent::Commit,
        ["rewrite", "amend" | "rebase"] => GitEvent::Rewrite,
        ["rewrite", by] => {
            return Err(Message(format!(
                "`{by}` is not a rewrite Archer knows; expected `amend` or `rebase`"
            )));
        }
        ["rewrite"] => return Err(Message("`rewrite` needs `amend` or `rebase`".to_owned())),
        [] => return Err(Message("no event given; expected `commit` or `rewrite`".to_owned())),
        [other, ..] => {
            return Err(Message(format!(
                "`{other}` is not an event; expected `commit` or `rewrite`"
            )));
        }
    };
    Ok(Notice { event, agent, session })
}

/// Whether `words` already hold everything their event needs.
fn is_complete(words: &[&str]) -> bool {
    !matches!(words, [] | ["rewrite"])
}

fn notify(paths: &Paths, notice: Notice) -> Result<(), Failure> {
    let Notice { event, agent, session } = notice;
    let at = Timestamp::now();
    let cwd = std::env::current_dir()
        .map_err(|error| Message(format!("could not read the current directory: {error}")))?;
    match event {
        GitEvent::Commit => {
            let (repo, head) = Repo::discover_with_head(&cwd)?;
            let event = Event::new(repo.worktree().to_owned(), EventKind::Commit(head), at)?;
            ipc::send(paths, &from_source(event, agent, session)?, SEND_DEADLINE)?;
        }
        GitEvent::Rewrite => {
            let pairs = parse_rewrites(&read_stdin()?)?;
            if pairs.is_empty() {
                return Ok(());
            }
            let repo = Repo::discover(&cwd)?;
            // `rewrite_events` copies everything but the kind from this event.
            let base = Event::new(repo.worktree().to_owned(), EventKind::TurnEnd, at)?;
            let events = event::rewrite_events(&from_source(base, agent, session)?, pairs)?;
            let start = Instant::now();
            for event in &events {
                ipc::send(paths, event, SEND_DEADLINE.saturating_sub(start.elapsed()))?;
            }
        }
    }
    Ok(())
}

fn from_source(
    event: Event,
    agent: Option<Agent>,
    session: Option<String>,
) -> Result<Event, EventError> {
    let event = match agent {
        Some(agent) => event.with_agent(agent),
        None => event,
    };
    match session {
        Some(session) => event.with_session(session),
        None => Ok(event),
    }
}

fn read_stdin() -> Result<String, Message> {
    let mut input = Vec::new();
    io::stdin()
        .lock()
        .read_to_end(&mut input)
        .map_err(|error| Message(format!("could not read the post-rewrite input: {error}")))?;
    String::from_utf8(input).map_err(|_| Message("the post-rewrite input is not UTF-8".to_owned()))
}

/// Git's `post-rewrite` input: one `<old> <new>` line per rewritten commit, where git may
/// add a third field that Archer does not need. One malformed line rejects the whole input,
/// because the input as a whole is then not what Archer understands.
fn parse_rewrites(input: &str) -> Result<Vec<(CommitId, CommitId)>, Message> {
    input
        .lines()
        .enumerate()
        .filter(|(_, line)| !line.trim().is_empty())
        .map(|(index, line)| {
            let mut fields = line.splitn(3, ' ').map(str::parse::<CommitId>);
            match (fields.next(), fields.next()) {
                (Some(Ok(old)), Some(Ok(new))) => Ok((old, new)),
                _ => Err(Message(format!(
                    "line {} of the post-rewrite input is not `<old commit> <new commit>`, \
                     so no rewrite was recorded",
                    index + 1
                ))),
            }
        })
        .collect()
}

/// Appends one line to the log. If even that fails, the failure is dropped: there is no
/// other place a hook may report it.
fn log_failure(paths: &Paths, args: &[String], failure: &dyn Error) {
    let line = format!(
        "{} archer notify {}: {}\n",
        Timestamp::now().as_millis(),
        escape(&args.join(" ")),
        one_line(failure)
    );
    let _ = append_to_log(paths, &line);
}

fn append_to_log(paths: &Paths, line: &str) -> io::Result<()> {
    paths.create_state_dir().map_err(io::Error::other)?;
    OpenOptions::new()
        .append(true)
        .create(true)
        .mode(PRIVATE_FILE_MODE)
        .open(paths.log())?
        .write_all(line.as_bytes())
}

/// `error` and its causes on one escaped line, leaving out a cause its message already says.
fn one_line(error: &dyn Error) -> String {
    let mut text = error.to_string();
    let mut cause = error.source();
    while let Some(source) = cause {
        let message = source.to_string();
        if !text.contains(&message) {
            text.push_str(": ");
            text.push_str(&message);
        }
        cause = source.source();
    }
    escape(&text)
}

/// `text` with every character escaped that could break the line or hide what it says.
/// `archer-core`'s escaper is private to it, so this uses the standard library's rules,
/// which escape the same characters, keeping quotes and backslashes as they are.
fn escape(text: &str) -> String {
    text.chars()
        .map(|c| match c {
            '\'' | '"' | '\\' => c.to_string(),
            c => c.escape_debug().to_string(),
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use archer_core::agent::Agent;

    use super::{GitEvent, Notice, escape, parse, parse_rewrites};

    const A: &str = "1111111111111111111111111111111111111111";
    const B: &str = "2222222222222222222222222222222222222222";
    const C: &str = "3333333333333333333333333333333333333333";

    fn parse_words(args: &str) -> Result<Notice, String> {
        let args: Vec<String> = args.split_whitespace().map(str::to_owned).collect();
        parse(&args).map_err(|error| error.0)
    }

    #[test]
    fn a_commit_is_read_with_or_without_its_agent_and_session_anywhere() {
        let plain = Notice { event: GitEvent::Commit, agent: None, session: None };
        let from_claude = || Notice {
            event: GitEvent::Commit,
            agent: Some(Agent::Claude),
            session: Some("s1".into()),
        };

        assert_eq!(parse_words("commit"), Ok(plain));
        assert_eq!(parse_words("--agent claude --session s1 commit"), Ok(from_claude()));
        assert_eq!(parse_words("commit --session=s1 --agent=claude"), Ok(from_claude()));
    }

    #[test]
    fn arguments_after_a_complete_event_are_ignored() {
        let rewrite = Notice { event: GitEvent::Rewrite, agent: None, session: None };

        assert_eq!(parse_words("rewrite amend extra-arg --future-flag"), Ok(rewrite));
        assert_eq!(parse_words("commit extra").map(|notice| notice.event), Ok(GitEvent::Commit));
    }

    #[test]
    fn invalid_arguments_are_explained() {
        for (args, expected) in [
            ("--agent bogus commit", "`bogus` is not a supported agent"),
            ("commit --agent", "`--agent` needs a value"),
            ("--bogus commit", "`--bogus` is not an option"),
            ("", "no event given"),
            ("push", "`push` is not an event"),
            ("rewrite", "`rewrite` needs `amend` or `rebase`"),
            ("rewrite squash", "`squash` is not a rewrite Archer knows"),
        ] {
            let error = parse_words(args).unwrap_err();
            assert!(error.starts_with(expected), "{args}: {error}");
        }
    }

    #[test]
    fn rewrite_lines_are_parsed_in_order_skipping_blank_lines_and_extra_fields() {
        let input = format!("{A} {B}\n\n  \n{B} {C} extra info\n");

        let pairs = parse_rewrites(&input).unwrap();

        let ids: Vec<_> = pairs.iter().map(|(old, new)| (old.as_str(), new.as_str())).collect();
        assert_eq!(ids, [(A, B), (B, C)]);
    }

    #[test]
    fn one_malformed_line_rejects_the_whole_input_and_names_the_line() {
        for bad in [A.to_owned(), format!("{A}  {B}"), format!("{A} HEAD"), "garbage".to_owned()] {
            let input = format!("{A} {B}\n{bad}\n");

            let error = parse_rewrites(&input).unwrap_err();

            assert!(error.0.starts_with("line 2 "), "{bad}: {}", error.0);
        }
    }

    #[test]
    fn escaping_keeps_the_text_on_one_line_and_visible() {
        let escaped = escape("a\nb\r\u{1b}[2J\u{2028}\u{202E}c's \"d\" \\e");

        assert_eq!(escaped, r#"a\nb\r\u{1b}[2J\u{2028}\u{202e}c's "d" \e"#);
    }
}
