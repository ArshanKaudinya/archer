use std::process::ExitCode;

use sitegen::settings;

fn main() -> ExitCode {
    let text = match std::fs::read_to_string("site.conf") {
        Ok(text) => text,
        Err(error) => {
            eprintln!("sitegen: cannot read site.conf: {error}");
            return ExitCode::FAILURE;
        }
    };
    match settings::parse(&text) {
        Ok(settings) => {
            println!("{}: {} posts a page", settings.title, settings.posts_per_page);
            ExitCode::SUCCESS
        }
        Err(error) => {
            eprintln!("sitegen: site.conf: {error}");
            ExitCode::FAILURE
        }
    }
}
