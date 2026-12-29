mod catalog;

use std::env;
use std::error::Error;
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
        _ => return Err("usage: dbvault latest <dir>".into()),
    }
    Ok(())
}
