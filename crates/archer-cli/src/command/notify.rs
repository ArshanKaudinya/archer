//! `archer notify`: run by git hooks to record a commit or rewrite. Always exits 0.

use super::not_built;
use crate::output::{Failure, Output};

/// Arguments of `archer notify`.
#[derive(Debug, clap::Args)]
pub(crate) struct Args {}

pub(crate) fn run(_args: Args, _out: &mut Output) -> Result<(), Failure> {
    Err(not_built("notify"))
}
