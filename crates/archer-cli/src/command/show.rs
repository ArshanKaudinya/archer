//! `archer show`: one finding in full.

use super::not_built;
use crate::output::{Failure, Output};

/// Arguments of `archer show`.
#[derive(Debug, clap::Args)]
pub(crate) struct Args {}

pub(crate) fn run(_args: Args, _out: &mut Output) -> Result<(), Failure> {
    Err(not_built("show"))
}
