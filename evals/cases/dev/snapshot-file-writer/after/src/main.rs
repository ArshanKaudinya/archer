mod snapshot;

use std::path::Path;
use std::process::ExitCode;

fn main() -> ExitCode {
    let state = b"alpha=1\nbeta=2\n";
    match snapshot::save(Path::new("state.snapshot"), state) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("kvstore: cannot save the snapshot: {error}");
            ExitCode::FAILURE
        }
    }
}
