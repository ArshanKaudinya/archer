//! `archer` with no command: runs the review engine and shows what it does.

use super::not_built;
use crate::output::{Failure, Output};

/// Arguments of `archer`.
#[derive(Debug, clap::Args)]
pub(crate) struct Args {}

pub(crate) fn run(_args: Args, _out: &mut Output) -> Result<(), Failure> {
    Err(not_built("archer"))
}
