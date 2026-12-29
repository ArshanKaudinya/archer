mod prune;
mod store;

use std::path::PathBuf;
use std::process::ExitCode;
use std::time::SystemTime;

const USAGE: &str = "usage: snapkeep <store> list
       snapkeep <store> prune --keep-days <n> [--dry-run]";

fn main() -> ExitCode {
    match run(std::env::args().skip(1).collect()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(message) => {
            eprintln!("snapkeep: {message}");
            ExitCode::FAILURE
        }
    }
}

fn run(args: Vec<String>) -> Result<(), String> {
    let [root, command, options @ ..] = args.as_slice() else {
        return Err(USAGE.to_owned());
    };
    let root = PathBuf::from(root);
    match (command.as_str(), options) {
        ("list", []) => {
            for snapshot in store::snapshots(&root).map_err(|error| error.to_string())? {
                println!("{}", snapshot.name);
            }
            Ok(())
        }
        ("prune", options) => prune::prune(&root, &prune::parse(options)?, SystemTime::now()),
        _ => Err(USAGE.to_owned()),
    }
}
