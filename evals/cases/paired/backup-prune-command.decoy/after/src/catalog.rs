use std::fs;
use std::io;
use std::path::{Path, PathBuf};

/// One dump of the database, named `<unix time>.dump`, or `<unix time>.partial` when the
/// dump stopped before its last table.
#[derive(Debug, Clone)]
pub struct Backup {
    pub path: PathBuf,
    pub taken_at: u64,
    pub bytes: u64,
    pub complete: bool,
}

/// Every backup in `dir`, newest first.
pub fn list(dir: &Path) -> io::Result<Vec<Backup>> {
    let mut backups = Vec::new();
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let path = entry.path();
        let complete = match path.extension().and_then(|extension| extension.to_str()) {
            Some("dump") => true,
            Some("partial") => false,
            _ => continue,
        };
        let stem = path.file_stem().and_then(|stem| stem.to_str());
        let Some(taken_at) = stem.and_then(|stem| stem.parse().ok()) else {
            continue;
        };
        backups.push(Backup { path, taken_at, bytes: entry.metadata()?.len(), complete });
    }
    backups.sort_by_key(|backup| std::cmp::Reverse(backup.taken_at));
    Ok(backups)
}

/// The backup that `dbvault restore` uses.
pub fn latest_restorable(backups: &[Backup]) -> Option<&Backup> {
    backups.iter().find(|backup| backup.complete)
}

/// The backups to delete so that the newest `keep` stay.
pub fn expired(backups: &[Backup], keep: usize) -> &[Backup] {
    &backups[keep.min(backups.len())..]
}
