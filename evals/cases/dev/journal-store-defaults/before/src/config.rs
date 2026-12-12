/// How the journal stores entries.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoreConfig {
    /// Pages of recent entries kept in memory.
    pub cache_pages: usize,
    /// Whether each commit waits for the entry to reach the disk.
    pub sync_on_commit: bool,
    /// The size at which the journal starts a new segment file.
    pub segment_bytes: u64,
}

impl Default for StoreConfig {
    fn default() -> Self {
        StoreConfig {
            cache_pages: 1024,
            sync_on_commit: true,
            segment_bytes: 16 << 20,
        }
    }
}
