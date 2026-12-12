mod journal;

use std::path::Path;
use std::process::ExitCode;

const JOURNAL: &str = "sightings.tsv";

fn main() -> ExitCode {
    let path = Path::new(JOURNAL);
    let result = match std::env::args().nth(1) {
        Some(species) => {
            journal::record(path, &species).map(|count| println!("{species}: {count}"))
        }
        None => journal::load(path).map(|tally| {
            for (species, count) in &tally {
                println!("{species}: {count}");
            }
        }),
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("birdtally: {JOURNAL}: {error}");
            ExitCode::FAILURE
        }
    }
}
