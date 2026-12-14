//! The coding agents Archer works with.

use crate::closed_set;

closed_set! {
    /// A coding agent Archer can name, as the actor of a verdict and the source of a job. Its
    /// text form is the name used in events, the database and on the command line.
    Agent as "agent" {
        /// Claude Code.
        Claude = "claude",
        /// Codex CLI.
        Codex = "codex",
        /// Cursor.
        Cursor = "cursor",
        /// Gemini CLI.
        Gemini = "gemini",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_are_pinned() {
        assert_eq!(Agent::ALL.map(Agent::as_str), ["claude", "codex", "cursor", "gemini"]);
    }

    #[test]
    fn names_round_trip_through_str_and_serde() {
        for agent in Agent::ALL {
            assert_eq!(agent.as_str().parse::<Agent>(), Ok(agent));
            let json = serde_json::to_string(&agent).unwrap();
            assert_eq!(json, format!("\"{agent}\""));
            assert_eq!(serde_json::from_str::<Agent>(&json).unwrap(), agent);
        }
    }

    #[test]
    fn unknown_names_are_rejected_with_the_supported_ones() {
        assert!("Claude".parse::<Agent>().is_err());
        assert_eq!(
            "aider".parse::<Agent>().unwrap_err().to_string(),
            "`aider` is not a valid agent; expected one of claude, codex, cursor, gemini"
        );
    }
}
