//! The `archer` command.
//!
//! Only the command-line shell exists so far. Subcommands are added as each
//! milestone in `docs/architecture.md` lands.

use clap::Parser;

/// A local code reviewer that runs beside your coding agent.
#[derive(Debug, Parser)]
#[command(name = "archer", version, about, long_about = None)]
struct Cli {}

fn main() {
    let _cli = Cli::parse();

    println!(
        "archer {}: nothing to run yet. This build only contains the project scaffolding.",
        archer_core::VERSION
    );
    println!(
        "Design and roadmap: https://github.com/ArshanKaudinya/archer/blob/main/docs/architecture.md"
    );
}

#[cfg(test)]
mod tests {
    use super::Cli;
    use clap::CommandFactory;

    #[test]
    fn cli_definition_is_valid() {
        Cli::command().debug_assert();
    }
}
