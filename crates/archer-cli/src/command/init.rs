//! `archer init`: sets Archer up in this repository.

use super::not_built;
use crate::output::{Failure, Output};

/// Arguments of `archer init`.
#[derive(Debug, clap::Args)]
pub(crate) struct Args {}

pub(crate) fn run(_args: Args, _out: &mut Output) -> Result<(), Failure> {
    Err(not_built("init"))
}
