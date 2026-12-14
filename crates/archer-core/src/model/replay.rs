use std::collections::HashMap;

use super::{Backend, ChatRequest, ChatResponse, ModelError, request_key};

/// A backend that answers from recorded responses and never touches the network.
#[derive(Debug, Clone)]
pub(crate) struct Replay {
    model_id: String,
    recordings: HashMap<String, ChatResponse>,
}

impl Replay {
    /// Creates a replay backend from responses keyed by [`request_key`].
    pub(crate) fn new(
        model_id: &str,
        recordings: impl IntoIterator<Item = (String, ChatResponse)>,
    ) -> Self {
        Self { model_id: model_id.to_owned(), recordings: recordings.into_iter().collect() }
    }
}

impl Backend for Replay {
    fn chat(&self, request: &ChatRequest<'_>) -> Result<ChatResponse, ModelError> {
        let key = request_key(request);
        self.recordings.get(&key).cloned().ok_or(ModelError::NoRecording { key })
    }

    fn model_id(&self) -> &str {
        &self.model_id
    }
}

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};

    use super::*;
    use crate::model::{AnsweredBy, Sampling, StopReason, Timings};

    fn request(schema: &Value) -> ChatRequest<'_> {
        ChatRequest {
            system: "system",
            user: "user",
            schema,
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
    fn reports_a_missing_recording_with_its_key() {
        let schema = json!({"type": "object"});
        let replay = Replay::new("model", []);

        let error = replay.chat(&request(&schema)).unwrap_err();

        let expected = request_key(&request(&schema));
        assert!(matches!(&error, ModelError::NoRecording { key } if *key == expected));
        assert!(error.to_string().contains("test fixture is missing"));
    }
}
