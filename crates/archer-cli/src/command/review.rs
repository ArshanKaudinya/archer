//! `archer review`: asks the engine to review a commit, a range or your uncommitted changes.

use super::not_built;
use crate::output::{Failure, Output};

/// Arguments of `archer review`.
#[derive(Debug, clap::Args)]
pub(crate) struct Args {}

pub(crate) fn run(_args: Args, _out: &mut Output) -> Result<(), Failure> {
    Err(not_built("review"))
}
