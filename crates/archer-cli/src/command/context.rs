//! `archer context`: shows what a review of a commit, a range or your uncommitted changes
//! would read, without reviewing it.

use std::env;
use std::io::{self, Write};
use std::path::PathBuf;
use std::sync::mpsc::{self, RecvTimeoutError};
use std::thread;
use std::time::Duration;

use archer_core::config::Config;
use archer_core::context::notes::NoteEmbedder;
use archer_core::context::{self, Context, NumberedItem, RatioSource, Request, Step};
use archer_core::escape;
use archer_core::event::ReviewTarget;
use archer_core::model;
use archer_core::number::grouped;
use archer_core::paths::Paths;
use archer_core::queue::Target;
use archer_core::store::Store;
use archer_core::time::Timestamp;
use serde_json::json;

use super::required_repo;
use super::review::{describe, nothing_to_review, resolve};
use crate::output::{Envelope, Failure, Output};

/// How long a step runs before stderr says what Archer is doing.
const SLOW: Duration = Duration::from_secs(1);

/// Arguments of `archer context`.
#[derive(Debug, clap::Args)]
pub(crate) struct Args {
    /// A commit, or a range `<base>..<head>`. Leave it out for your uncommitted changes.
    target: Option<String>,
    /// Print every item in full.
    #[arg(long, conflicts_with = "prompt")]
    full: bool,
    /// Print exactly the messages the model would receive in each call.
    #[arg(long)]
    prompt: bool,
}

/// The version of the Context JSON.
const CONTEXT_VERSION: u32 = 2;

/// The version of what `--prompt --json` prints: the messages of each call.
const PROMPTS_VERSION: u32 = 3;

pub(crate) fn run(args: Args, out: &mut Output) -> Result<(), Failure> {
    let paths = Paths::from_env()?;
    let repo = required_repo()?;
    let shown = match args.target {
        Some(target) => resolve(&repo, &target)?,
        None => ReviewTarget::Worktree,
    };
    let target = match &shown {
        ReviewTarget::Commit(id) => Target::Commit(id.clone()),
        ReviewTarget::Range { base, head } => {
            Target::Range { base: base.clone(), head: head.clone() }
        }
        ReviewTarget::Worktree => {
            let Some(snapshot) = repo.uncommitted_changes()? else {
                if out.is_json() {
                    out.json(&nothing_to_review())?;
                } else {
                    out.line("Nothing to review: no uncommitted changes.")?;
                }
                return Ok(());
            };
            Target::Snapshot(snapshot)
        }
    };

    let loaded = Config::load_for_change(&paths, &repo, &target)?;
    out.config_warnings(&loaded.warnings);
    let config = &loaded.config;
    paths.create_data_dir()?;
    let mut store = Store::open(&paths.database())?;
    let model = &config.model;
    let embedder =
        || NoteEmbedder::connect(&model.url, config.notes.embed_model.as_deref(), model.timeout);
    let search_path = env::var_os("PATH").unwrap_or_default();
    let reviewer =
        model::connect(&config.model, &search_path, &repo.own_folders(), paths.cache_dir());
    let home_instructions = home_instructions();
    let request = Request {
        repo: &repo,
        target: &target,
        transcript: None,
        config,
        config_warnings: &loaded.warnings,
        reviewer: reviewer.as_ref().map(AsRef::as_ref),
        embedder: &embedder,
        search_path: &search_path,
        cache_dir: paths.cache_dir(),
        home_instructions: home_instructions.as_deref(),
        now: Timestamp::now(),
        planned_ratio: None,
    };
    let context = with_progress(|progress| context::assemble(&mut store, &request, progress))?;

    if out.is_json() {
        if args.prompt {
            let calls: Vec<_> = context
                .calls
                .iter()
                .map(|call| {
                    let messages = context.messages(call);
                    let tasks: Vec<_> = messages
                        .tasks()
                        .iter()
                        .map(|task| {
                            json!({
                                "stage": task.stage(),
                                "kind": task.kind(),
                                "pass": task.pass(),
                                "text": task.text(),
                            })
                        })
                        .collect();
                    json!({ "system": messages.system, "user_start": messages.user_start, "tasks": tasks })
                })
                .collect();
            out.json(&Envelope::new(PROMPTS_VERSION, json!({ "calls": calls })))?;
        } else {
            out.json(&Envelope::new(CONTEXT_VERSION, &context))?;
        }
    } else if args.prompt {
        print_prompts(out, &context)?;
    } else {
        print_summary(out, &describe(&shown), &context)?;
        if args.full {
            print_items(out, &context.items)?;
        }
    }
    Ok(())
}

/// The user's own `~/.claude/CLAUDE.md`, which coding agents read too.
pub(super) fn home_instructions() -> Option<PathBuf> {
    env::var_os("HOME")
        .map(PathBuf::from)
        .filter(|home| home.is_absolute())
        .map(|home| home.join(".claude/CLAUDE.md"))
}

/// Runs `assemble`, saying on stderr what any step that takes more than [`SLOW`] is doing.
fn with_progress<T>(assemble: impl FnOnce(&mut dyn FnMut(Step)) -> T) -> T {
    let (sender, receiver) = mpsc::channel::<Step>();
    let reporter = thread::spawn(move || {
        let mut current = receiver.recv().ok();
        while let Some(step) = current {
            current = match receiver.recv_timeout(SLOW) {
                Ok(next) => Some(next),
                Err(RecvTimeoutError::Timeout) => {
                    let _ = writeln!(io::stderr().lock(), "{}", doing(step));
                    receiver.recv().ok()
                }
                Err(RecvTimeoutError::Disconnected) => None,
            };
        }
    });
    let result = assemble(&mut |step| {
        let _ = sender.send(step);
    });
    drop(sender);
    // The reporter only prints; if it panicked, there is nothing left to report.
    let _ = reporter.join();
    result
}

fn doing(step: Step) -> &'static str {
    match step {
        Step::Diff => "Reading the change…",
        Step::Intent => "Reading what the change is for…",
        Step::Notes => "Reading the notes…",
        Step::PastFindings => "Reading past findings…",
        Step::Index => "Indexing the code…",
        Step::Code => "Finding changed symbols, their callers and definitions…",
        Step::Tests => "Finding the tests that cover the change…",
        Step::LineHistory => "Reading the history of the changed lines…",
        Step::Rules => "Reading the rules in instruction files, which may ask the model…",
        Step::Analyzers => "Running analyzers…",
        Step::NoteSearch => "Searching the notes by meaning…",
        Step::Packing => "Fitting the context into the model's window…",
    }
}

fn print_summary(out: &mut Output, described: &str, context: &Context) -> io::Result<()> {
    let budget = &context.budget;
    let ratio = match budget.ratio_source {
        RatioSource::Default => "the default until measured",
        RatioSource::Measured => "measured",
        RatioSource::Planned => "as the job first planned",
    };
    // The debug form of a float is the one JSON shows: `3.0`, `3.142`.
    out.line(format_args!(
        "Context of {described} for {}: a {}-token window, {} of them kept for the answer, at \
         {:?} bytes per token ({ratio}).",
        escape::for_display(&context.model),
        grouped(u64::from(budget.context_tokens)),
        grouped(u64::from(budget.answer_tokens)),
        budget.shown_bytes_per_token(),
    ))?;
    if context.calls.is_empty() {
        out.line("")?;
        out.line("No model call: nothing in the change is reviewed.")?;
    }
    let count = context.calls.len();
    for (index, call) in context.calls.iter().enumerate() {
        out.line("")?;
        out.line(format_args!(
            "Call {} of {count}: {} of {} tokens",
            index + 1,
            grouped(call.tokens),
            grouped(u64::from(budget.context_tokens))
        ))?;
        for id in &call.items {
            if let Some(item) = item(context, *id) {
                out.line(format_args!("  {}", item_line(item)))?;
            }
        }
        if !call.dropped.is_empty() {
            out.line("  Left out, for lack of room:")?;
            for dropped in &call.dropped {
                if let Some(item) = item(context, dropped.item) {
                    out.line(format_args!("  {}", item_line(item)))?;
                }
            }
        }
    }
    if !context.skipped_files.is_empty() {
        out.line("")?;
        out.line("Never reviewed:")?;
        for skipped in &context.skipped_files {
            out.line(format_args!(
                "  {} ({})",
                escape::for_display(&skipped.path),
                skipped.reason_name()
            ))?;
        }
    }
    if !context.unavailable.is_empty() {
        out.line("")?;
        out.line("Unavailable:")?;
        for missing in &context.unavailable {
            out.line(format_args!(
                "  {}: {}",
                missing.source.name(),
                escape::for_display(&missing.detail)
            ))?;
        }
    }
    if !context.left_out.is_empty() {
        out.line("")?;
        out.line("Left out to stay within limits:")?;
        for left in &context.left_out {
            out.line(format_args!(
                "  {}: {}",
                left.source.name(),
                escape::for_display(&left.detail)
            ))?;
        }
    }
    Ok(())
}

fn item(context: &Context, id: usize) -> Option<&NumberedItem> {
    context.items.get(id.checked_sub(1)?)
}

/// `#3  notes            Note .archer/notes/refunds.md  (52 tokens)`, the title escaped.
fn item_line(numbered: &NumberedItem) -> String {
    let item = &numbered.item;
    format!(
        "{:<4} {:<16} {}  ({} tokens)",
        format!("#{}", numbered.id),
        item.source().name(),
        escape::for_display(item.title()),
        grouped(numbered.tokens)
    )
}

fn print_items(out: &mut Output, items: &[NumberedItem]) -> io::Result<()> {
    for numbered in items {
        out.line("")?;
        out.line(item_line(numbered))?;
        for line in numbered.item.text().lines() {
            out.line(format_args!("    {}", escape::for_display(line)))?;
        }
    }
    Ok(())
}

fn print_prompts(out: &mut Output, context: &Context) -> io::Result<()> {
    if context.calls.is_empty() {
        return out.line("No model call: nothing in the change is reviewed.");
    }
    let count = context.calls.len();
    for (index, call) in context.calls.iter().enumerate() {
        let messages = context.messages(call);
        if index > 0 {
            out.line("")?;
        }
        out.line(format_args!("Call {} of {count}", index + 1))?;
        print_message(out, "system", messages.system)?;
        print_message(out, "user, every prompt", &messages.user_start)?;
        for task in messages.tasks() {
            let role = match task.kind() {
                Some(kind) => format!("user ends, {} of {kind}", task.stage()),
                None => format!("user ends, {} of a claim", task.stage()),
            };
            print_message(out, &role, task.text())?;
        }
    }
    Ok(())
}

/// One message, each line escaped, so a tab reads `\t`.
fn print_message(out: &mut Output, role: &str, text: &str) -> io::Result<()> {
    out.line(format_args!("--- {role}"))?;
    for line in text.lines() {
        out.line(escape::for_display(line))?;
    }
    Ok(())
}
