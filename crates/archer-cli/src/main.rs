//! The `archer` command.

mod command;
mod jsonrpc;
mod output;

use std::io;
use std::process::ExitCode;

use clap::error::ErrorKind;
use clap::{CommandFactory, Parser, Subcommand};

use crate::output::Output;

/// A local code reviewer that runs beside your coding agent.
///
/// Run `archer` with no command to start reviewing.
#[derive(Debug, Parser)]
#[command(name = "archer", version = archer_core::VERSION, about, long_about = None)]
struct Cli {
    /// Print JSON instead of text.
    #[arg(long, global = true)]
    json: bool,

    /// With no command: print what the engine does as lines, instead of the live screen.
    #[arg(long)]
    plain: bool,

    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Review a commit, a range, or your uncommitted changes.
    Review(command::review::Args),
    /// Show what a review would read, without reviewing.
    Context(command::context::Args),
    /// Show whether Archer is running, what is queued and whether the model answers.
    Status(command::status::Args),
    /// List findings in this repository.
    Findings(command::findings::Args),
    /// Show or choose who reviews your commits: a local model, or a hosted one.
    Reviewer(command::reviewer::Args),
    /// List what you asked an agent for, did not get and were not told of.
    Gaps(command::gaps::Args),
    /// Show one finding in full.
    Show(command::show::Args),
    /// Mark a finding as accepted, rejected or fixed.
    Resolve(command::resolve::Args),
    /// Hide a finding for a while.
    Snooze(command::snooze::Args),
    /// Act on this repository's findings from the keyboard.
    Ui,
    /// Write this repository's findings as SARIF, for editors and code scanning.
    Export(command::export::Args),
    /// Set Archer up in this repository.
    Init(command::init::Args),
    /// Remove everything `archer init` added.
    Uninstall(command::uninstall::Args),
    /// Let Archer run this repository's own tools, which run its code, or stop it.
    Trust(command::trust::Args),
    /// Serve this worktree's findings to coding agents over MCP, on stdin and stdout.
    Mcp(command::mcp::Args),
    /// Show this worktree's findings in your editor, as a language server on stdin and stdout.
    Lsp,
    /// Record a git event. Run by the git hooks `archer init` installs.
    #[command(hide = true)]
    Notify(command::notify::Args),
    /// Handle an agent hook. Run by the agent hooks `archer init` installs.
    #[command(hide = true)]
    Hook(command::hook::Args),
}

fn main() -> ExitCode {
    let cli = match Cli::try_parse() {
        Ok(cli) => cli,
        Err(error) => return usage_error(&error, json_asked()),
    };
    let protocol_server = match cli.command {
        Some(Command::Mcp(_)) => Some("mcp"),
        Some(Command::Lsp) => Some("lsp"),
        _ => None,
    };
    if let Some(server) = protocol_server.filter(|_| cli.json) {
        let error = Cli::command().error(
            ErrorKind::ArgumentConflict,
            format!("`archer {server}` speaks JSON-RPC on stdout already, so it takes no --json"),
        );
        // Its stdout belongs to the protocol, so the refusal of --json is not JSON either.
        return usage_error(&error, false);
    }
    if cli.plain && cli.command.is_some() {
        let error = Cli::command().error(
            ErrorKind::ArgumentConflict,
            "--plain is for `archer` with no command, whose live screen it replaces with lines",
        );
        return usage_error(&error, cli.json);
    }
    let mut out = Output::new(cli.json);
    let result = match cli.command {
        None => match command::engine::run(&mut out, cli.plain) {
            Ok(status) => return status,
            Err(error) => Err(error),
        },
        Some(Command::Review(args)) => command::review::run(args, &mut out),
        Some(Command::Context(args)) => command::context::run(args, &mut out),
        Some(Command::Status(args)) => command::status::run(&args, &mut out),
        Some(Command::Findings(args)) => command::findings::run(args, &mut out),
        Some(Command::Reviewer(args)) => command::reviewer::run(&args, &mut out),
        Some(Command::Gaps(args)) => command::gaps::run(&args, &mut out),
        Some(Command::Show(args)) => command::show::run(args, &mut out),
        Some(Command::Resolve(args)) => command::resolve::run(args, &mut out),
        Some(Command::Snooze(args)) => command::snooze::run(args, &mut out),
        Some(Command::Ui) => match command::ui::run(&mut out) {
            Ok(status) => return status,
            Err(error) => Err(error),
        },
        Some(Command::Export(args)) => command::export::run(args, &mut out),
        Some(Command::Init(args)) => command::init::run(args, &mut out),
        Some(Command::Uninstall(args)) => command::uninstall::run(args, &mut out),
        Some(Command::Trust(args)) => command::trust::run(args, &mut out),
        Some(Command::Mcp(args)) => command::mcp::run(args, &mut out),
        Some(Command::Lsp) => command::lsp::run(&mut out),
        Some(Command::Notify(args)) => command::notify::run(args, &mut out),
        // A hook reports through its exit status and never fails.
        Some(Command::Hook(args)) => return command::hook::run(args, &mut out),
    };
    drop(out);

    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) if is_closed_pipe(error.as_ref()) => ExitCode::SUCCESS,
        Err(error) => {
            output::report(error.as_ref(), cli.json);
            ExitCode::FAILURE
        }
    }
}

/// Whether `--json` is among the arguments before any `--`, for a command line clap could not
/// parse.
fn json_asked() -> bool {
    std::env::args_os().skip(1).take_while(|arg| arg != "--").any(|arg| arg == "--json")
}

/// Prints clap's `error` and returns its exit status: help and the version as clap prints
/// them, and a usage error with `json` as Archer's JSON error: clap's first line is its
/// message, and each line after it but before the usage, such as a missing argument's name
/// or a tip, a cause.
fn usage_error(error: &clap::Error, json: bool) -> ExitCode {
    let status = ExitCode::from(u8::try_from(error.exit_code()).unwrap_or(2));
    if !json || !error.use_stderr() {
        let _ = error.print();
        return status;
    }
    let rendered = error.render().to_string();
    let mut lines = rendered
        .lines()
        .map(str::trim)
        .take_while(|line| !line.starts_with("Usage:") && !line.starts_with("For more information"))
        .filter(|line| !line.is_empty());
    let message = lines.next().unwrap_or_default().trim_start_matches("error: ");
    let causes: Vec<String> = lines.map(str::to_owned).collect();
    output::report_json(message, &causes);
    status
}

/// Whether the reader of our output went away, as with `archer findings | head`.
fn is_closed_pipe(error: &(dyn std::error::Error + 'static)) -> bool {
    error.downcast_ref::<io::Error>().is_some_and(|error| error.kind() == io::ErrorKind::BrokenPipe)
}

#[cfg(test)]
mod tests {
    use clap::CommandFactory;

    use super::Cli;

    #[test]
    fn cli_definition_is_valid() {
        Cli::command().debug_assert();
    }
}
