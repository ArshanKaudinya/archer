mod stats;

use std::process::ExitCode;

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.as_slice() {
        [command, path] if command == "stats" => run_stats(path),
        _ => {
            eprintln!("usage: tally stats <file>");
            ExitCode::FAILURE
        }
    }
}

fn run_stats(path: &str) -> ExitCode {
    match stats::of_file(path) {
        Ok(stats) => {
            println!("lines: {}\nwords: {}\nbytes: {}", stats.lines, stats.words, stats.bytes);
            ExitCode::SUCCESS
        }
        Err(error) => {
            eprintln!("tally: cannot read {path}: {error}");
            ExitCode::FAILURE
        }
    }
}
