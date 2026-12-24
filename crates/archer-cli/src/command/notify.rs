//! `archer notify`: run by git hooks to record a commit or rewrite.
//!
//! A hook must never slow down or fail a git command, so this prints nothing and always
//! exits 0. A failure goes to the log instead.

use std::env;
use std::io::{self, Read};

use archer_core::agent::Agent;
use archer_core::event::{self, Event, EventError, EventKind};
use archer_core::git::{CommitId, Repo};
use archer_core::ipc::{self, SEND_DEADLINE};
use archer_core::paths::Paths;
use archer_core::time::Timestamp;

use super::{current_dir, log_failure, lossy_text, required_repo};
use crate::output::{Failure, Message, Output};

/// Arguments of `archer notify`. Clap takes them as they are and [`parse`] reads them, so
/// that no argument a hook passes can make `notify` fail.
#[derive(Debug, clap::Args)]
#[command(override_usage = "archer notify [--agent <AGENT>] [--session <ID>] commit\n       \
                            archer notify [--agent <AGENT>] [--session <ID>] rewrite <amend|rebase>")]
pub(crate) struct Args {
    /// `commit` after a commit, or `rewrite amend|rebase` after a rewrite, with git's
    /// `<old> <new>` lines on stdin. `--agent <agent>`, one of the agents Archer supports,
    /// and `--session <id>` name the agent session that caused it.
    #[arg(
        trailing_var_arg = true,
        allow_hyphen_values = true,
        value_name = "ARGS",
        value_parser = lossy_text()
    )]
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
        log_failure(&paths, "notify", &args, failure.as_ref());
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
    match event {
        GitEvent::Commit => {
            let (repo, head) = Repo::discover_with_head(&current_dir()?)?;
            let event = Event::new(repo.worktree().to_owned(), EventKind::Commit(head), at)?;
            ipc::send(paths, &from_source(event, agent, session)?, SEND_DEADLINE)?;
        }
        GitEvent::Rewrite => {
            let pairs = parse_rewrites(&read_stdin()?)?;
            if pairs.is_empty() {
                return Ok(());
            }
            let repo = required_repo()?;
            // `rewrite_events` copies everything but the kind from this event.
            let base = Event::new(repo.worktree().to_owned(), EventKind::TurnEnd, at)?;
            let events = event::rewrite_events(&from_source(base, agent, session)?, pairs)?;
            ipc::send_all(paths, &events, SEND_DEADLINE)?;
        }
    }
    Ok(())
}

/// `event`, tagged with the agent and session the arguments name, or, when they name neither,
/// with those of the agent whose command git runs in.
fn from_source(
    event: Event,
    agent: Option<Agent>,
    session: Option<String>,
) -> Result<Event, EventError> {
    if agent.is_none() && session.is_none() {
        return Ok(from_surrounding_command(event));
    }
    let event = match agent {
        Some(agent) => event.with_agent(agent),
        None => event,
    };
    match session {
        Some(session) => event.with_session(session),
        None => Ok(event),
    }
}

/// `event`, tagged with the Claude Code session whose command git runs in, if any: Claude Code
/// sets both variables for the commands it runs. Codex run by Claude Code passes them on to
/// its own commands, whose commits are Codex's to report, so they are left untagged. A session
/// id no event may carry is left out rather than losing the event.
fn from_surrounding_command(event: Event) -> Event {
    let in_claude = env::var_os("CLAUDECODE").is_some_and(|value| value == "1");
    let in_codex = ["CODEX_THREAD_ID", "CODEX_CI"].iter().any(|name| env::var_os(name).is_some());
    if !in_claude || in_codex {
        return event;
    }
    let event = event.with_agent(Agent::Claude);
    match env::var("CLAUDE_CODE_SESSION_ID") {
        Ok(session) if !session.is_empty() => event.clone().with_session(session).unwrap_or(event),
        _ => event,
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

#[cfg(test)]
mod tests {
    use archer_core::agent::Agent;

    use super::{GitEvent, Notice, parse, parse_rewrites};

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
            ("--agent bogus commit", "`bogus` is not a valid agent"),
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
}
