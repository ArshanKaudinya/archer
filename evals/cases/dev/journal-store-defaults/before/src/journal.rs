use std::fs::File;
use std::io::{self, Write};

use crate::config::StoreConfig;

pub struct Journal {
    file: File,
    config: StoreConfig,
}

impl Journal {
    pub fn new(file: File, config: StoreConfig) -> Self {
        Journal { file, config }
    }

    /// Appends one entry and returns once it is committed.
    pub fn commit(&mut self, entry: &[u8]) -> io::Result<()> {
        self.file.write_all(&(entry.len() as u32).to_le_bytes())?;
        self.file.write_all(entry)?;
        if self.config.sync_on_commit {
            self.file.sync_data()?;
        }
        Ok(())
    }
}
