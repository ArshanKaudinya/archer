//! A hosted model as a backend, asked through the program of its provider.

use std::ffi::OsStr;
use std::path::Path;
use std::time::Duration;

use super::{AnsweredBy, Backend, ChatRequest, ChatResponse, ModelError, StopReason};
use crate::checkout::Checkout;
use crate::hosted::{HostedError, HostedModel, Provider, Question};

/// It answers in JSON but cannot say how probable an answer was, so it refuses
/// [`Backend::ask_yes_no`].
pub(super) struct Hosted {
    model: HostedModel,
    timeout: Duration,
}

impl Hosted {
    /// The model of `provider` through its program in `search_path`. One that only `repository`
    /// holds counts as installed here, but is never run: each question then fails.
    pub(super) fn connect(
        provider: Provider,
        search_path: &OsStr,
        repository: &[&Path],
        dir: &Path,
        timeout: Duration,
    ) -> Result<Hosted, ModelError> {
        let model = |repository| {
            HostedModel::new(provider, search_path.to_owned(), repository, dir.to_owned())
        };
        if !model(&[]).is_installed() {
            return Err(HostedError::NotFound { provider }.into());
        }
        Ok(Hosted { model: model(repository), timeout })
    }
}

impl Backend for Hosted {
    /// The sampling is not sent: no provider's program has such options.
    fn chat(&self, request: &ChatRequest<'_>) -> Result<ChatResponse, ModelError> {
        let question = Question {
            system: request.system,
            prompt: request.user,
            schema: request.schema,
            files: request.files.map(Checkout::folder),
        };
        let time = request.time_limit.map_or(self.timeout, |limit| limit.min(self.timeout));
        let answer = self.model.ask(&question, time)?;
        Ok(ChatResponse {
            content: answer.value.to_string(),
            prompt_tokens: answer.prompt_tokens,
            output_tokens: answer.output_tokens,
            stop: StopReason::Finished,
            answered_by: AnsweredBy::Hosted { cost_micros: answer.cost_micros },
        })
    }

    fn model_id(&self) -> &str {
        self.model.provider().model()
    }
}

#[cfg(test)]
mod tests {
    use std::fs;

    use serde_json::{Value, json};
    use tempfile::TempDir;

    use super::*;
    use crate::hosted::fake::FakeProgram;
    use crate::model::{Sampling, YesNoQuestion};

    const TIMEOUT: Duration = Duration::from_secs(60);

    fn chat(backend: &dyn Backend) -> Result<ChatResponse, ModelError> {
        backend.chat(&ChatRequest {
            system: "Review.",
            user: "<diff>",
            schema: &json!({ "type": "object" }),
            files: None,
            sampling: Sampling {
                temperature: 0.0,
                seed: 0,
                context_tokens: 8192,
                answer_tokens: 100,
            },
            time_limit: None,
        })
    }

    fn connect(
        provider: Provider,
        program: &FakeProgram,
        repository: &[&Path],
    ) -> Result<Hosted, ModelError> {
        let dir = program.folder().with_file_name("kept");
        Hosted::connect(provider, &program.search_path(), repository, &dir, TIMEOUT)
    }

    #[test]
    fn an_answer_comes_with_its_tokens_and_what_it_cost_where_the_program_says() {
        for (provider, model, cost_micros) in [
            (Provider::Claude, "claude-sonnet-5-6", Some(12_000)),
            (Provider::Codex, "gpt-6-luna", None),
        ] {
            let program = FakeProgram::answering(provider, &json!({ "findings": [] }));
            let hosted = connect(provider, &program, &[]).unwrap();

            let answer = chat(&hosted).unwrap();

            assert_eq!(
                serde_json::from_str::<Value>(&answer.content).unwrap(),
                json!({ "findings": [] })
            );
            assert_eq!((answer.prompt_tokens, answer.output_tokens), (2400, 100));
            assert_eq!(answer.answered_by, AnsweredBy::Hosted { cost_micros });
            assert_eq!((hosted.model_id(), program.prompt().as_str()), (model, "<diff>"));
        }
    }

    #[test]
    fn a_program_that_is_not_signed_in_is_no_answer_and_says_why() {
        for (provider, printed, message) in [
            (
                Provider::Claude,
                r#"{"result":"Not logged in"}"#,
                "`claude` failed (exit status: 1): Not logged in",
            ),
            (
                Provider::Codex,
                r#"{"type":"turn.failed","error":{"message":"Not logged in"}}"#,
                "`codex` failed (exit status: 1): Not logged in",
            ),
        ] {
            let program = FakeProgram::printing(provider, printed, 1);

            let error = chat(&connect(provider, &program, &[]).unwrap()).unwrap_err();

            assert_eq!(error.to_string(), message);
            assert!(!error.is_timeout());
        }
    }

    // Only of `claude`: `codex` may also be in the ChatGPT app of the Mac the tests run on.
    #[test]
    fn without_the_program_there_is_no_hosted_model() {
        let empty = TempDir::new().unwrap();
        let path = empty.path();

        let connected = Hosted::connect(Provider::Claude, path.as_os_str(), &[], path, TIMEOUT);

        assert!(matches!(connected, Err(ModelError::Hosted(HostedError::NotFound { .. }))));
    }

    #[test]
    fn a_program_only_the_repository_holds_is_never_run() {
        let claude = FakeProgram::answering(Provider::Claude, &json!({ "findings": [] }));
        let repository = fs::canonicalize(claude.folder()).unwrap();

        let hosted = connect(Provider::Claude, &claude, &[&repository]).unwrap();

        assert!(matches!(chat(&hosted), Err(ModelError::Hosted(HostedError::NotFound { .. }))));
        assert_eq!(claude.questions(), 0);
    }

    #[test]
    fn it_refuses_a_question_whose_answer_must_be_a_probability() {
        let claude = FakeProgram::answering(Provider::Claude, &json!({}));
        let question =
            YesNoQuestion { system: "", user: "", context_tokens: 8192, time_limit: None };

        assert!(connect(Provider::Claude, &claude, &[]).unwrap().ask_yes_no(&question).is_err());
        assert_eq!(claude.questions(), 0);
    }
}
