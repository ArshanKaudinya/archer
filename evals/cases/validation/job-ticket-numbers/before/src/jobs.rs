use std::sync::{Mutex, PoisonError};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Job {
    pub ticket: u64,
    pub document: String,
}

#[derive(Default)]
struct State {
    last_ticket: u64,
    waiting: Vec<Job>,
}

#[derive(Default)]
pub struct Jobs {
    state: Mutex<State>,
}

impl Jobs {
    /// Queues `document` and returns its ticket.
    pub fn submit(&self, document: String) -> u64 {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        state.last_ticket += 1;
        let ticket = state.last_ticket;
        state.waiting.push(Job { ticket, document });
        ticket
    }

    /// Takes every waiting job.
    pub fn take(&self) -> Vec<Job> {
        std::mem::take(&mut self.state.lock().unwrap_or_else(PoisonError::into_inner).waiting)
    }
}
