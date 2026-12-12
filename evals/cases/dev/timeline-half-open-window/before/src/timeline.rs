#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Event {
    pub at_ms: u64,
    pub name: String,
}

/// Events sorted by time, oldest first.
pub struct Timeline {
    events: Vec<Event>,
}

impl Timeline {
    pub fn new(mut events: Vec<Event>) -> Self {
        events.sort_by_key(|event| event.at_ms);
        Timeline { events }
    }

    pub fn all(&self) -> &[Event] {
        &self.events
    }
}
