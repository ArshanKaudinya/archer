//! `archer hook`: run by a coding agent's hooks, Claude Code's or Codex's, to report its work
//! and deliver findings.
//!
//! A hook must never disrupt the agent. A real failure is written to the log, and the hook
//! exits 0 without output; so does anything that is normal for a session, such as working
//! outside a git repository. Only a delivery prints, or a note to you: that a session has had
//! its rounds, or, as one starts, that your commits are not reviewed; and only a commit's delivery exits 2, which wakes Claude Code through an
//! `asyncRewake` hook. Codex cannot be woken that way, so its commit hook never waits, and
//! its `Stop` hook waits a little for the reviews of the session's commits instead. The
//! agents' hooks differ only in what they read and print. See docs/agents.md.
//!
//! A hook acts only in a repository where Archer is installed, so that a session that
//! moves into another repository does not enrol it.

use std::error::Error;
use std::io::{self, Read, Write};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::thread;
use std::time::{Duration, Instant};

use archer_core::agent::Agent;
use archer_core::config::Config;
use archer_core::deliver::{self, Batch, Claim, CommitCommand, Encoding, Push};
use archer_core::escape;
use archer_core::event::{Event, EventKind};
use archer_core::git::{CommitId, GitError, NotARepositoryReason, Repo};
use archer_core::install::{self, CODEX_STOP_HOOK_MAX_WAIT, HookEvent};
use archer_core::ipc::{self, SEND_DEADLINE, Wake};
use archer_core::paths::Paths;
use archer_core::queue::{self, Job, JobState, QueueError, Target};
use archer_core::request_check;
use archer_core::store::{Store, StoreError};
use archer_core::time::Timestamp;
use serde::Deserialize;
use serde_json::{Value, json};

use super::{log_failure, lossy_text, open_existing_store};
use crate::output::{Failure, Message, Output};

/// An agent sends a few kilobytes; Claude Code cuts a Bash result to about 30,000 characters.
const MAX_INPUT_BYTES: u64 = 16 * 1024 * 1024;

/// The longest a Bash command may run in Claude Code, used when the input does not say how
/// long the command ran, as Codex's never does.
const MAX_BASH_DURATION: Duration = Duration::from_secs(10 * 60);

/// Allows for git storing whole seconds and for the moment between the command and the hook.
const CLOCK_SLACK: Duration = Duration::from_secs(5);

const POLL_INTERVAL: Duration = Duration::from_secs(1);

/// An error in a note to you is cut to this many characters.
const MAX_ERROR_CHARS: usize = 300;

/// The exit status that makes Claude Code show an `asyncRewake` hook's stderr to Claude.
const WAKE_STATUS: u8 = 2;

/// Arguments of `archer hook`. Clap takes them as they are and [`parse`] reads them, so
/// that no argument an agent passes can make the hook fail.
#[derive(Debug, clap::Args)]
#[command(override_usage = usage())]
pub(crate) struct Args {
    /// The agent, then its hook event. The event's input is read as JSON from stdin.
    #[arg(
        trailing_var_arg = true,
        allow_hyphen_values = true,
        value_name = "ARGS",
        value_parser = lossy_text()
    )]
    args: Vec<String>,
}

/// The agents whose hooks Archer installs, in the order `--help` lists them.
const HOOKED_AGENTS: [Agent; 2] = [Agent::Claude, Agent::Codex];

/// `archer hook claude <post-tool-use|…>`, and a line for each other agent, listing every
/// event Archer handles.
fn usage() -> String {
    HOOKED_AGENTS
        .map(|agent| format!("archer hook {agent} <{}>", arguments(agent).join("|")))
        .join("\n       ")
}

/// The command-line names of the events Archer handles for `agent`.
fn arguments(agent: Agent) -> Vec<&'static str> {
    install::hook_events(agent).iter().map(|event| event.argument()).collect()
}

/// The agent's name as its user knows it.
fn product(agent: Agent) -> &'static str {
    match agent {
        Agent::Claude => "Claude Code",
        Agent::Codex => "Codex",
        Agent::Cursor => "Cursor",
        Agent::Gemini => "Gemini CLI",
    }
}

/// The fields of an agent's hook input that every event uses. Claude Code and Codex name
/// them alike.
#[derive(Debug, Deserialize)]
struct Session {
    #[serde(rename = "session_id")]
    id: String,
    cwd: PathBuf,
    /// Read leniently, because a review without the session's requests beats no review.
    #[serde(default)]
    transcript_path: Value,
}

/// A session that starts, or goes on.
#[derive(Debug, Deserialize)]
struct SessionStart {
    #[serde(flatten)]
    session: Session,
    /// Why, read leniently: `startup` for a new session.
    #[serde(default)]
    source: Value,
}

/// A finished tool call, whether it succeeded or failed.
#[derive(Debug, Deserialize)]
struct ToolUse {
    #[serde(flatten)]
    session: Session,
    tool_name: String,
    #[serde(default)]
    tool_input: Value,
    /// What the tool gave back after a success, read leniently: Claude Code's Bash gives
    /// an object of its `stdout` and `stderr`, Codex's a shape it does not publish.
    #[serde(default)]
    tool_response: Value,
    /// Claude Code's account of a failure, which holds what the command printed.
    #[serde(default)]
    error: Value,
    /// How long the tool ran, which Claude Code says and Codex does not.
    duration_ms: Option<u64>,
}

#[derive(Debug, Deserialize)]
struct Stop {
    #[serde(flatten)]
    session: Session,
    #[serde(default)]
    stop_hook_active: bool,
}

/// How the hook ends.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Outcome {
    /// Exit 0, with whatever was printed.
    Done,
    /// Exit 2: a commit's findings are on stderr, for Claude to read now.
    Wake,
}

/// Where a running hook writes its failures.
struct Hook<'a> {
    paths: &'a Paths,
    args: &'a [String],
}

impl Hook<'_> {
    fn log(&self, failure: &dyn Error) {
        log_failure(self.paths, "hook", self.args, failure);
    }
}

pub(crate) fn run(args: Args, out: &mut Output) -> ExitCode {
    let Args { args } = args;
    // Without a home directory there is no log either, so there is nowhere to report to.
    let Ok(paths) = Paths::from_env() else {
        return ExitCode::SUCCESS;
    };
    let hook = Hook { paths: &paths, args: &args };
    match parse(&args).map_err(Failure::from).and_then(|event| handle(&hook, event, out)) {
        Ok(Outcome::Done) => ExitCode::SUCCESS,
        Ok(Outcome::Wake) => ExitCode::from(WAKE_STATUS),
        Err(failure) => {
            hook.log(failure.as_ref());
            ExitCode::SUCCESS
        }
    }
}

/// Reads `hook`'s arguments: an agent, then one of its events. Arguments after those are
/// ignored, because a later agent may pass more.
fn parse(args: &[String]) -> Result<(Agent, HookEvent), Message> {
    let [agent, rest @ ..] = args else {
        return Err(Message("no agent given; expected `claude` or `codex`".to_owned()));
    };
    let agent = agent.parse::<Agent>().map_err(|error| Message(error.to_string()))?;
    let events = install::hook_events(agent);
    if events.is_empty() {
        return Err(Message(format!("Archer has no hooks for {agent} yet")));
    }
    let expected = arguments(agent).join(", ");
    let name = product(agent);
    let [event, ..] = rest else {
        return Err(Message(format!("no {name} hook given; expected one of {expected}")));
    };
    let event =
        events.iter().copied().find(|known| known.argument() == event).ok_or_else(|| {
            Message(format!(
                "`{event}` is not a {name} hook Archer handles; expected one of {expected}"
            ))
        })?;
    Ok((agent, event))
}

fn handle(
    hook: &Hook<'_>,
    (agent, event): (Agent, HookEvent),
    out: &mut Output,
) -> Result<Outcome, Failure> {
    let input = read_stdin()?;
    match (agent, event) {
        (_, HookEvent::PostToolUse | HookEvent::PostToolUseFailure) => {
            tool_use(hook, agent, &serde_json::from_slice(&input)?)
        }
        (_, HookEvent::Stop) => stop(hook, agent, &serde_json::from_slice(&input)?, out),
        (Agent::Codex, HookEvent::UserPromptSubmit) => {
            let session: Session = serde_json::from_slice(&input)?;
            start_rounds_over_in_current_store(hook.paths, agent, &session.id)?;
            Ok(Outcome::Done)
        }
        (Agent::Codex, HookEvent::SessionStart) => {
            let session: Session = serde_json::from_slice(&input)?;
            if let Some(repo) = worktree_of(&session.cwd)? {
                let delivery = Delivery { agent, session: &session.id, push: Push::Unprompted };
                deliver_unseen(hook.paths, &repo, delivery, Encoding::Plain, out, |text| {
                    Reply::Text(text.to_owned())
                })?;
            }
            Ok(Outcome::Done)
        }
        (_, HookEvent::UserPromptSubmit) => {
            let session: Session = serde_json::from_slice(&input)?;
            let Some(repo) = worktree_of(&session.cwd)? else {
                start_rounds_over(agent, &session.id)?;
                return Ok(Outcome::Done);
            };
            let context = |text: &str| Reply::Json(added_context(event, text));
            if deliver_gaps(&session.id, out, context)? {
                start_rounds_over(agent, &session.id)?;
                return Ok(Outcome::Done);
            }
            let delivery = Delivery { agent, session: &session.id, push: Push::Prompt };
            deliver_unseen(hook.paths, &repo, delivery, Encoding::JsonString, out, context)?;
            Ok(Outcome::Done)
        }
        (_, HookEvent::SessionStart) => {
            let SessionStart { session, source } = serde_json::from_slice(&input)?;
            let Some(repo) = worktree_of(&session.cwd)? else {
                return Ok(Outcome::Done);
            };
            let note = if source == "startup" { not_reviewing(hook.paths)? } else { None };
            let context = |text: &str| {
                let mut reply = added_context(event, text);
                if let Some(note) = &note {
                    reply["systemMessage"] = json!(note);
                }
                Reply::Json(reply)
            };
            let delivery = Delivery { agent, session: &session.id, push: Push::Unprompted };
            let printed =
                deliver_unseen(hook.paths, &repo, delivery, Encoding::JsonString, out, context)?;
            if let Some(note) = note.filter(|_| !printed) {
                print(&Reply::Json(json!({ "systemMessage": note })), out)?;
            }
            Ok(Outcome::Done)
        }
    }
}

/// The reply of a hook for `event` that adds `text` to the session.
fn added_context(event: HookEvent, text: &str) -> Value {
    json!({
        "hookSpecificOutput": {
            "hookEventName": event.hook_event_name(),
            "additionalContext": text,
        }
    })
}

/// What to tell you when commits are not being reviewed, which otherwise looks the same as
/// commits without bugs.
fn not_reviewing(paths: &Paths) -> Result<Option<String>, Failure> {
    if !engine_listening(&paths.socket()) {
        return Ok(Some(
            "Archer is not running, so your commits are not reviewed. Run `archer` in a terminal \
             to start it."
                .to_owned(),
        ));
    }
    let problem = match open_existing_store()? {
        Some(store) => queue::problem_since_last_review(&store)?,
        None => None,
    };
    Ok(problem.map(|problem| {
        let error = problem.error.unwrap_or_else(|| "its last review failed".to_owned());
        format!(
            "Archer is not reviewing your commits: {}. `archer status` says more, and `archer \
             reviewer` chooses who reviews.",
            escape::for_display_truncated(&error, MAX_ERROR_CHARS).trim_end_matches('.')
        )
    }))
}

/// After a Bash command that ran `git commit`, whether it then succeeded or failed: tags
/// the new commit as `agent`'s once [`made_by_command`] says the command made `HEAD`.
/// Claude Code can be woken later, so for Claude the hook then waits for the commit's
/// review while the engine runs, and wakes Claude with what the review found. The delivery
/// settings are read as the review's are, from the commit before the change, so that the
/// agent cannot change what is pushed to it.
fn tool_use(hook: &Hook<'_>, agent: Agent, input: &ToolUse) -> Result<Outcome, Failure> {
    let paths = hook.paths;
    let command = input.tool_input.get("command").and_then(Value::as_str);
    let bash = command.filter(|_| input.tool_name == "Bash");
    let Some(shown) = bash.and_then(deliver::git_commit) else {
        return Ok(Outcome::Done);
    };
    let session = &input.session;
    let Some((repo, head)) = worktree_and_head(&session.cwd)? else {
        return Ok(Outcome::Done);
    };
    let now = Timestamp::now();
    let committed = repo.commit_info(&head)?.committer_time_ms;
    if !made_by_command(input, shown, &head, committed, now) {
        return Ok(Outcome::Done);
    }

    let event = Event::new(repo.worktree().to_owned(), EventKind::Commit(head.clone()), now)?;
    let event = agent_event(hook, agent, event, session)?;
    let wake = ipc::send(paths, &event, SEND_DEADLINE)?;
    if !wakes_later(agent) || !engine_runs(wake, &paths.socket()) {
        return Ok(Outcome::Done);
    }

    let reviewed = Target::Commit(head.clone());
    let wait = Config::load_for_change(paths, &repo, &reviewed)?.config.delivery.wait;
    let Some((mut store, job)) = wait_for_review(paths, &repo, &head, wait)? else {
        return Ok(Outcome::Done);
    };
    if job.state != JobState::Done || !delivered_by(&job, &head) {
        return Ok(Outcome::Done);
    }
    let delivery = Config::load_for_change(paths, &repo, &job.target)?.config.delivery;
    let batch = match &job.target {
        Target::Range { base, head } => Batch::Range { base, head },
        Target::Commit(_) | Target::Snapshot(_) => Batch::Commit(&head),
    };
    let findings = deliver::pending_from_job(&store, &job)?;
    let selected =
        deliver::select(&findings, delivery.max_findings_per_commit, batch, agent, Encoding::Plain);
    let claimed = deliver::claim(
        &mut store,
        selected,
        agent,
        Some(&session.id),
        Push::Wake,
        delivery.max_rounds,
        Timestamp::now(),
    )?;
    let Claim::Findings(claimed) = claimed else {
        return Ok(Outcome::Done);
    };
    let Some(text) = deliver::message(&claimed, findings.len(), batch, agent) else {
        return Ok(Outcome::Done);
    };
    writeln!(io::stderr().lock(), "{text}")?;
    Ok(Outcome::Wake)
}

/// Whether a hook that finishes after `agent`'s tool call can still wake it: only Claude
/// Code's, through `asyncRewake`.
fn wakes_later(agent: Agent) -> bool {
    agent == Agent::Claude
}

/// Whether the command of `input`, which runs a `git commit` that commits and shows it as
/// `shown`, made `head`, committed at `committed_ms`. When the command's running time is
/// known, `head` made while it ran is enough. Otherwise any Bash command's running time
/// applies, and what the command printed must not contradict it: git's summary names
/// `head`, or the command printed no summary to look for, because its commit is quiet or
/// it printed no text at all.
fn made_by_command(
    input: &ToolUse,
    shown: CommitCommand,
    head: &CommitId,
    committed_ms: i64,
    now: Timestamp,
) -> bool {
    let Some(ran_ms) = input.duration_ms else {
        return made_during(committed_ms, now, MAX_BASH_DURATION)
            && (shown == CommitCommand::Quiet
                || printed_no_text_or_summarises(&[&input.tool_response, &input.error], head));
    };
    made_during(committed_ms, now, Duration::from_millis(ran_ms))
}

/// Whether the texts of `results` are all blank, or one holds git's summary of `head`.
fn printed_no_text_or_summarises(results: &[&Value], head: &CommitId) -> bool {
    let mut printed = false;
    let mut summarised = false;
    for result in results {
        each_text(result, &mut |text| {
            printed |= !text.trim().is_empty();
            summarised |= deliver::summarises(text, head);
        });
    }
    summarised || !printed
}

/// Calls `visit` with every text in `value`, at any depth, and every text in a text that
/// is itself JSON, because an agent's tool result may be either and its shape may change.
fn each_text(value: &Value, visit: &mut impl FnMut(&str)) {
    match value {
        Value::String(text) => {
            visit(text);
            if let Ok(inner) = serde_json::from_str::<Value>(text) {
                each_text(&inner, visit);
            }
        }
        Value::Array(items) => items.iter().for_each(|item| each_text(item, visit)),
        Value::Object(fields) => fields.values().for_each(|field| each_text(field, visit)),
        Value::Null | Value::Bool(_) | Value::Number(_) => {}
    }
}

/// Whether a commit made at `committed_ms` was made by a command that ran for `duration`
/// and has just finished.
fn made_during(committed_ms: i64, now: Timestamp, duration: Duration) -> bool {
    let window = duration.saturating_add(CLOCK_SLACK);
    let window_ms = i64::try_from(window.as_millis()).unwrap_or(i64::MAX);
    committed_ms >= now.as_millis().saturating_sub(window_ms)
}

/// Whether an engine runs, after `wake` tried to wake it. A busy engine can miss the
/// wake-up's few milliseconds, so no answer is checked again without a time limit.
fn engine_runs(wake: Wake, socket: &Path) -> bool {
    wake == Wake::Woken || engine_listening(socket)
}

/// Whether an engine accepts connections on `socket`. The engine takes a connection as a
/// wake-up, which costs it one look at an empty spool. Unlike probing the engine lock, it
/// never makes an engine that is starting believe another one runs.
fn engine_listening(socket: &Path) -> bool {
    UnixStream::connect(socket).is_ok()
}

/// Polls, without writing, until the review of `head` has finished or is a range another
/// commit's hook delivers, the engine has stopped, or `wait` has passed. A commit event
/// never puts a finished commit job back in the queue, so a finished job is the review's
/// result. When `head` was joined into a range with other commits, its review is the
/// range's.
fn wait_for_review(
    paths: &Paths,
    repo: &Repo,
    head: &CommitId,
    wait: Duration,
) -> Result<Option<(Store, Job)>, Failure> {
    let deadline = Instant::now() + wait;
    let mut store = None;
    loop {
        match settled_review(&mut store, repo, head) {
            Ok(Some(job)) => return Ok(store.map(|store| (store, job))),
            Ok(None) => {}
            Err(failure) if is_busy(failure.as_ref()) => {}
            Err(failure) => return Err(failure),
        }
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() || !engine_listening(&paths.socket()) {
            return Ok(None);
        }
        thread::sleep(POLL_INTERVAL.min(left));
    }
}

/// The job that reviews `head`, once this hook has nothing more to wait for: the job has
/// finished, or it is a range whose findings another commit's hook delivers. Opens the
/// database the first time it exists.
fn settled_review(
    store: &mut Option<Store>,
    repo: &Repo,
    head: &CommitId,
) -> Result<Option<Job>, Failure> {
    if store.is_none() {
        *store = open_existing_store()?;
    }
    let Some(opened) = store.as_ref() else {
        return Ok(None);
    };
    let Some(repo_id) = queue::find_repo(opened, repo.common_dir())? else {
        return Ok(None);
    };
    let job = queue::find_review(opened, repo_id, &Target::Commit(head.clone()))?;
    Ok(job.filter(|job| {
        matches!(job.state, JobState::Done | JobState::Failed | JobState::Cancelled)
            || !delivered_by(job, head)
    }))
}

/// Whether the hook of the commit `head` delivers the findings of `job`, its review. Only
/// the hook of a range's last commit delivers the range's, so Claude is woken once for
/// them; what it does not show reaches the session as findings it has not seen.
fn delivered_by(job: &Job, head: &CommitId) -> bool {
    match &job.target {
        Target::Range { head: last, .. } => last == head,
        Target::Commit(_) | Target::Snapshot(_) => true,
    }
}

/// Whether `failure` is another process holding the database for longer than the busy
/// timeout, which passes.
fn is_busy(failure: &(dyn Error + 'static)) -> bool {
    matches!(failure.downcast_ref::<StoreError>(), Some(StoreError::Busy { .. }))
        || matches!(
            failure.downcast_ref::<QueueError>(),
            Some(QueueError::Store(StoreError::Busy { .. }))
        )
}

/// At the end of the agent's turn: reports the turn's end, and unless the agent is already
/// continuing because of a stop hook, keeps it working on findings it has not seen. Codex,
/// which a later hook cannot wake, first waits a little for the review of the session's
/// last commit.
fn stop(hook: &Hook<'_>, agent: Agent, input: &Stop, out: &mut Output) -> Result<Outcome, Failure> {
    let session = &input.session;
    let Some(repo) = worktree_of(&session.cwd)? else {
        return Ok(Outcome::Done);
    };
    if let Err(failure) = report_turn_end(hook, agent, &repo, session) {
        hook.log(failure.as_ref());
    }
    if input.stop_hook_active {
        return Ok(Outcome::Done);
    }
    if !wakes_later(agent) {
        wait_for_session_commit(hook.paths, &repo, agent, &session.id)?;
    }
    let delivery = Delivery { agent, session: &session.id, push: Push::Unprompted };
    deliver_unseen(hook.paths, &repo, delivery, Encoding::JsonString, out, |text| {
        Reply::Json(json!({ "decision": "block", "reason": text }))
    })?;
    Ok(Outcome::Done)
}

/// Waits, while the engine runs, for the review of `HEAD` when it is a commit `agent` made
/// in `session` and its review has not finished: at most `delivery.wait_secs`, as the
/// commit before the reviewed change records the repository's, and never longer than
/// [`CODEX_STOP_HOOK_MAX_WAIT`], within the hook's time limit. A commit the session made
/// before `HEAD` was joined into `HEAD`'s review if it was still waiting.
fn wait_for_session_commit(
    paths: &Paths,
    repo: &Repo,
    agent: Agent,
    session: &str,
) -> Result<(), Failure> {
    if !engine_listening(&paths.socket()) {
        return Ok(());
    }
    let head = match repo.resolve_commit("HEAD") {
        Ok(head) => head,
        Err(GitError::UnknownRevision { .. }) => return Ok(()),
        Err(error) => return Err(error.into()),
    };
    let Some(store) = open_existing_store()? else {
        return Ok(());
    };
    let Some(repo_id) = queue::find_repo(&store, repo.common_dir())? else {
        return Ok(());
    };
    let Some(job) = queue::find_review(&store, repo_id, &Target::Commit(head.clone()))? else {
        return Ok(());
    };
    let finished = matches!(job.state, JobState::Done | JobState::Failed | JobState::Cancelled);
    if finished || !job.is_from_session(agent, session) {
        return Ok(());
    }
    let wait = Config::load_for_change(paths, repo, &job.target)?.config.delivery.wait;
    wait_for_review(paths, repo, &head, wait.min(CODEX_STOP_HOOK_MAX_WAIT))?;
    Ok(())
}

fn report_turn_end(
    hook: &Hook<'_>,
    agent: Agent,
    repo: &Repo,
    session: &Session,
) -> Result<(), Failure> {
    let event = Event::new(repo.worktree().to_owned(), EventKind::TurnEnd, Timestamp::now())?;
    ipc::send(hook.paths, &agent_event(hook, agent, event, session)?, SEND_DEADLINE)?;
    Ok(())
}

/// `event`, from `agent`'s `session`, with the session's transcript when the agent reported
/// a valid one. An invalid transcript is logged and left out rather than losing the event.
/// Only the path is read, never the file, so the hook stays within its budget.
fn agent_event(
    hook: &Hook<'_>,
    agent: Agent,
    event: Event,
    session: &Session,
) -> Result<Event, Failure> {
    let event = event.with_agent(agent).with_session(session.id.clone())?;
    let Some(transcript) = session.transcript_path.as_str() else {
        return Ok(event);
    };
    match event.clone().with_transcript(PathBuf::from(transcript)) {
        Ok(with_transcript) => Ok(with_transcript),
        Err(error) => {
            hook.log(&error);
            Ok(event)
        }
    }
}

/// Starts the rounds of `agent`'s session over for your prompt, wherever it works, because a
/// session's rounds count across repositories. Without a database there are none.
fn start_rounds_over(agent: Agent, session_id: &str) -> Result<(), Failure> {
    if let Some(mut store) = open_existing_store()? {
        deliver::start_rounds_over(&mut store, agent, Some(session_id), Timestamp::now())?;
    }
    Ok(())
}

/// Starts the rounds of `agent`'s session over, as [`start_rounds_over`] does, but only in a
/// database that already exists at the current schema. Codex runs this hook in every
/// project, so it must never create the database or migrate it.
fn start_rounds_over_in_current_store(
    paths: &Paths,
    agent: Agent,
    session_id: &str,
) -> Result<(), Failure> {
    let database = paths.database();
    if let Ok(false) = database.try_exists() {
        return Ok(());
    }
    match Store::open_read_only(&database) {
        Ok(_) => {}
        Err(StoreError::SchemaTooOld { .. }) => return Ok(()),
        Err(error) => return Err(error.into()),
    }
    let mut store = Store::open(&database)?;
    deliver::start_rounds_over(&mut store, agent, Some(session_id), Timestamp::now())?;
    Ok(())
}

/// Whose session a hook delivers to, and when.
#[derive(Debug, Clone, Copy)]
struct Delivery<'a> {
    agent: Agent,
    session: &'a str,
    push: Push,
}

/// What a hook prints for the agent.
enum Reply {
    /// One line of JSON, which the agent parses.
    Json(Value),
    /// Plain text, which the agent adds to the session as it is.
    Text(String),
}

/// Claims the findings of `repo`'s worktree that the session has not seen, and prints the
/// reply that `findings_reply` makes of their message, sized as sent in `encoding`, with the
/// delivery settings as `HEAD` records the repository's, which an edit the agent has not
/// committed cannot change. Once the session has had its rounds, prints instead, once, a
/// note to you as the agent's `systemMessage`, which lets the agent stop or start without
/// findings. Without a database there are none. Returns whether it printed anything.
fn deliver_unseen(
    paths: &Paths,
    repo: &Repo,
    delivery: Delivery<'_>,
    encoding: Encoding,
    out: &mut Output,
    findings_reply: impl FnOnce(&str) -> Reply,
) -> Result<bool, Failure> {
    let Delivery { agent, session, push } = delivery;
    let Some(mut store) = open_existing_store()? else {
        return Ok(false);
    };
    let findings = match queue::find_repo(&store, repo.common_dir())? {
        Some(repo_id) => deliver::pending(&store, repo_id, repo.worktree())?,
        None => Vec::new(),
    };
    // Most hooks end here. Reading the config runs git twice, which would double their time.
    if findings.is_empty() {
        if push == Push::Prompt {
            deliver::start_rounds_over(&mut store, agent, Some(session), Timestamp::now())?;
        }
        return Ok(false);
    }
    let config = Config::load_committed(paths, repo)?.config.delivery;
    let limit = config.max_findings_per_commit;
    let selected = deliver::select(&findings, limit, Batch::Unseen, agent, encoding);
    let claimed = deliver::claim(
        &mut store,
        selected,
        agent,
        Some(session),
        push,
        config.max_rounds,
        Timestamp::now(),
    )?;
    let reply = match claimed {
        Claim::Findings(claimed) => {
            deliver::message(&claimed, findings.len(), Batch::Unseen, agent)
                .map(|text| findings_reply(&text))
        }
        Claim::Limited { rounds } => {
            Some(Reply::Json(json!({ "systemMessage": deliver::rounds_note(rounds) })))
        }
        Claim::Withheld => None,
    };
    let Some(reply) = reply else { return Ok(false) };
    print(&reply, out)?;
    Ok(true)
}

/// Prints the reply that `reply` makes of the gaps the request check found in the session's
/// earlier turns, and returns whether there were any. They go alone, since one hook's output
/// has room for one message: the findings the session has not seen wait for its next hook.
fn deliver_gaps(
    session: &str,
    out: &mut Output,
    reply: impl FnOnce(&str) -> Reply,
) -> Result<bool, Failure> {
    let Some(mut store) = open_existing_store()? else {
        return Ok(false);
    };
    let gaps = request_check::undelivered(&store, session)?;
    let Some((text, shown)) = deliver::gaps_message(&gaps, Encoding::JsonString) else {
        return Ok(false);
    };
    request_check::record_delivery(&mut store, &gaps[..shown], Timestamp::now())?;
    print(&reply(&text), out)?;
    Ok(true)
}

fn print(reply: &Reply, out: &mut Output) -> Result<(), Failure> {
    match reply {
        Reply::Json(value) => out.foreign_json(value)?,
        Reply::Text(text) => out.line(text)?,
    }
    Ok(())
}

/// The worktree the agent is working in, or `None` when it works outside one or Archer is
/// not installed in it, both of which are normal.
fn worktree_of(cwd: &Path) -> Result<Option<Repo>, Failure> {
    match Repo::discover(cwd) {
        Ok(repo) => installed(repo),
        Err(error) if is_outside(&error) => Ok(None),
        Err(error) => Err(error.into()),
    }
}

/// Like [`worktree_of`], with `HEAD`, or `None` while there is no commit at all.
fn worktree_and_head(cwd: &Path) -> Result<Option<(Repo, CommitId)>, Failure> {
    match Repo::discover_with_head(cwd) {
        Ok((repo, head)) => Ok(installed(repo)?.map(|repo| (repo, head))),
        Err(GitError::UnknownRevision { .. }) => Ok(None),
        Err(error) if is_outside(&error) => Ok(None),
        Err(error) => Err(error.into()),
    }
}

fn installed(repo: Repo) -> Result<Option<Repo>, Failure> {
    Ok(install::is_installed(&repo)?.then_some(repo))
}

fn is_outside(error: &GitError) -> bool {
    matches!(
        error,
        GitError::NotARepository {
            reason: NotARepositoryReason::Outside | NotARepositoryReason::InsideGitDirectory,
            ..
        }
    )
}

fn read_stdin() -> Result<Vec<u8>, Message> {
    let mut input = Vec::new();
    io::stdin()
        .lock()
        .take(MAX_INPUT_BYTES + 1)
        .read_to_end(&mut input)
        .map_err(|error| Message(format!("could not read the hook input: {error}")))?;
    if input.len() as u64 > MAX_INPUT_BYTES {
        return Err(Message(format!(
            "the hook input is larger than {MAX_INPUT_BYTES} bytes, so it was not read"
        )));
    }
    Ok(input)
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::os::unix::net::UnixListener;
    use std::time::Duration;

    use archer_core::ipc::Wake;
    use archer_core::time::Timestamp;

    use archer_core::agent::Agent;
    use archer_core::install::HookEvent;

    use serde_json::json;

    use super::{
        MAX_BASH_DURATION, Stop, ToolUse, each_text, engine_runs, made_during, parse, usage,
    };

    #[test]
    fn an_engine_too_busy_to_answer_the_wake_up_still_counts_as_running() {
        let dir = std::env::temp_dir().join(format!("archer-hook-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let socket = dir.join("archer.sock");
        let _ = fs::remove_file(&socket);
        let listener = UnixListener::bind(&socket).unwrap();

        let busy = engine_runs(Wake::NoAnswer, &socket);
        let woken = engine_runs(Wake::Woken, &socket);
        drop(listener);
        let stopped = engine_runs(Wake::NoAnswer, &socket);
        fs::remove_dir_all(&dir).unwrap();

        assert_eq!((busy, woken, stopped), (true, true, false));
    }

    #[test]
    fn usage_lists_every_event_of_each_agent() {
        assert_eq!(
            usage(),
            "archer hook claude <post-tool-use|post-tool-use-failure|stop|user-prompt-submit|\
             session-start>\n       archer hook codex <post-tool-use|stop|user-prompt-submit|\
             session-start>"
        );
    }

    fn parse_words(args: &str) -> Result<(Agent, HookEvent), String> {
        let args: Vec<String> = args.split_whitespace().map(str::to_owned).collect();
        parse(&args).map_err(|error| error.0)
    }

    #[test]
    fn each_claude_event_is_read_and_extra_arguments_are_ignored() {
        for &event in archer_core::install::hook_events(Agent::Claude) {
            assert_eq!(
                parse_words(&format!("claude {}", event.argument())),
                Ok((Agent::Claude, event))
            );
        }
        assert_eq!(parse_words("claude stop --future-flag"), Ok((Agent::Claude, HookEvent::Stop)));
    }

    #[test]
    fn each_codex_event_is_read() {
        for event in [
            HookEvent::PostToolUse,
            HookEvent::Stop,
            HookEvent::UserPromptSubmit,
            HookEvent::SessionStart,
        ] {
            assert_eq!(
                parse_words(&format!("codex {}", event.argument())),
                Ok((Agent::Codex, event))
            );
        }
    }

    #[test]
    fn invalid_arguments_are_explained() {
        for (args, expected) in [
            ("", "no agent given"),
            ("claude", "no Claude Code hook given"),
            ("claude Stop", "`Stop` is not a Claude Code hook Archer handles"),
            ("codex", "no Codex hook given"),
            ("codex post-tool-use-failure", "`post-tool-use-failure` is not a Codex hook"),
            ("cursor stop", "Archer has no hooks for cursor yet"),
            ("aider stop", "`aider` is not a valid agent"),
        ] {
            let error = parse_words(args).unwrap_err();
            assert!(error.starts_with(expected), "{args}: {error}");
        }
    }

    #[test]
    fn input_is_read_leniently() {
        let tool_use: ToolUse = serde_json::from_str(
            r#"{"session_id":"s1","cwd":"/src","hook_event_name":"PostToolUse",
                "tool_name":"Edit","tool_input":{"file_path":"a"},"future":1}"#,
        )
        .unwrap();
        let stop: Stop = serde_json::from_str(r#"{"session_id":"s1","cwd":"/src"}"#).unwrap();
        let odd_transcript: Stop =
            serde_json::from_str(r#"{"session_id":"s1","cwd":"/src","transcript_path":7}"#)
                .unwrap();

        assert_eq!(tool_use.tool_name, "Edit");
        assert_eq!(tool_use.tool_input["command"], serde_json::Value::Null);
        assert!(!stop.stop_hook_active);
        assert_eq!(stop.session.transcript_path.as_str(), None);
        assert_eq!(odd_transcript.session.transcript_path.as_str(), None);
    }

    #[test]
    fn input_without_a_session_or_directory_is_refused() {
        assert!(serde_json::from_str::<Stop>(r#"{"cwd":"/src"}"#).is_err());
        assert!(serde_json::from_str::<Stop>(r#"{"session_id":"s1"}"#).is_err());
    }

    fn texts(value: &serde_json::Value) -> Vec<String> {
        let mut texts = Vec::new();
        each_text(value, &mut |text| texts.push(text.to_owned()));
        texts
    }

    #[test]
    fn every_text_of_a_result_is_read_at_any_depth_and_inside_json_text() {
        let encoded = json!({ "output": "[main 3c697c4] Fix" }).to_string();

        assert_eq!(texts(&json!("ok")), ["ok"]);
        assert_eq!(
            texts(&json!({ "stdout": "a", "stderr": "b", "interrupted": false })),
            ["a", "b"]
        );
        assert_eq!(texts(&json!({ "result": [{ "text": "a" }, 7, null] })), ["a"]);
        assert_eq!(texts(&json!(encoded)), [encoded.as_str(), "[main 3c697c4] Fix"]);
        assert_eq!(texts(&json!("\"a\"")), ["\"a\"", "a"]);
        assert!(texts(&json!(7)).is_empty());
        assert!(texts(&json!(null)).is_empty());
    }

    #[test]
    fn a_commit_counts_if_made_while_the_command_ran_give_or_take_5_seconds() {
        let now = Timestamp::from_millis(1_000_000_000);
        let ago = |secs: i64| now.as_millis() - secs * 1000;
        let ran = Duration::from_secs;

        assert!(made_during(ago(0), now, ran(1)));
        assert!(made_during(ago(6), now, ran(1)));
        assert!(!made_during(ago(7), now, ran(1)));
        assert!(made_during(ago(150), now, ran(150)));
        assert!(made_during(ago(605), now, MAX_BASH_DURATION));
        assert!(!made_during(ago(606), now, MAX_BASH_DURATION));
        assert!(made_during(now.as_millis() + 3_000, now, ran(1)), "a clock a little behind");
    }
}
