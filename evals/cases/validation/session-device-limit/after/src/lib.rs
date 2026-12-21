//! The signed-in sessions of a server, shared by its worker threads.

mod registry;

pub use registry::{Registry, Session, TooManyDevices};
