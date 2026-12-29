use std::time::Instant;

use crate::sensors::Sensors;
use crate::settings::BaySettings;

/// Degrees above the minimum at which the burner goes out, so that it does not flicker.
const MARGIN_CELSIUS: f32 = 1.5;

/// The gas burner of one bay.
#[derive(Debug)]
pub struct Heater {
    bay: u8,
    lit: bool,
}

impl Heater {
    pub fn new(bay: u8) -> Self {
        Self { bay, lit: false }
    }

    /// Lights the burner or puts it out as the bay needs, and returns whether it is lit.
    /// A bay whose probe is silent is not heated.
    pub fn update(&mut self, settings: &BaySettings, sensors: &Sensors, now: Instant) -> bool {
        let Some(celsius) = sensors.celsius(self.bay, now) else {
            self.lit = false;
            return false;
        };
        if self.lit && celsius >= settings.min_celsius + MARGIN_CELSIUS {
            self.lit = false;
        } else if !self.lit && celsius < settings.min_celsius {
            self.lit = true;
        }
        self.lit
    }
}
