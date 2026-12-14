//! `archer mcp`: a Model Context Protocol server on stdin and stdout, through which any MCP
//! client can pull this repository's findings.

mod protocol;
mod tools;

use std::io;

use archer_core::paths::Paths;

use self::tools::{Workspace, Worktree};
use super::current_repo;
use crate::output::{Failure, Output};

/// Arguments of `archer mcp`.
#[derive(Debug, clap::Args)]
pub(crate) struct Args {}

pub(crate) fn run(_args: Args, out: &mut Output) -> Result<(), Failure> {
    let workspace = Workspace {
        worktree: current_repo()?.map(|repo| Worktree {
            root: repo.worktree().to_path_buf(),
            git_dir: repo.common_dir().to_path_buf(),
        }),
        database: Paths::from_env()?.database(),
    };
    Ok(protocol::serve(io::stdin().lock(), out.protocol_stream(), &workspace)?)
}
