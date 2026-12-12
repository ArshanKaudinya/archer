mod plan;

use std::io::Read;
use std::process::ExitCode;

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
    ExitCode::SUCCESS
}
