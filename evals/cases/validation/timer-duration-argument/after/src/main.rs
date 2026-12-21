mod duration;

use std::process::ExitCode;
use std::thread;

const USAGE: &str = "usage: timer <length>, such as 90, 5m or 1h30m";

fn main() -> ExitCode {
    let Some(length) = std::env::args().nth(1) else {
        eprintln!("{USAGE}");
        return ExitCode::from(2);
    };
    match duration::parse(&length) {
        Ok(length) => {
            thread::sleep(length);
            println!("time is up");
            ExitCode::SUCCESS
        }
        Err(message) => {
            eprintln!("timer: {message}");
            ExitCode::from(2)
        }
    }
}
