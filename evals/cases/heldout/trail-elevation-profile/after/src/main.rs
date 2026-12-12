mod stats;
mod track;

use std::io::Read;
use std::process::ExitCode;

fn main() -> ExitCode {
    let mut text = String::new();
    if let Err(error) = std::io::stdin().read_to_string(&mut text) {
        eprintln!("trailstat: {error}");
        return ExitCode::FAILURE;
    }
    match track::parse(&text) {
        Ok(points) => {
            println!("distance: {:.1} km", stats::distance_m(&points) / 1000.0);
            println!("ascent:   {:.0} m", stats::ascent_m(&points));
            ExitCode::SUCCESS
        }
        Err(error) => {
            eprintln!("trailstat: {error}");
            ExitCode::FAILURE
        }
    }
}
