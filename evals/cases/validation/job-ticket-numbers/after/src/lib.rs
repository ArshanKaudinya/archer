//! A print queue fed by several threads.

mod jobs;
mod ticket;

pub use jobs::{Job, Jobs};
pub use ticket::Tickets;
