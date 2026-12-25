//! Claude Code, asked with `claude -p`.

use std::io;
use std::path::Path;
use std::process::Command;

use serde::Deserialize;
use serde_json::Value;

use super::{Answer, NoAnswer, Provider, Question};

/// The tools that read files. In `dontAsk` mode they are refused outside the folder it runs in.
const READING: &str = "Read,Grep,Glob";

/// The most tokens of a file one read may return; a longer read is refused, and asked again for
/// fewer lines. What a tool returns is sent again with every later step.
const FILE_READ_TOKENS: (&str, &str) = ("CLAUDE_CODE_FILE_READ_MAX_OUTPUT_TOKENS", "5000");

/// Runs in the folder of the question's files with the tools that read them, or without files
/// in `dir`, which stays empty, with no tools. It has no hooks, settings, MCP servers or saved
/// session.
#[expect(clippy::unnecessary_wraps, reason = "the other provider writes files for its command")]
pub(super) fn command(program: &Path, dir: &Path, question: &Question<'_>) -> io::Result<Command> {
    let mut command = Command::new(program);
    command
        .args(["-p", "--model", Provider::Claude.model(), "--strict-mcp-config"])
        .args(["--tools", question.files.map_or("", |_| READING), "--permission-mode", "dontAsk"])
        .args(["--setting-sources", "", "--no-session-persistence"])
        .args(["--disable-slash-commands", "--no-chrome", "--system-prompt", question.system])
        .args(["--output-format", "json", "--json-schema", &question.schema.to_string()])
        .env(FILE_READ_TOKENS.0, FILE_READ_TOKENS.1)
        .current_dir(question.files.unwrap_or(dir));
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

#[cfg(test)]
mod tests {
    use std::fs;
    use std::time::Duration;

    use serde_json::json;

    use super::*;
    use crate::hosted::HostedModel;
    use crate::hosted::fake::FakeProgram;

    /// The tools and the permission mode `claude` was given, and the files where it ran.
    fn given(files: &[&str]) -> (String, Vec<String>) {
        let claude = FakeProgram::answering(Provider::Claude, &json!({}));
        let folder = claude.folder().with_file_name("checkout");
        fs::create_dir(&folder).unwrap();
        for file in files {
            fs::write(folder.join(file), "").unwrap();
        }
        let dir = claude.folder().with_file_name("kept");
        let model = HostedModel::new(Provider::Claude, claude.search_path(), &[], dir);
        let question = Question {
            system: "Review.",
            prompt: "<diff>",
            schema: &json!({}),
            files: (!files.is_empty()).then_some(folder.as_path()),
        };

        model.ask(&question, Duration::from_secs(60)).unwrap();

        let arguments = claude.arguments();
        let tools = arguments.lines().skip_while(|argument| *argument != "--tools");
        (tools.skip(1).take(3).collect::<Vec<_>>().join(" "), claude.files())
    }

    #[test]
    fn claude_can_only_read_and_only_the_files_it_is_given() {
        assert_eq!(
            given(&["a.py"]),
            ("Read,Grep,Glob --permission-mode dontAsk".to_owned(), vec!["a.py".to_owned()])
        );
        assert_eq!(given(&[]), (" --permission-mode dontAsk".to_owned(), vec![]));
    }
}
