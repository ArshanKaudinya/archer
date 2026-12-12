use std::fs;
use std::io;
use std::path::Path;

use serde::Deserialize;

#[derive(Debug, Deserialize)]
pub struct Limits {
    pub max_upload_bytes: u64,
    pub max_files_per_user: u32,
}

#[derive(Debug)]
pub enum LimitsError {
    Read(io::Error),
    Parse(toml::de::Error),
}

pub fn load(path: &Path) -> Result<Limits, LimitsError> {
    let text = fs::read_to_string(path).map_err(LimitsError::Read)?;
    toml::from_str(&text).map_err(LimitsError::Parse)
}
