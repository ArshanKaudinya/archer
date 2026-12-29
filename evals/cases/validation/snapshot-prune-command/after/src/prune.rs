use std::fs;
use std::path::Path;
use std::time::{Duration, SystemTime};

use crate::store;

const DAY: u64 = 24 * 60 * 60;

#[derive(Debug, PartialEq)]
pub struct Options {
    keep: Duration,
    dry_run: bool,
}

/// Reads `--keep-days <n>`, which is required, and `--dry-run`.
pub fn parse(args: &[String]) -> Result<Options, String> {
    let mut keep = None;
    let mut dry_run = false;
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--keep-days" => {
                let days = args.next().ok_or("--keep-days needs a number")?;
                let days: u32 =
                    days.parse().map_err(|_| format!("--keep-days {days} is not a number"))?;
                keep = Some(Duration::from_secs(u64::from(days) * DAY));
            }
            "--dry-run" => dry_run = true,
            other => return Err(format!("prune does not know {other}")),
        }
    }
    let keep = keep.ok_or("prune needs --keep-days")?;
    Ok(Options { keep, dry_run })
}

/// Removes the snapshots older than `options.keep`.
pub fn prune(root: &Path, options: &Options, now: SystemTime) -> Result<(), String> {
    for snapshot in store::snapshots(root).map_err(|error| error.to_string())? {
        let age = now.duration_since(snapshot.taken_at).unwrap_or(Duration::ZERO);
        if age <= options.keep {
            continue;
        }
        if options.dry_run {
            println!("would delete {}", snapshot.name);
        } else {
            fs::remove_dir_all(&snapshot.path)
                .map_err(|error| format!("cannot delete {}: {error}", snapshot.name))?;
            println!("deleted {}", snapshot.name);
        }
    }
    Ok(())
}
