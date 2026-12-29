use std::process::ExitCode;
use std::thread;
use std::time::Duration;

const USAGE: &str = "usage: timer <seconds>";

fn main() -> ExitCode {
    let Some(length) = std::env::args().nth(1).and_then(|text| text.parse().ok()) else {
        eprintln!("{USAGE}");
        return ExitCode::from(2);
    };
    thread::sleep(Duration::from_secs(length));
    println!("time is up");
    ExitCode::SUCCESS
}
