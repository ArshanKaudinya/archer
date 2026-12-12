use std::fs;
use std::path::Path;

use serde::Deserialize;

#[derive(Debug, Deserialize)]
pub struct Limits {
    pub max_upload_bytes: u64,
    pub max_files_per_user: u32,
}

impl Default for Limits {
    fn default() -> Self {
        Limits { max_upload_bytes: 10 * 1024 * 1024, max_files_per_user: 100 }
    }
}

pub fn load(path: &Path) -> Limits {
    match fs::read_to_string(path) {
        Ok(text) => toml::from_str(&text).unwrap_or_default(),
        Err(_) => Limits::default(),
    }
}
