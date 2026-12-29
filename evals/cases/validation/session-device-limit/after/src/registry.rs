use std::collections::HashMap;
use std::fmt;
use std::sync::{Mutex, MutexGuard, PoisonError};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Session {
    pub user_id: u64,
    pub device: String,
}

/// The user already has as many sessions as the server allows.
#[derive(Debug, PartialEq, Eq)]
pub struct TooManyDevices {
    pub limit: usize,
}

impl fmt::Display for TooManyDevices {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "you can be signed in on at most {} devices", self.limit)
    }
}

impl std::error::Error for TooManyDevices {}

/// Every open session, by its token.
#[derive(Default)]
pub struct Registry {
    sessions: Mutex<HashMap<String, Session>>,
    limit: Option<usize>,
}

impl Registry {
    /// A registry that refuses a user more than `limit` sessions at once.
    pub fn with_limit(limit: usize) -> Self {
        Self { limit: Some(limit), ..Self::default() }
    }

    pub fn open(&self, token: String, session: Session) -> Result<(), TooManyDevices> {
        let mut sessions = self.sessions();
        if let Some(limit) = self.limit {
            if self.count(session.user_id) >= limit {
                return Err(TooManyDevices { limit });
            }
        }
        sessions.insert(token, session);
        Ok(())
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

#[cfg(test)]
mod tests {
    use super::{Registry, Session};

    #[test]
    fn a_session_is_found_until_it_is_closed() {
        let registry = Registry::default();
        let session = Session { user_id: 7, device: "phone".to_owned() };

        assert_eq!(registry.open("t1".to_owned(), session.clone()), Ok(()));
        assert_eq!(registry.find("t1"), Some(session));
        assert!(registry.close("t1"));
        assert_eq!(registry.find("t1"), None);
    }
}
