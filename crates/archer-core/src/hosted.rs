//! The program of a hosted model's provider, which you installed and signed in to, and which
//! Archer asks one question at a time. Only what you turned on in your own config asks it
//! anything.

mod claude;
mod codex;

use std::ffi::OsString;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use serde_json::Value;

use crate::escape;
use crate::git::REPOSITORY_ENV_VARS;
use crate::process::{self, Failure, Limits};
use crate::truncate;

const MAX_STDOUT_BYTES: usize = 1024 * 1024;
const MAX_STDERR_BYTES: usize = 16 * 1024;
const MAX_DETAIL_BYTES: usize = 300;

crate::closed_set! {
    /// Whose program asks the hosted model.
    Provider as "provider" {
        /// Anthropic, through Claude Code.
        Claude = "claude",
        /// `OpenAI`, through Codex, which signs in with a `ChatGPT` plan.
        Codex = "codex",
    }
}

impl Provider {
    /// The name of its program, which is what the config calls the provider.
    #[must_use]
    pub const fn program(self) -> &'static str {
        self.as_str()
    }

    /// The model asked, which every question was measured with; docs/review.md has the numbers.
    #[must_use]
    pub const fn model(self) -> &'static str {
        match self {
            Provider::Claude => "claude-sonnet-5-6",
            Provider::Codex => "gpt-6-luna",
        }
    }

    const fn how_to_install(self) -> &'static str {
        match self {
            Provider::Claude => "install Claude Code",
            Provider::Codex => "install Codex or the ChatGPT app",
        }
    }

    /// A folder outside `PATH` where an app keeps the program.
    const fn app_folder(self) -> Option<&'static str> {
        match self {
            Provider::Claude => None,
            Provider::Codex => Some(codex::APP_FOLDER),
        }
    }

    /// Asks `question`, which is given on stdin, with nothing the model could use to do
    /// anything but read the question's files and answer. What the program reads besides is
    /// written in `dir`.
    fn command(self, program: &Path, dir: &Path, question: &Question<'_>) -> io::Result<Command> {
        match self {
            Provider::Claude => claude::command(program, dir, question),
            Provider::Codex => codex::command(program, dir, question),
        }
    }

    fn read(self, printed: &[u8]) -> Result<Answer, NoAnswer> {
        match self {
            Provider::Claude => claude::read(printed),
            Provider::Codex => codex::read(printed),
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct Question<'a> {
    pub(crate) system: &'a str,
    pub(crate) prompt: &'a str,
    /// The JSON schema of the answer. Every object in it requires each of its properties and
    /// allows no other, or `OpenAI` refuses it.
    pub(crate) schema: &'a Value,
    /// The folder the model may search and read before it answers, and nothing outside it.
    /// Without one it can only answer.
    pub(crate) files: Option<&'a Path>,
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Answer {
    /// What the model answered. The provider held it to the schema; Archer has not checked it.
    pub(crate) value: Value,
    pub(crate) prompt_tokens: u32,
    pub(crate) output_tokens: u32,
    /// In millionths of a US dollar, when the program said.
    pub(crate) cost_micros: Option<u32>,
}

/// What a program printed instead of an answer.
enum NoAnswer {
    /// What it said for you to read.
    Said(String),
    /// Why its output could not be read.
    Garbled(String),
}

/// Why a hosted model gave no answer.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum HostedError {
    /// There is no program to run.
    #[error(
        "`{}` was not found on Archer's PATH outside the repository; {}, or change \
         model.provider and request_check in your global config",
        provider.program(),
        provider.how_to_install()
    )]
    NotFound {
        /// Whose program it is.
        provider: Provider,
    },
    /// It was stopped before it answered.
    #[error("`{}` gave no answer within {} seconds", provider.program(), after.as_secs())]
    TimedOut {
        /// Whose program it is.
        provider: Provider,
        /// How long it had.
        after: Duration,
    },
    /// The system could not run it.
    #[error("`{}` could not be run: {detail}", provider.program())]
    Io {
        /// Whose program it is.
        provider: Provider,
        /// What the system reported.
        detail: String,
    },
    /// It ended with an error, such as when you are not signed in or reached a usage limit.
    #[error("`{}` failed ({status}): {detail}", provider.program())]
    Failed {
        /// Whose program it is.
        provider: Provider,
        /// How it ended.
        status: String,
        /// The first line of what it said, escaped.
        detail: String,
    },
    /// It ended well without an answer Archer can use.
    #[error("the answer of `{}` could not be read: {detail}", provider.program())]
    Unreadable {
        /// Whose program it is.
        provider: Provider,
        /// What was wrong, escaped.
        detail: String,
    },
}

impl HostedError {
    /// Whether to ask the same again later. Not once the model has worked on the question, since
    /// every try uses up your plan as much again.
    pub(crate) fn may_pass(&self) -> bool {
        match self {
            // You may install it, sign in, or have a usage limit pass.
            HostedError::NotFound { .. } | HostedError::Io { .. } | HostedError::Failed { .. } => {
                true
            }
            HostedError::TimedOut { .. } | HostedError::Unreadable { .. } => false,
        }
    }
}

/// A hosted model, asked through its provider's program on Archer's `PATH`, outside the
/// repository, which could plant one.
#[derive(Debug, Clone)]
pub(crate) struct HostedModel {
    provider: Provider,
    search_path: OsString,
    repository: Vec<PathBuf>,
    dir: PathBuf,
}

impl HostedModel {
    /// The model of `provider`, through its program in `search_path` outside the folders of
    /// `repository`, which is looked for at each question and keeps what it needs in `dir`.
    pub(crate) fn new(
        provider: Provider,
        search_path: OsString,
        repository: &[&Path],
        dir: PathBuf,
    ) -> HostedModel {
        let repository = repository.iter().map(|folder| folder.to_path_buf()).collect();
        HostedModel { provider, search_path, repository, dir }
    }

    pub(crate) fn provider(&self) -> Provider {
        self.provider
    }

    fn find(&self) -> Result<(PathBuf, Vec<PathBuf>), HostedError> {
        let provider = self.provider;
        let repository: Vec<&Path> = self.repository.iter().map(PathBuf::as_path).collect();
        let mut folders = process::search_folders(&self.search_path, &repository);
        folders.extend(provider.app_folder().map(PathBuf::from));
        let program = process::find_in(provider.program(), &folders)
            .ok_or(HostedError::NotFound { provider })?;
        Ok((program, folders))
    }

    pub(crate) fn is_installed(&self) -> bool {
        self.find().is_ok()
    }

    /// Asks `question`. Nothing the prompt or the files hold can make the program do anything
    /// but read those files and answer, and no hook of Archer's runs because of it.
    pub(crate) fn ask(
        &self,
        question: &Question<'_>,
        time: Duration,
    ) -> Result<Answer, HostedError> {
        let provider = self.provider;
        let io = |error: io::Error| HostedError::Io { provider, detail: error.to_string() };
        let (program, folders) = self.find()?;
        fs::create_dir_all(&self.dir).map_err(io)?;
        let mut command = provider.command(&program, &self.dir, question).map_err(io)?;
        command.env("PATH", process::path_of(&folders));
        for variable in REPOSITORY_ENV_VARS {
            command.env_remove(variable);
        }
        // The program runs git where it starts. The files there may be made to look like a
        // repository, whose config can name commands, so no folder is one.
        command.env("GIT_DIR", "/dev/null");
        let limits =
            Limits { time, stdout_bytes: MAX_STDOUT_BYTES, stderr_bytes: MAX_STDERR_BYTES };
        let finished =
            process::run_as_group(&mut command, Some(question.prompt.as_bytes()), limits).map_err(
                |failure| match failure {
                    Failure::TimedOut => HostedError::TimedOut { provider, after: time },
                    Failure::Spawn(error) | Failure::Io(error) => io(error),
                },
            )?;
        let read = provider.read(&finished.stdout.bytes);
        if !finished.status.success() {
            let said = match read {
                Err(NoAnswer::Said(said)) => said,
                Ok(_) | Err(NoAnswer::Garbled(_)) => {
                    String::from_utf8_lossy(&finished.stderr.bytes).into_owned()
                }
            };
            let status = finished.status.to_string();
            return Err(HostedError::Failed { provider, status, detail: excerpt(&said) });
        }
        read.map_err(|(NoAnswer::Said(why) | NoAnswer::Garbled(why))| HostedError::Unreadable {
            provider,
            detail: excerpt(&why),
        })
    }
}

/// The first line of `text` that says anything, cut to a length that fits a message.
fn excerpt(text: &str) -> String {
    let line =
        text.lines().map(str::trim).find(|line| !line.is_empty()).unwrap_or("it said nothing");
    escape::for_display(truncate::to_bytes(line, MAX_DETAIL_BYTES)).into_owned()
}

#[cfg(test)]
pub(crate) mod fake;
