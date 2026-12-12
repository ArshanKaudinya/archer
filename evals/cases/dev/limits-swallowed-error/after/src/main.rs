mod limits;

use std::path::Path;
use std::process::ExitCode;

fn main() -> ExitCode {
    let limits = limits::load(Path::new("/etc/uploads/limits.toml"));
    println!("accepting uploads of up to {} bytes", limits.max_upload_bytes);
    ExitCode::SUCCESS
}
