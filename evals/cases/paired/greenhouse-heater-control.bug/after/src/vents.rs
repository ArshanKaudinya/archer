use std::time::Instant;

use crate::sensors::Sensors;
use crate::settings::BaySettings;

/// Whether the vents of `bay` should be open, or `None` to leave them as they are.
pub fn should_open(
    bay: u8,
    settings: &BaySettings,
    sensors: &Sensors,
    now: Instant,
) -> Option<bool> {
    let celsius = sensors.celsius(bay, now)?;
    Some(celsius >= settings.vent_celsius)
}
