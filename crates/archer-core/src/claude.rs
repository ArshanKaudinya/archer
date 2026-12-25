//! The user's own `claude`, which Archer asks one question at a time of a hosted model. Only
//! what the user turned on in their own config asks it anything.

use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use serde::Deserialize;
use serde_json::Value;

use crate::escape;
use crate::git::REPOSITORY_ENV_VARS;
use crate::process::{self, Failure, Limits};
use crate::truncate;

/// The hosted model every question was measured with; docs/review.md has the numbers.
pub(crate) const MODEL: &str = "claude-sonnet-5-6";

const MAX_STDOUT_BYTES: usize = 1024 * 1024;
const MAX_STDERR_BYTES: usize = 16 * 1024;
const MAX_DETAIL_BYTES: usize = 300;

#[derive(Debug, Clone, Copy)]
pub(crate) struct Question<'a> {
    pub(crate) system: &'a str,
    pub(crate) prompt: &'a str,
    /// The JSON schema of the answer.
    pub(crate) schema: &'a Value,
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Answer {
    /// What the model answered. `claude` checked it against the schema; Archer has not.
    pub(crate) value: Value,
    pub(crate) prompt_tokens: u32,
    pub(crate) output_tokens: u32,
    /// In millionths of a US dollar, when `claude` said.
    pub(crate) cost_micros: Option<u32>,
}

/// Why `claude` gave no answer.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ClaudeError {
    /// There is no `claude` to run.
    #[error(
        "`claude` was not found on Archer's PATH outside the repository; install Claude Code, or \
         turn off model.hosted and request_check.enabled"
    )]
    NotFound,
    /// It was stopped before it answered.
    #[error("`claude` gave no answer within {} seconds", after.as_secs())]
    TimedOut {
        /// How long it had.
        after: Duration,
    },
    /// The system could not run it.
    #[error("`claude` could not be run: {detail}")]
    Io {
        /// What the system reported.
        detail: String,
    },
    /// It ended with an error, such as when you are not signed in or reached a usage limit.
    #[error("`claude` failed ({status}): {detail}")]
    Failed {
        /// How it ended.
        status: String,
        /// The first line of what it said, escaped.
        detail: String,
    },
    /// It ended well without an answer Archer can use.
    #[error("the answer of `claude` could not be read: {detail}")]
    Unreadable {
        /// What was wrong, escaped.
        detail: String,
    },
}

/// The `claude` on Archer's `PATH`, outside the repository, which could plant one.
#[derive(Debug, Clone)]
pub(crate) struct Claude {
    search_path: OsString,
    repository: Vec<PathBuf>,
    dir: PathBuf,
}

impl Claude {
    /// The `claude` of `search_path` outside the folders of `repository`, run in the empty
    /// folder `dir`. It is looked for at each question.
    pub(crate) fn new(search_path: OsString, repository: &[&Path], dir: PathBuf) -> Claude {
        let repository = repository.iter().map(|folder| folder.to_path_buf()).collect();
        Claude { search_path, repository, dir }
    }

    fn find(&self) -> Result<(PathBuf, Vec<PathBuf>), ClaudeError> {
        let repository: Vec<&Path> = self.repository.iter().map(PathBuf::as_path).collect();
        let folders = process::search_folders(&self.search_path, &repository);
        let program = process::find_in("claude", &folders).ok_or(ClaudeError::NotFound)?;
        Ok((program, folders))
    }

    pub(crate) fn is_installed(&self) -> bool {
        self.find().is_ok()
    }

    /// Asks `question` with no tools, hooks, settings, MCP servers or saved session: nothing
    /// the prompt holds can make `claude` do anything but answer, and no hook of Archer's runs
    /// because of it.
    pub(crate) fn ask(
        &self,
        question: &Question<'_>,
        time: Duration,
    ) -> Result<Answer, ClaudeError> {
        let io = |error: std::io::Error| ClaudeError::Io { detail: error.to_string() };
        let (program, folders) = self.find()?;
        fs::create_dir_all(&self.dir).map_err(io)?;
        let mut command = Command::new(program);
        command
            .args(["-p", "--model", MODEL, "--tools", "", "--strict-mcp-config"])
            .args(["--setting-sources", "", "--no-session-persistence"])
            .args(["--disable-slash-commands", "--no-chrome", "--system-prompt", question.system])
            .args(["--output-format", "json", "--json-schema", &question.schema.to_string()])
            .current_dir(&self.dir)
            .env("PATH", process::path_of(&folders));
        for variable in REPOSITORY_ENV_VARS {
            command.env_remove(variable);
        }
        let limits =
            Limits { time, stdout_bytes: MAX_STDOUT_BYTES, stderr_bytes: MAX_STDERR_BYTES };
        let finished =
            process::run_as_group(&mut command, Some(question.prompt.as_bytes()), limits).map_err(
                |failure| match failure {
                    Failure::TimedOut => ClaudeError::TimedOut { after: time },
                    Failure::Spawn(error) | Failure::Io(error) => io(error),
                },
            )?;
        let printed: Result<Printed, _> = serde_json::from_slice(&finished.stdout.bytes);
        if !finished.status.success() {
            let said = printed.ok().and_then(|printed| printed.result);
            let stderr = String::from_utf8_lossy(&finished.stderr.bytes);
            return Err(ClaudeError::Failed {
                status: finished.status.to_string(),
                detail: excerpt(&said.unwrap_or_else(|| stderr.into_owned())),
            });
        }
        let printed = printed
            .map_err(|error| ClaudeError::Unreadable { detail: excerpt(&error.to_string()) })?;
        let Printed { result, structured_output, total_cost_usd, usage } = printed;
        let value = structured_output.ok_or_else(|| ClaudeError::Unreadable {
            detail: excerpt(&result.unwrap_or_default()),
        })?;
        Ok(Answer {
            value,
            prompt_tokens: usage.input(),
            output_tokens: usage.output,
            cost_micros: total_cost_usd.and_then(micros),
        })
    }
}

/// The first line of `text` that says anything, cut to a length that fits a message.
fn excerpt(text: &str) -> String {
    let line =
        text.lines().map(str::trim).find(|line| !line.is_empty()).unwrap_or("it said nothing");
    escape::for_display(truncate::to_bytes(line, MAX_DETAIL_BYTES)).into_owned()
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
pub(crate) mod fake {
    use std::ffi::OsString;
    use std::fs;
    use std::path::PathBuf;
    use std::process::Command;

    use serde_json::{Value, json};
    use tempfile::TempDir;

    /// A `claude` that prints what it is told to and keeps what it was asked.
    pub(crate) struct FakeClaude {
        dir: TempDir,
    }

    impl FakeClaude {
        /// One that answers every question with `value`, for 2,500 tokens and 1.2 cents.
        pub(crate) fn answering(value: &Value) -> FakeClaude {
            let usage = json!({
                "input_tokens": 500, "cache_creation_input_tokens": 1500,
                "cache_read_input_tokens": 400, "output_tokens": 100,
            });
            let printed =
                json!({ "structured_output": value, "total_cost_usd": 0.012, "usage": usage });
            FakeClaude::printing(&printed.to_string(), 0)
        }

        pub(crate) fn printing(printed: &str, status: u8) -> FakeClaude {
            let dir = TempDir::new().unwrap();
            let folder = dir.path().display();
            fs::create_dir(dir.path().join("bin")).unwrap();
            fs::write(dir.path().join("printed"), printed).unwrap();
            let script = format!(
                "#!/bin/sh\necho asked >> '{folder}/questions'\ncat > '{folder}/prompt'\n\
                 cat '{folder}/printed'\nexit {status}\n"
            );
            // Written by a child process, so that no other thread's child can hold it open for
            // writing when it runs.
            let written = Command::new("/bin/sh")
                .args(["-c", r#"printf '%s' "$2" > "$1" && chmod 755 "$1""#, "sh"])
                .arg(dir.path().join("bin/claude"))
                .arg(script)
                .status()
                .unwrap();
            assert!(written.success());
            FakeClaude { dir }
        }

        /// The folder that holds only this `claude`.
        pub(crate) fn folder(&self) -> PathBuf {
            self.dir.path().join("bin")
        }

        /// Archer's `PATH` with this `claude` on it, and the `cat` it runs.
        pub(crate) fn search_path(&self) -> OsString {
            std::env::join_paths([self.folder(), "/bin".into(), "/usr/bin".into()]).unwrap()
        }

        /// How many questions it was asked.
        pub(crate) fn questions(&self) -> usize {
            fs::read_to_string(self.dir.path().join("questions"))
                .map_or(0, |asked| asked.lines().count())
        }

        /// The last prompt it read.
        pub(crate) fn prompt(&self) -> String {
            fs::read_to_string(self.dir.path().join("prompt")).unwrap()
        }
    }
}
