/// The settings of one bay, as the grower enters them on the panel.
#[derive(Debug, Clone)]
pub struct BaySettings {
    /// Degrees Celsius to keep the bay above.
    pub min_celsius: f32,
    /// Degrees Celsius at which the roof vents open.
    pub vent_celsius: f32,
    /// Seconds the gas burner must cool down before it may light again.
    pub burner_rest: u64,
}
