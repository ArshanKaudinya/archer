use std::sync::{Mutex, MutexGuard, PoisonError};

/// Counts the free spaces; shared by every entry and exit gate.
pub struct Garage {
    free: Mutex<u32>,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Entry {
    Admitted,
    Full,
}

impl Garage {
    pub fn new(spaces: u32) -> Self {
        Self {
            free: Mutex::new(spaces),
        }
    }

    /// The number shown on the display at the entrance.
    pub fn free_spaces(&self) -> u32 {
        *self.lock()
    }

    /// Lets a car in if a space is free.
    pub fn enter(&self) -> Entry {
        if self.free_spaces() == 0 {
            return Entry::Full;
        }
        *self.lock() -= 1;
        Entry::Admitted
    }

    pub fn leave(&self) {
        *self.lock() += 1;
    }

    fn lock(&self) -> MutexGuard<'_, u32> {
        self.free.lock().unwrap_or_else(PoisonError::into_inner)
    }
}
