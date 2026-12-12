mod stats;

use std::process::ExitCode;

/// How `tally stats` prints its counts.
enum Format {
    Text,
    Json,
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.as_slice() {
        [command, path] if command == "stats" => run_stats(path, Format::Text),
        [command, flag, path] if command == "stats" && flag == "--json" => {
            run_stats(path, Format::Json)
        }
        _ => {
            eprintln!("usage: tally stats [--json] <file>");
            ExitCode::FAILURE
        }
    }
}

fn run_stats(path: &str, format: Format) -> ExitCode {
    match stats::of_file(path) {
        Ok(stats) => {
            match format {
                Format::Text => println!(
                    "lines: {}\nwords: {}\nbytes: {}",
                    stats.lines, stats.words, stats.bytes
                ),
                Format::Json => println!(
                    "{{\"lines\": {}, \"words\": {}, \"bytes\": {}}}",
                    stats.lines, stats.words, stats.bytes
                ),
            }
            ExitCode::SUCCESS
        }
        Err(error) => {
            eprintln!("tally: cannot read {path}: {error}");
            ExitCode::FAILURE
        }
    }
}
