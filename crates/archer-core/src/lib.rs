//! Core library for Archer, a local code reviewer that runs beside your coding agent.
//!
//! This crate will hold everything that is not user interface:
//!
//! - the job queue and its triggers,
//! - the context engine (diffs, symbols, callers, notes, project rules),
//! - the review engine (triage, specialist passes, refutation),
//! - the findings store and the learning loop.
//!
//! None of that exists yet. See `docs/architecture.md` for the design and the
//! milestone order.

pub mod agent;
pub mod config;
pub mod diff;
pub mod engine;
#[cfg_attr(not(test), expect(dead_code, reason = "its callers move to it in the next commit"))]
mod escape;
pub mod event;
pub mod finding;
pub mod git;
pub mod ipc;
pub mod model;
pub mod paths;
pub mod queue;
pub mod review;
pub mod store;
pub mod time;

/// The version of Archer this crate was built as.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

#[cfg(test)]
mod tests {
    use super::VERSION;

    #[test]
    fn version_is_set() {
        assert!(!VERSION.is_empty());
    }
}
