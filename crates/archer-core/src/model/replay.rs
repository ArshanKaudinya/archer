use std::collections::HashMap;

use super::{
    Backend, ChatRequest, ChatResponse, ModelError, YesNoQuestion, YesNoReply, request_key,
    yes_no_key,
};

/// A backend that answers from recorded responses and never touches the network.
#[derive(Debug, Clone)]
pub(crate) struct Replay {
    model_id: String,
    recordings: HashMap<String, ChatResponse>,
    yes_no_recordings: HashMap<String, YesNoReply>,
}

impl Replay {
    /// Creates a replay backend from responses keyed by [`request_key`].
    pub(crate) fn new(
        model_id: &str,
        recordings: impl IntoIterator<Item = (String, ChatResponse)>,
    ) -> Self {
        Self {
            model_id: model_id.to_owned(),
            recordings: recordings.into_iter().collect(),
            yes_no_recordings: HashMap::new(),
        }
    }

    /// Also answers yes or no questions, from replies keyed by [`yes_no_key`].
    pub(crate) fn with_yes_no(
        mut self,
        recordings: impl IntoIterator<Item = (String, YesNoReply)>,
    ) -> Self {
        self.yes_no_recordings.extend(recordings);
        self
    }
}

impl Backend for Replay {
    fn chat(&self, request: &ChatRequest<'_>) -> Result<ChatResponse, ModelError> {
        let key = request_key(request);
        self.recordings.get(&key).cloned().ok_or(ModelError::NoRecording { key })
    }

    fn ask_yes_no(&self, question: &YesNoQuestion<'_>) -> Result<YesNoReply, ModelError> {
        let key = yes_no_key(question);
        self.yes_no_recordings.get(&key).cloned().ok_or(ModelError::NoRecording { key })
    }

    fn model_id(&self) -> &str {
        &self.model_id
    }
}

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};

    use super::*;
    use crate::model::{AnsweredBy, Probability, Sampling, StopReason, Timings, YesNoAnswer};

    fn request(schema: &Value) -> ChatRequest<'_> {
        ChatRequest {
            system: "system",
            user: "user",
            schema,
            files: None,
            sampling: Sampling {
                temperature: 0.0,
                seed: 0,
                context_tokens: 8192,
                answer_tokens: 2048,
            },
            time_limit: None,
        }
    }

    fn response(content: &str) -> ChatResponse {
        ChatResponse {
            content: content.to_owned(),
            prompt_tokens: 10,
            output_tokens: 2,
            stop: StopReason::Finished,
            answered_by: AnsweredBy::Model(Timings::default()),
        }
    }

    #[test]
    fn replays_a_recorded_response() {
        let schema = json!({"type": "object"});
        let key = request_key(&request(&schema));
        let replay = Replay::new("model@sha256:abc", [(key, response("{}"))]);

        assert_eq!(replay.chat(&request(&schema)).unwrap(), response("{}"));
        assert_eq!(replay.model_id(), "model@sha256:abc");
    }

    #[test]
    fn replays_a_recorded_yes_no_reply_and_reports_a_missing_one() {
        let asked =
            YesNoQuestion { system: "s", user: "u", context_tokens: 8192, time_limit: None };
        let other = YesNoQuestion { user: "other", ..asked };
        let recorded = YesNoReply {
            answer: YesNoAnswer::ProbabilityOfYes(Probability::new(0.9).unwrap()),
            prompt_tokens: 10,
            output_tokens: 1,
            answered_by: AnsweredBy::Model(Timings::default()),
        };
        let replay = Replay::new("model", []).with_yes_no([(yes_no_key(&asked), recorded.clone())]);

        assert_eq!(replay.ask_yes_no(&asked).unwrap(), recorded);
        let error = replay.ask_yes_no(&other).unwrap_err();
        assert!(matches!(&error, ModelError::NoRecording { key } if *key == yes_no_key(&other)));
    }

    #[test]
    fn reports_a_missing_recording_with_its_key() {
        let schema = json!({"type": "object"});
        let replay = Replay::new("model", []);

        let error = replay.chat(&request(&schema)).unwrap_err();

        let expected = request_key(&request(&schema));
        assert!(matches!(&error, ModelError::NoRecording { key } if *key == expected));
        assert!(error.to_string().contains("test fixture is missing"));
    }
}
