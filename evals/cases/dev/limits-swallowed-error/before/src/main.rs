mod limits;

use std::path::Path;
use std::process::ExitCode;

fn main() -> ExitCode {
    let limits = match limits::load(Path::new("/etc/uploads/limits.toml")) {
        Ok(limits) => limits,
        Err(error) => {
            eprintln!("uploads: cannot load limits: {error:?}");
            return ExitCode::FAILURE;
        }
    };
    println!("accepting uploads of up to {} bytes", limits.max_upload_bytes);
    ExitCode::SUCCESS
}
