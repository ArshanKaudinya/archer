//! `archer resolve`: marks a finding accepted, rejected or fixed.

use super::not_built;
use crate::output::{Failure, Output};

/// Arguments of `archer resolve`.
#[derive(Debug, clap::Args)]
pub(crate) struct Args {}

pub(crate) fn run(_args: Args, _out: &mut Output) -> Result<(), Failure> {
    Err(not_built("resolve"))
}
