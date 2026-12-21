use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

/// One snapshot: a directory in the store, as old as its last change.
pub struct Snapshot {
    pub name: String,
    pub path: PathBuf,
    pub taken_at: SystemTime,
}

/// Every snapshot under `root`, oldest first.
pub fn snapshots(root: &Path) -> io::Result<Vec<Snapshot>> {
    let mut found = Vec::new();
    for entry in fs::read_dir(root)? {
        let entry = entry?;
        let metadata = entry.metadata()?;
        if metadata.is_dir() {
            found.push(Snapshot {
                name: entry.file_name().to_string_lossy().into_owned(),
                path: entry.path(),
                taken_at: metadata.modified()?,
            });
        }
    }
    found.sort_by_key(|snapshot| snapshot.taken_at);
    Ok(found)
}
