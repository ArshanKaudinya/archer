use std::collections::HashMap;
use std::collections::hash_map::Entry;
use std::fs;
use std::path::{Path, PathBuf};

use serde::Deserialize;

use super::{
    AnsweredBy, Backend, ChatRequest, ChatResponse, Embedder, Embeddings, ModelError, StopReason,
    Timings, request_key,
};

const FIXTURE_VERSION: u32 = 1;

/// A backend that answers from recorded responses and never touches the network.
#[derive(Debug, Clone)]
pub struct Replay {
    model_id: String,
    recordings: HashMap<String, ChatResponse>,
}

impl Replay {
    /// Creates a replay backend from responses keyed by [`request_key`].
    pub fn new(
        model_id: &str,
        recordings: impl IntoIterator<Item = (String, ChatResponse)>,
    ) -> Self {
        Self { model_id: model_id.to_owned(), recordings: recordings.into_iter().collect() }
    }

    /// Loads every `*.json` recording in `dir`.
    ///
    /// Each file holds `{"v": 1, "model": …, "key": …, "response": {"content": …,
    /// "prompt_tokens": …, "output_tokens": …}}`, and `"stop": "token_limit"` in the response
    /// when the answer was cut off. All files must name the same model. A recording keeps what
    /// the model said, not how long it took, so replayed answers report no timings.
    ///
    /// # Errors
    ///
    /// Fails if the directory or a file cannot be read, a file is not a valid recording,
    /// two files record the same key, the files disagree on the model, or there are none.
    pub fn from_dir(dir: &Path) -> Result<Self, ModelError> {
        let io_error = |path: &Path| {
            let path = path.to_owned();
            move |source| ModelError::FixtureIo { path, source }
        };
        let mut paths = Vec::new();
        for entry in fs::read_dir(dir).map_err(io_error(dir))? {
            let path = entry.map_err(io_error(dir))?.path();
            if path.extension().is_some_and(|extension| extension == "json") {
                paths.push(path);
            }
        }
        paths.sort();

        let mut model_id: Option<String> = None;
        let mut recordings = HashMap::new();
        for path in paths {
            let text = fs::read_to_string(&path).map_err(io_error(&path))?;
            let fixture: Fixture =
                serde_json::from_str(&text).map_err(|error| invalid(&path, error.to_string()))?;
            if fixture.v != FIXTURE_VERSION {
                return Err(invalid(
                    &path,
                    format!("version {} is not supported; expected {FIXTURE_VERSION}", fixture.v),
                ));
            }
            if !is_request_key(&fixture.key) {
                return Err(invalid(
                    &path,
                    format!("key `{}` is not 64 lowercase hex characters", fixture.key),
                ));
            }
            match &model_id {
                Some(expected) if *expected != fixture.model => {
                    return Err(invalid(
                        &path,
                        format!(
                            "model `{}` differs from `{expected}` in the other fixtures",
                            fixture.model
                        ),
                    ));
                }
                Some(_) => {}
                None => model_id = Some(fixture.model),
            }
            match recordings.entry(fixture.key) {
                Entry::Occupied(entry) => {
                    return Err(invalid(
                        &path,
                        format!("key {} is recorded in another fixture too", entry.key()),
                    ));
                }
                Entry::Vacant(entry) => {
                    entry.insert(fixture.response.into());
                }
            }
        }
        let model_id = model_id
            .ok_or_else(|| invalid(dir, "the directory holds no *.json fixtures".into()))?;
        Ok(Self { model_id, recordings })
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

/// An embedder that answers from vectors given per text, so tests set similarity exactly.
#[derive(Debug, Clone)]
pub struct ReplayEmbedder {
    model_id: String,
    vectors: HashMap<String, Vec<f32>>,
}

impl ReplayEmbedder {
    /// Creates a replay embedder that gives each text in `vectors` its vector.
    pub fn new(model_id: &str, vectors: impl IntoIterator<Item = (String, Vec<f32>)>) -> Self {
        Self { model_id: model_id.to_owned(), vectors: vectors.into_iter().collect() }
    }
}

impl Embedder for ReplayEmbedder {
    fn embed(&self, texts: &[&str]) -> Result<Embeddings, ModelError> {
        let vectors = texts
            .iter()
            .map(|text| {
                self.vectors.get(*text).cloned().ok_or_else(|| ModelError::NoRecording {
                    key: blake3::hash(text.as_bytes()).to_hex().to_string(),
                })
            })
            .collect::<Result<_, _>>()?;
        Embeddings::new(vectors, texts.len())
    }

    fn model_id(&self) -> &str {
        &self.model_id
    }
}

fn is_request_key(key: &str) -> bool {
    key.len() == 64 && key.bytes().all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
}

fn invalid(path: &Path, detail: String) -> ModelError {
    ModelError::InvalidFixture { path: PathBuf::from(path), detail }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Fixture {
    v: u32,
    model: String,
    key: String,
    response: RecordedResponse,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RecordedResponse {
    content: String,
    prompt_tokens: u32,
    output_tokens: u32,
    #[serde(default)]
    stop: RecordedStop,
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "snake_case")]
enum RecordedStop {
    #[default]
    Finished,
    TokenLimit,
}

impl From<RecordedResponse> for ChatResponse {
    fn from(recorded: RecordedResponse) -> Self {
        Self {
            content: recorded.content,
            prompt_tokens: recorded.prompt_tokens,
            output_tokens: recorded.output_tokens,
            stop: match recorded.stop {
                RecordedStop::Finished => StopReason::Finished,
                RecordedStop::TokenLimit => StopReason::TokenLimit,
            },
            answered_by: AnsweredBy::Model(Timings::default()),
        }
    }
}

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};

    use super::*;
    use crate::model::Sampling;

    fn request(schema: &Value) -> ChatRequest<'_> {
        ChatRequest {
            system: "system",
            user: "user",
            schema,
            sampling: Sampling::default(),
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

    fn write_fixture(dir: &Path, name: &str, model: &str, key: &str, content: &str) {
        let fixture = json!({
            "v": 1,
            "model": model,
            "key": key,
            "response": {"content": content, "prompt_tokens": 10, "output_tokens": 2}
        });
        fs::write(dir.join(name), fixture.to_string()).unwrap();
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

    #[test]
    fn loads_recordings_from_a_directory() {
        let dir = tempfile::tempdir().unwrap();
        let schema = json!({"type": "object"});
        let key = request_key(&request(&schema));
        write_fixture(dir.path(), "hit.json", "model@sha256:abc", &key, "{\"a\":1}");
        write_fixture(dir.path(), "other.json", "model@sha256:abc", &"b".repeat(64), "{}");
        fs::write(dir.path().join("notes.txt"), "not a fixture").unwrap();

        let replay = Replay::from_dir(dir.path()).unwrap();

        assert_eq!(replay.model_id(), "model@sha256:abc");
        assert_eq!(replay.chat(&request(&schema)).unwrap(), response("{\"a\":1}"));
    }

    #[test]
    fn loads_an_answer_recorded_as_cut_off() {
        let dir = tempfile::tempdir().unwrap();
        let schema = json!({"type": "object"});
        let key = request_key(&request(&schema));
        let fixture = json!({
            "v": 1,
            "model": "model",
            "key": key,
            "response": {"content": "{\"a\":", "prompt_tokens": 10, "output_tokens": 2048, "stop": "token_limit"}
        });
        fs::write(dir.path().join("cut.json"), fixture.to_string()).unwrap();

        let replay = Replay::from_dir(dir.path()).unwrap();

        let response = replay.chat(&request(&schema)).unwrap();
        assert_eq!(response.stop, StopReason::TokenLimit);
        assert_eq!(response.answered_by, AnsweredBy::Model(Timings::default()));
    }

    #[test]
    fn rejects_fixtures_that_disagree_on_the_model() {
        let dir = tempfile::tempdir().unwrap();
        write_fixture(dir.path(), "a.json", "one", &"1".repeat(64), "{}");
        write_fixture(dir.path(), "b.json", "two", &"2".repeat(64), "{}");

        let error = Replay::from_dir(dir.path()).unwrap_err();

        assert!(matches!(error, ModelError::InvalidFixture { .. }), "{error}");
    }

    #[test]
    fn rejects_a_duplicate_key() {
        let dir = tempfile::tempdir().unwrap();
        write_fixture(dir.path(), "a.json", "model", &"c".repeat(64), "{}");
        write_fixture(dir.path(), "b.json", "model", &"c".repeat(64), "{}");

        let error = Replay::from_dir(dir.path()).unwrap_err();

        assert!(matches!(error, ModelError::InvalidFixture { .. }), "{error}");
    }

    #[test]
    fn rejects_an_unsupported_version_an_unknown_field_or_an_unknown_stop() {
        for fixture in [
            json!({"v": 2, "model": "m", "key": "d".repeat(64), "response": {"content": "", "prompt_tokens": 0, "output_tokens": 0}}),
            json!({"v": 1, "model": "m", "key": "d".repeat(64), "extra": true, "response": {"content": "", "prompt_tokens": 0, "output_tokens": 0}}),
            json!({"v": 1, "model": "m", "key": "d".repeat(64), "response": {"content": "", "prompt_tokens": 0, "output_tokens": 0, "stop": "length"}}),
        ] {
            let dir = tempfile::tempdir().unwrap();
            fs::write(dir.path().join("f.json"), fixture.to_string()).unwrap();

            let error = Replay::from_dir(dir.path()).unwrap_err();

            assert!(matches!(error, ModelError::InvalidFixture { .. }), "{error}");
        }
    }

    #[test]
    fn rejects_a_key_that_is_not_a_request_key() {
        for key in ["short".to_owned(), "A".repeat(64), "g".repeat(64), "a".repeat(65)] {
            let dir = tempfile::tempdir().unwrap();
            write_fixture(dir.path(), "f.json", "model", &key, "{}");

            let error = Replay::from_dir(dir.path()).unwrap_err();

            assert!(matches!(error, ModelError::InvalidFixture { .. }), "{key}: {error}");
        }
    }

    #[test]
    fn rejects_a_directory_without_fixtures() {
        let dir = tempfile::tempdir().unwrap();

        let error = Replay::from_dir(dir.path()).unwrap_err();

        assert!(matches!(error, ModelError::InvalidFixture { .. }), "{error}");
    }

    #[test]
    fn embeds_each_text_with_its_given_vector_in_order() {
        let embedder = ReplayEmbedder::new(
            "embed@sha256:abc",
            [("a".to_owned(), vec![1.0, 0.0]), ("b".to_owned(), vec![0.0, 1.0])],
        );

        let vectors = embedder.embed(&["b", "a", "b"]).unwrap().into_vectors();

        assert_eq!(vectors, [vec![0.0, 1.0], vec![1.0, 0.0], vec![0.0, 1.0]]);
        assert_eq!(embedder.model_id(), "embed@sha256:abc");
    }

    #[test]
    fn reports_a_text_without_a_vector_by_its_hash() {
        let embedder = ReplayEmbedder::new("embed", [("a".to_owned(), vec![1.0])]);

        let error = embedder.embed(&["a", "unknown"]).unwrap_err();

        let expected = blake3::hash(b"unknown").to_hex().to_string();
        assert!(matches!(&error, ModelError::NoRecording { key } if *key == expected), "{error}");
    }

    #[test]
    fn given_vectors_are_validated_like_a_server_answer() {
        let embedder = ReplayEmbedder::new(
            "embed",
            [("a".to_owned(), vec![1.0, 0.0]), ("b".to_owned(), vec![1.0])],
        );

        let error = embedder.embed(&["a", "b"]).unwrap_err();

        assert!(matches!(error, ModelError::InvalidResponse { .. }), "{error}");
    }

    #[test]
    fn reports_a_missing_directory() {
        let dir = tempfile::tempdir().unwrap();

        let error = Replay::from_dir(&dir.path().join("absent")).unwrap_err();

        assert!(matches!(error, ModelError::FixtureIo { .. }), "{error}");
    }
}
