mod catalog;

use std::env;
use std::error::Error;
use std::fs;
use std::io::ErrorKind;
use std::path::Path;

fn main() -> Result<(), Box<dyn Error>> {
    let args: Vec<String> = env::args().skip(1).collect();
    match args.iter().map(String::as_str).collect::<Vec<_>>()[..] {
        ["latest", dir] => {
            let backups = catalog::list(Path::new(dir))?;
            match catalog::latest_restorable(&backups) {
                Some(backup) => println!("{} {}", backup.bytes, backup.path.display()),
                None => return Err("no backup can be restored".into()),
            }
        }
        ["prune", dir, keep] => prune(Path::new(dir), keep.parse()?)?,
        _ => return Err("usage: dbvault latest <dir> | dbvault prune <dir> <keep>".into()),
    }
    Ok(())
}

fn prune(dir: &Path, keep: usize) -> Result<(), Box<dyn Error>> {
    if keep == 0 {
        return Err("keep at least one backup".into());
    }
    let backups = catalog::list(dir)?;
    let mut deleted = 0;
    let mut freed = 0;
    for backup in catalog::expired(&backups, keep) {
        match fs::remove_file(&backup.path) {
            Ok(()) => {
                deleted += 1;
                freed += backup.bytes;
            }
            Err(error) if error.kind() != ErrorKind::NotFound => return Err(error.into()),
            Err(_) => {}
        }
    }
    println!("deleted {deleted} backups, freed {freed} bytes");
    Ok(())
}
