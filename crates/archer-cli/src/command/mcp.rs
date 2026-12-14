//! `archer mcp`: a Model Context Protocol server on stdin and stdout, through which any MCP
//! client can pull this repository's findings, ask for reviews and search its notes, and the
//! agent it serves can resolve findings and add notes.

mod protocol;
mod tools;

use std::io;

use archer_core::agent::Agent;
use archer_core::paths::Paths;

use self::tools::{Workspace, Worktree};
use super::current_repo;
use super::resolve::agent_parser;
use crate::output::{Failure, Output};

/// Arguments of `archer mcp`.
#[derive(Debug, Clone, Copy, clap::Args)]
pub(crate) struct Args {
    /// The coding agent this server serves. With it, the agent can resolve findings and add
    /// notes, and its verdicts count as that agent's.
    #[arg(long, value_name = "AGENT", value_parser = agent_parser())]
    agent: Option<Agent>,
}

pub(crate) fn run(args: Args, out: &mut Output) -> Result<(), Failure> {
    let workspace = Workspace {
        worktree: current_repo()?.map(|repo| Worktree {
            root: repo.worktree().to_path_buf(),
            git_dir: repo.common_dir().to_path_buf(),
        }),
        database: Paths::from_env()?.database(),
        agent: args.agent,
    };
    Ok(protocol::serve(io::stdin().lock(), out.protocol_stream(), &workspace)?)
}
