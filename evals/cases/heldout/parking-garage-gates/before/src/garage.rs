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

    /// Lets a car in if a space is free.
    pub fn enter(&self) -> Entry {
        let mut free = self.lock();
        if *free == 0 {
            return Entry::Full;
        }
        *free -= 1;
        Entry::Admitted
    }

    pub fn leave(&self) {
        *self.lock() += 1;
    }

    fn lock(&self) -> MutexGuard<'_, u32> {
        self.free.lock().unwrap_or_else(PoisonError::into_inner)
    }
}
