//! One module per command. Each has an `Args` struct and a `run` function.

pub(crate) mod engine;
pub(crate) mod findings;
pub(crate) mod hook;
pub(crate) mod init;
pub(crate) mod notify;
pub(crate) mod resolve;
pub(crate) mod review;
pub(crate) mod show;
pub(crate) mod snooze;
pub(crate) mod status;
pub(crate) mod uninstall;

use crate::output::{Failure, Message};

/// The error of a command whose task has not landed yet on this branch.
fn not_built(command: &str) -> Failure {
    Box::new(Message(format!("`{command}` is not built yet on this branch")))
}
