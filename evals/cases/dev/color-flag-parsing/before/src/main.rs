use std::env;
use std::process::ExitCode;

fn main() -> ExitCode {
    let Some(path) = env::args().nth(1) else {
        eprintln!("usage: treesize <path>");
        return ExitCode::from(2);
    };
    match std::fs::metadata(&path) {
        Ok(metadata) => {
            println!("{path}: {} bytes", metadata.len());
            ExitCode::SUCCESS
        }
        Err(error) => {
            eprintln!("treesize: {path}: {error}");
            ExitCode::FAILURE
        }
    }
}
