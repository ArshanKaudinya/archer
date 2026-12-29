use std::collections::HashMap;
use std::time::{Duration, Instant};

const STALE_AFTER: Duration = Duration::from_secs(120);

/// The latest temperature from the probe of each bay.
#[derive(Debug, Default)]
pub struct Sensors {
    readings: HashMap<u8, (f32, Instant)>,
}

impl Sensors {
    pub fn record(&mut self, bay: u8, celsius: f32, now: Instant) {
        self.readings.insert(bay, (celsius, now));
    }

    /// The bay's temperature, or `None` when its probe has been silent for two minutes.
    pub fn celsius(&self, bay: u8, now: Instant) -> Option<f32> {
        let (celsius, at) = self.readings.get(&bay)?;
        (now.duration_since(*at) < STALE_AFTER).then_some(*celsius)
    }
}
