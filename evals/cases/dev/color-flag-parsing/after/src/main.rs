mod color;

use std::env;
use std::process::ExitCode;

use color::ColorChoice;

fn main() -> ExitCode {
    let mut color = ColorChoice::Auto;
    let mut path = None;
    for arg in env::args().skip(1) {
        match arg.strip_prefix("--color=") {
            Some(choice) => match choice.parse() {
                Ok(choice) => color = choice,
                Err(error) => {
                    eprintln!("treesize: {error}");
                    return ExitCode::from(2);
                }
            },
            None => path = Some(arg),
        }
    }
    let Some(path) = path else {
        eprintln!("usage: treesize [--color=auto|always|never] <path>");
        return ExitCode::from(2);
    };
    match std::fs::metadata(&path) {
        Ok(metadata) if color.enabled() => {
            println!("\x1b[1m{path}\x1b[0m: {} bytes", metadata.len());
            ExitCode::SUCCESS
        }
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
