mod plan;

use std::io::Read;
use std::process::ExitCode;
use std::time::Duration;

const DARK_HOURS: u64 = 7;

fn main() -> ExitCode {
    let mut text = String::new();
    if let Err(error) = std::io::stdin().read_to_string(&mut text) {
        eprintln!("nightplan: {error}");
        return ExitCode::FAILURE;
    }
    let targets = match plan::parse(&text) {
        Ok(targets) => targets,
        Err(error) => {
            eprintln!("nightplan: {error}");
            return ExitCode::FAILURE;
        }
    };
    for target in &targets {
        println!(
            "{}: {} x {}s",
            target.name, target.frames, target.exposure_secs
        );
    }
    let needed = plan::total_time(&targets);
    println!("total: {} min", needed.as_secs() / 60);
    if needed > Duration::from_secs(DARK_HOURS * 3600) {
        eprintln!("nightplan: the plan does not fit in {DARK_HOURS} hours of darkness");
        return ExitCode::FAILURE;
    }
    ExitCode::SUCCESS
}
