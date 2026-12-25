//! Core library for Archer, a local code reviewer that runs beside your coding agent.
//!
//! It holds everything that is not user interface: the engine that takes events from git,
//! agents and the CLI, the job queue, the review of a diff by a model, the findings
//! store, delivery to agents, and what `archer init` installs. The `archer` binary in
//! `archer-cli` is a thin layer over it.
//!
//! `docs/architecture.md` describes the design, says which parts of it are built, and lists
//! these modules.

// The test harness lists every test in one array, which passes the limit at 2048 tests.
#![cfg_attr(test, allow(clippy::large_stack_arrays))]

pub mod actionable;
pub mod agent;
mod checkout;
pub mod closed_set;
pub mod config;
pub mod context;
pub mod deliver;
mod diff;
pub mod engine;
pub mod escape;
pub mod event;
pub mod finding;
pub mod git;
mod glob;
mod hosted;
mod index;
pub mod install;
pub mod ipc;
pub mod model;
pub mod number;
pub mod paths;
mod process;
pub mod queue;
pub mod request_check;
mod review;
pub mod store;
pub mod time;
mod transcript;
mod truncate;
pub mod trust;

/// The version of Archer this crate was built as.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");
