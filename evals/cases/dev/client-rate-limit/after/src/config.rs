use serde::Deserialize;

#[derive(Debug, Deserialize)]
pub struct Config {
    pub listen: String,
    pub upstream: String,
    /// Requests each client may make per second, on average.
    #[serde(default = "default_rate_per_second")]
    pub rate_per_second: u32,
    /// Requests a client may make at once after being idle.
    #[serde(default = "default_burst")]
    pub burst: u32,
}

fn default_rate_per_second() -> u32 {
    10
}

fn default_burst() -> u32 {
    20
}
