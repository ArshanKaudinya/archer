use std::collections::HashMap;
use std::sync::{Mutex, MutexGuard, PoisonError};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Session {
    pub user_id: u64,
    pub device: String,
}

/// Every open session, by its token.
#[derive(Default)]
pub struct Registry {
    sessions: Mutex<HashMap<String, Session>>,
}

impl Registry {
    pub fn open(&self, token: String, session: Session) {
        self.sessions().insert(token, session);
    }

    pub fn close(&self, token: &str) -> bool {
        self.sessions().remove(token).is_some()
    }

    pub fn find(&self, token: &str) -> Option<Session> {
        self.sessions().get(token).cloned()
    }

    /// How many sessions the user has open.
    pub fn count(&self, user_id: u64) -> usize {
        self.sessions().values().filter(|session| session.user_id == user_id).count()
    }

    fn sessions(&self) -> MutexGuard<'_, HashMap<String, Session>> {
        self.sessions.lock().unwrap_or_else(PoisonError::into_inner)
    }
}
