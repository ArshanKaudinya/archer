//! Claude Code, asked with `claude -p`.

use std::io;
use std::path::Path;
use std::process::Command;

use serde::Deserialize;
use serde_json::Value;

use super::{Answer, NoAnswer, Provider, Question};

/// Runs in `dir`, which stays empty, with no tools, hooks, settings, MCP servers or saved
/// session.
#[expect(clippy::unnecessary_wraps, reason = "the other provider writes files for its command")]
pub(super) fn command(program: &Path, dir: &Path, question: &Question<'_>) -> io::Result<Command> {
    let mut command = Command::new(program);
    command
        .args(["-p", "--model", Provider::Claude.model(), "--tools", "", "--strict-mcp-config"])
        .args(["--setting-sources", "", "--no-session-persistence"])
        .args(["--disable-slash-commands", "--no-chrome", "--system-prompt", question.system])
        .args(["--output-format", "json", "--json-schema", &question.schema.to_string()])
        .current_dir(dir);
    Ok(command)
}

pub(super) fn read(printed: &[u8]) -> Result<Answer, NoAnswer> {
    let Printed { result, structured_output, total_cost_usd, usage } =
        serde_json::from_slice(printed).map_err(|error| NoAnswer::Garbled(error.to_string()))?;
    let value = structured_output.ok_or_else(|| NoAnswer::Said(result.unwrap_or_default()))?;
    Ok(Answer {
        value,
        prompt_tokens: usage.input(),
        output_tokens: usage.output,
        cost_micros: total_cost_usd.and_then(micros),
    })
}

#[expect(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "checked to be a number of dollars a question could cost"
)]
fn micros(dollars: f64) -> Option<u32> {
    (0.0..1e3).contains(&dollars).then(|| (dollars * 1e6).round() as u32)
}

/// What `claude --output-format json` prints, as far as Archer reads it.
#[derive(Deserialize)]
struct Printed {
    result: Option<String>,
    structured_output: Option<Value>,
    total_cost_usd: Option<f64>,
    #[serde(default)]
    usage: Usage,
}

/// The tokens of a question, as the API counts them.
#[derive(Default, Deserialize)]
#[serde(default)]
struct Usage {
    #[serde(rename = "input_tokens")]
    uncached_input: u32,
    #[serde(rename = "cache_creation_input_tokens")]
    newly_cached_input: u32,
    #[serde(rename = "cache_read_input_tokens")]
    cached_input: u32,
    #[serde(rename = "output_tokens")]
    output: u32,
}

impl Usage {
    /// Every token the model read, those of the instructions `claude` adds included.
    fn input(&self) -> u32 {
        self.uncached_input
            .saturating_add(self.newly_cached_input)
            .saturating_add(self.cached_input)
    }
}
