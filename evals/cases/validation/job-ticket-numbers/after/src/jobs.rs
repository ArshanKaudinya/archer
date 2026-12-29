use std::sync::{Arc, Mutex, PoisonError};

use crate::Tickets;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Job {
    pub ticket: u64,
    pub document: String,
}

/// The jobs waiting for one printer, in the order they were queued.
#[derive(Default)]
pub struct Jobs {
    tickets: Arc<Tickets>,
    waiting: Mutex<Vec<Job>>,
}

impl Jobs {
    /// A queue that numbers its jobs from `tickets`, which other queues may use as well.
    pub fn with_tickets(tickets: Arc<Tickets>) -> Self {
        Self { tickets, waiting: Mutex::default() }
    }

    /// Queues `document` and returns its ticket.
    pub fn submit(&self, document: String) -> u64 {
        let mut waiting = self.waiting.lock().unwrap_or_else(PoisonError::into_inner);
        let ticket = self.tickets.next();
        waiting.push(Job { ticket, document });
        ticket
    }

    /// Takes every waiting job.
    pub fn take(&self) -> Vec<Job> {
        std::mem::take(&mut *self.waiting.lock().unwrap_or_else(PoisonError::into_inner))
    }
}
