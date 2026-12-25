//! A hosted model as a backend, asked through the user's own `claude`.

use std::ffi::OsStr;
use std::path::Path;
use std::time::Duration;

use super::{AnsweredBy, Backend, ChatRequest, ChatResponse, ModelError, StopReason};
use crate::claude::{self, Claude, ClaudeError, Question};

/// It answers in JSON but cannot say how probable an answer was, so it refuses
/// [`Backend::ask_yes_no`].
pub(super) struct Hosted {
    claude: Claude,
    timeout: Duration,
}

impl Hosted {
    /// The hosted model through the `claude` of `search_path`. One that only `repository`
    /// holds counts as installed here, but is never run: each question then fails.
    pub(super) fn connect(
        search_path: &OsStr,
        repository: &[&Path],
        dir: &Path,
        timeout: Duration,
    ) -> Result<Hosted, ModelError> {
        if !Claude::new(search_path.to_owned(), &[], dir.to_owned()).is_installed() {
            return Err(ClaudeError::NotFound.into());
        }
        let claude = Claude::new(search_path.to_owned(), repository, dir.to_owned());
        Ok(Hosted { claude, timeout })
    }
}

impl Backend for Hosted {
    /// The sampling is not sent: `claude` has no such options.
    fn chat(&self, request: &ChatRequest<'_>) -> Result<ChatResponse, ModelError> {
        let question =
            Question { system: request.system, prompt: request.user, schema: request.schema };
        let time = request.time_limit.map_or(self.timeout, |limit| limit.min(self.timeout));
        let answer = self.claude.ask(&question, time)?;
        Ok(ChatResponse {
            content: answer.value.to_string(),
            prompt_tokens: answer.prompt_tokens,
            output_tokens: answer.output_tokens,
            stop: StopReason::Finished,
            answered_by: AnsweredBy::Hosted { cost_micros: answer.cost_micros },
        })
    }

    fn model_id(&self) -> &str {
        claude::MODEL
    }
}

#[cfg(test)]
mod tests {
    use std::fs;

    use serde_json::{Value, json};
    use tempfile::TempDir;

    use super::*;
    use crate::claude::fake::FakeClaude;
    use crate::model::{Sampling, YesNoQuestion};

    const TIMEOUT: Duration = Duration::from_secs(60);

    fn chat(backend: &dyn Backend) -> Result<ChatResponse, ModelError> {
        backend.chat(&ChatRequest {
            system: "Review.",
            user: "<diff>",
            schema: &json!({ "type": "object" }),
            sampling: Sampling {
                temperature: 0.0,
                seed: 0,
                context_tokens: 8192,
                answer_tokens: 100,
            },
            time_limit: None,
        })
    }

    fn connect(claude: &FakeClaude, repository: &[&Path]) -> Result<Hosted, ModelError> {
        let dir = claude.folder().with_file_name("empty");
        Hosted::connect(&claude.search_path(), repository, &dir, TIMEOUT)
    }

    #[test]
    fn an_answer_comes_with_its_tokens_and_what_it_cost() {
        let claude = FakeClaude::answering(&json!({ "findings": [] }));
        let hosted = connect(&claude, &[]).unwrap();

        let answer = chat(&hosted).unwrap();

        assert_eq!(
            serde_json::from_str::<Value>(&answer.content).unwrap(),
            json!({ "findings": [] })
        );
        assert_eq!((answer.prompt_tokens, answer.output_tokens), (2400, 100));
        assert_eq!(answer.answered_by, AnsweredBy::Hosted { cost_micros: Some(12_000) });
        assert_eq!((hosted.model_id(), claude.prompt().as_str()), ("claude-sonnet-5-6", "<diff>"));
    }

    #[test]
    fn a_claude_that_is_not_signed_in_is_no_answer_and_says_why() {
        let claude = FakeClaude::printing(r#"{"result":"Not logged in"}"#, 1);

        let error = chat(&connect(&claude, &[]).unwrap()).unwrap_err();

        assert_eq!(error.to_string(), "`claude` failed (exit status: 1): Not logged in");
        assert!(!error.is_timeout());
    }

    #[test]
    fn without_a_claude_there_is_no_hosted_model() {
        let empty = TempDir::new().unwrap();

        let connected = Hosted::connect(empty.path().as_os_str(), &[], empty.path(), TIMEOUT);

        assert!(matches!(connected, Err(ModelError::Hosted(ClaudeError::NotFound))));
    }

    #[test]
    fn a_claude_only_the_repository_holds_is_never_run() {
        let claude = FakeClaude::answering(&json!({ "findings": [] }));
        let repository = fs::canonicalize(claude.folder()).unwrap();

        let hosted = connect(&claude, &[&repository]).unwrap();

        assert!(matches!(chat(&hosted), Err(ModelError::Hosted(ClaudeError::NotFound))));
        assert_eq!(claude.questions(), 0);
    }

    #[test]
    fn it_refuses_a_question_whose_answer_must_be_a_probability() {
        let claude = FakeClaude::answering(&json!({}));
        let question =
            YesNoQuestion { system: "", user: "", context_tokens: 8192, time_limit: None };

        assert!(connect(&claude, &[]).unwrap().ask_yes_no(&question).is_err());
        assert_eq!(claude.questions(), 0);
    }
}
