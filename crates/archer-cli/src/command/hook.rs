//! `archer hook`: run by an agent's hooks.

use super::not_built;
use crate::output::{Failure, Output};

/// Arguments of `archer hook`.
#[derive(Debug, clap::Args)]
pub(crate) struct Args {}

pub(crate) fn run(_args: Args, _out: &mut Output) -> Result<(), Failure> {
    Err(not_built("hook"))
}
