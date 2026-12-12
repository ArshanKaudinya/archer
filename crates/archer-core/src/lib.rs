//! Core library for Archer, a local code reviewer that runs beside your coding agent.
//!
//! It holds everything that is not user interface: the engine that takes events from git,
//! agents and the CLI, the job queue, the review of a diff by a local model, the findings
//! store, delivery to agents, and what `archer init` installs. The `archer` binary in
//! `archer-cli` is a thin layer over it.
//!
//! `docs/architecture.md` describes the design, says which parts of it are built, and lists
//! these modules.

pub mod agent;
pub mod config;
pub mod context;
pub mod deliver;
pub mod diff;
pub mod engine;
pub mod escape;
pub mod event;
pub mod finding;
pub mod git;
pub mod glob;
pub mod index;
pub mod install;
pub mod ipc;
pub mod model;
pub mod number;
pub mod paths;
mod process;
pub mod queue;
pub mod review;
pub mod store;
pub mod time;
pub mod trust;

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
