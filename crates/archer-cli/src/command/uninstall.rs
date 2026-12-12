//! `archer uninstall`: removes everything `archer init` added.

use super::not_built;
use crate::output::{Failure, Output};

/// Arguments of `archer uninstall`.
#[derive(Debug, clap::Args)]
pub(crate) struct Args {}

pub(crate) fn run(_args: Args, _out: &mut Output) -> Result<(), Failure> {
    Err(not_built("uninstall"))
}
