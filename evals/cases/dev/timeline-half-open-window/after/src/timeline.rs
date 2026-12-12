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

    pub fn between(&self, from_ms: u64, to_ms: u64) -> &[Event] {
        if to_ms <= from_ms {
            return &[];
        }
        let start = self.first_at_or_after(from_ms);
        let end = self.first_at_or_after(to_ms);
        &self.events[start..end]
    }

    fn first_at_or_after(&self, at_ms: u64) -> usize {
        let (mut low, mut high) = (0, self.events.len());
        while low < high {
            let middle = low + (high - low) / 2;
            if self.events[middle].at_ms < at_ms {
                low = middle + 1;
            } else {
                high = middle;
            }
        }
        low
    }
}
