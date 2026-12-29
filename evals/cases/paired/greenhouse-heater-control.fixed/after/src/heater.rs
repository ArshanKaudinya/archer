use std::time::{Duration, Instant};

use crate::sensors::Sensors;
use crate::settings::BaySettings;

/// Degrees above the minimum at which the burner goes out, so that it does not flicker.
const MARGIN_CELSIUS: f32 = 1.5;

/// The gas burner of one bay.
#[derive(Debug)]
pub struct Heater {
    bay: u8,
    lit: bool,
    went_out: Option<Instant>,
}

impl Heater {
    pub fn new(bay: u8) -> Self {
        Self { bay, lit: false, went_out: None }
    }

    /// Lights the burner or puts it out as the bay needs, and returns whether it is lit.
    /// A bay whose probe is silent is not heated.
    pub fn update(&mut self, settings: &BaySettings, sensors: &Sensors, now: Instant) -> bool {
        let Some(celsius) = sensors.celsius(self.bay, now) else {
            if self.lit {
                self.lit = false;
                self.went_out = Some(now);
            }
            return false;
        };
        if self.lit && celsius >= settings.min_celsius + MARGIN_CELSIUS {
            self.lit = false;
            self.went_out = Some(now);
        } else if !self.lit && celsius < settings.min_celsius && self.has_cooled(settings, now) {
            self.lit = true;
        }
        self.lit
    }

    fn has_cooled(&self, settings: &BaySettings, now: Instant) -> bool {
        let rest = Duration::from_millis(settings.burner_rest);
        self.went_out.map_or(true, |went_out| now.duration_since(went_out) >= rest)
    }
}
