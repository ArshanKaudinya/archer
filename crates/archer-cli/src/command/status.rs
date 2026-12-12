//! `archer status`: whether the engine runs, what is queued, and the model's state.

use super::not_built;
use crate::output::{Failure, Output};

/// Arguments of `archer status`.
#[derive(Debug, clap::Args)]
pub(crate) struct Args {}

pub(crate) fn run(_args: Args, _out: &mut Output) -> Result<(), Failure> {
    Err(not_built("status"))
}
