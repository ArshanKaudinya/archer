//! Model backends: the Ollama client, the replay backend used by tests and the call cache,
//! for chat and for embeddings.

mod cached;
mod ollama;
mod replay;

use std::path::PathBuf;
use std::time::Duration;

pub(crate) use cached::Cached;
pub(crate) use ollama::with_default_tag;
pub use ollama::{Ollama, OllamaEmbedder};
pub use replay::{Replay, ReplayEmbedder};

/// One prompt sent to a model, with the JSON schema its answer must follow.
#[derive(Debug, Clone, Copy)]
pub struct ChatRequest<'a> {
    /// The system message.
    pub system: &'a str,
    /// The user message.
    pub user: &'a str,
    /// The JSON schema the model's answer is constrained to.
    pub schema: &'a serde_json::Value,
    /// How the model samples its answer.
    pub sampling: Sampling,
    /// The most time the call may take, when that is less than the backend's own time limit;
    /// `None` for the backend's own. It is not part of the request's identity.
    pub time_limit: Option<Duration>,
}

/// Sampling settings for one request.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Sampling {
    /// Sampling temperature; 0.0 is the most deterministic.
    pub temperature: f32,
    /// Random seed, so that equal requests give equal answers.
    pub seed: u64,
    /// Size of the context window in tokens.
    pub context_tokens: u32,
    /// The most tokens the answer may take. The model is stopped there, so an answer stuck
    /// in a loop ends quickly.
    pub answer_tokens: u32,
}

impl Default for Sampling {
    fn default() -> Self {
        Self { temperature: 0.0, seed: 0, context_tokens: 8192, answer_tokens: 2048 }
    }
}

/// A model's answer and what it cost.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChatResponse {
    /// The answer text, which should be JSON matching the request's schema.
    pub content: String,
    /// Tokens the model read.
    pub prompt_tokens: u32,
    /// Tokens the model wrote.
    pub output_tokens: u32,
    /// Why the model stopped writing.
    pub stop: StopReason,
    /// Whether the model wrote the answer now, or the call cache kept it from earlier.
    pub answered_by: AnsweredBy,
}

/// What gave an answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AnsweredBy {
    /// The model, in the time the server reported.
    Model(Timings),
    /// The call cache, which kept the model's earlier answer to the same request. Its token
    /// counts are those of that answer.
    Cache,
}

/// Why a model stopped writing its answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StopReason {
    /// The model ended the answer itself.
    Finished,
    /// The answer reached [`Sampling::answer_tokens`] or filled the context window, so it is
    /// cut off.
    TokenLimit,
}

/// How long the model server spent on one answer. A time it did not report is `None`, never
/// zero, so the default reports nothing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Timings {
    /// Loading the model into memory.
    pub load: Option<Duration>,
    /// Reading the prompt.
    pub prompt: Option<Duration>,
    /// Writing the answer.
    pub output: Option<Duration>,
}

/// Something that answers a prompt with structured JSON.
pub trait Backend: Send + Sync {
    /// Sends one request and waits for the whole answer. Never retries.
    ///
    /// # Errors
    ///
    /// Returns a [`ModelError`] saying why no answer was obtained.
    fn chat(&self, request: &ChatRequest<'_>) -> Result<ChatResponse, ModelError>;

    /// The answer to `request` the backend already holds, as a cache does, without asking
    /// the model; `None` for a backend that holds none.
    fn kept_answer(&self, _request: &ChatRequest<'_>) -> Option<ChatResponse> {
        None
    }

    /// The exact model that answers, as stored with each finding,
    /// for example `qwen2.5-coder:14b@sha256:…`.
    fn model_id(&self) -> &str;
}

/// Something that turns texts into vectors whose closeness reflects closeness of meaning.
///
/// Separate from [`Backend`], because it is another model, called another way.
pub trait Embedder: Send + Sync {
    /// The vectors of `texts`, one per text and in their order.
    ///
    /// # Errors
    ///
    /// Returns a [`ModelError`] saying why no vectors were obtained.
    fn embed(&self, texts: &[&str]) -> Result<Embeddings, ModelError>;

    /// The exact model that embeds, as stored with each cached vector,
    /// for example `nomic-embed-text:latest@sha256:…`.
    fn model_id(&self) -> &str;
}

/// Vectors from an [`Embedder`]: all of the same nonzero length, every value finite.
#[derive(Debug, Clone, PartialEq)]
pub struct Embeddings(Vec<Vec<f32>>);

impl Embeddings {
    /// Checks that `vectors` are the embeddings of `inputs` texts.
    pub(crate) fn new(vectors: Vec<Vec<f32>>, inputs: usize) -> Result<Self, ModelError> {
        let invalid = |detail: String| Err(ModelError::InvalidResponse { detail });
        if vectors.len() != inputs {
            return invalid(format!("{} embeddings came back for {inputs} texts", vectors.len()));
        }
        let length = vectors.first().map_or(0, Vec::len);
        for (index, vector) in vectors.iter().enumerate() {
            if vector.is_empty() {
                return invalid(format!("embedding {index} is empty"));
            }
            if vector.len() != length {
                return invalid(format!(
                    "embedding {index} has {} values, but embedding 0 has {length}",
                    vector.len()
                ));
            }
            if vector.iter().any(|value| !value.is_finite()) {
                return invalid(format!("embedding {index} holds a value that is not finite"));
            }
        }
        Ok(Self(vectors))
    }

    /// The vectors, in the order of the texts.
    #[must_use]
    pub fn into_vectors(self) -> Vec<Vec<f32>> {
        self.0
    }
}

/// Why a model backend could not produce an answer.
#[derive(Debug, thiserror::Error)]
pub enum ModelError {
    /// The model server URL cannot be used.
    #[error(
        "model server URL `{url}` is not supported: {reason}; use a local address such as http://127.0.0.1:11434"
    )]
    InvalidUrl {
        /// The URL as given.
        url: String,
        /// What is wrong with it.
        reason: &'static str,
    },
    /// Nothing accepted a connection at the model server URL.
    #[error(
        "cannot connect to the model server at {url}: is Ollama running? Start it with `ollama serve`"
    )]
    Unreachable {
        /// The model server URL.
        url: String,
    },
    /// The connection to the model server broke during a request.
    #[error("the connection to the model server at {url} failed: {detail}")]
    Transport {
        /// The model server URL.
        url: String,
        /// What the network layer reported.
        detail: String,
    },
    /// The model is not installed on the server.
    #[error("model `{model}` is not installed in Ollama: run `ollama pull {model}`")]
    ModelNotFound {
        /// The model name as requested.
        model: String,
    },
    /// The server did not answer in time.
    #[error(
        "the model server did not answer within {after:?}: the model may still be loading, or the timeout is too short for it"
    )]
    Timeout {
        /// The time limit that was exceeded.
        after: Duration,
    },
    /// The server answered with an unexpected HTTP status.
    #[error("the model server answered with HTTP status {status}: {body}")]
    Http {
        /// The HTTP status code.
        status: u16,
        /// The start of the response body.
        body: String,
    },
    /// The server's answer could not be read.
    #[error("the model server sent a response Archer cannot read: {detail}")]
    InvalidResponse {
        /// What was wrong with it.
        detail: String,
    },
    /// The replay backend has no recording for a request.
    #[error(
        "no recorded model response for request key {key}: a test fixture is missing; record one for this request"
    )]
    NoRecording {
        /// The request's [`request_key`], or for an embedding, the blake3 of the text.
        key: String,
    },
    /// A replay fixture could not be read from disk.
    #[error("cannot read replay fixture {path}: {source}")]
    FixtureIo {
        /// The file or directory that failed.
        path: PathBuf,
        /// The underlying error.
        source: std::io::Error,
    },
    /// A replay fixture file is not a valid recording.
    #[error("replay fixture {path} is invalid: {detail}")]
    InvalidFixture {
        /// The fixture file, or the directory when the problem spans files.
        path: PathBuf,
        /// What is wrong with it.
        detail: String,
    },
}

impl ModelError {
    /// Whether asking the same again later may succeed, rather than fail the same way.
    pub(crate) fn may_pass(&self) -> bool {
        match self {
            ModelError::Unreachable { .. }
            | ModelError::Transport { .. }
            | ModelError::Timeout { .. }
            // The user may still pull the model.
            | ModelError::ModelNotFound { .. } => true,
            // A server error or rate limit may pass; any other status repeats for the same
            // request.
            ModelError::Http { status, .. } => *status == 429 || *status >= 500,
            ModelError::InvalidResponse { .. }
            // The replay backend answers the same request the same way.
            | ModelError::NoRecording { .. }
            // A backend's URL and fixtures do not change while it runs.
            | ModelError::InvalidUrl { .. }
            | ModelError::FixtureIo { .. }
            | ModelError::InvalidFixture { .. } => false,
        }
    }
}

/// The identity of a request, used to key recorded responses.
///
/// This is a fixture format: replay recordings are stored under this key, so any change to
/// the encoding below invalidates every recording. Bump the domain tag when changing it.
#[must_use]
pub fn request_key(request: &ChatRequest<'_>) -> String {
    let schema = canonical_json(request.schema).to_string();
    let mut hasher = blake3::Hasher::new();
    hasher.update(b"archer.request_key.v2\0");
    for field in [request.system.as_bytes(), request.user.as_bytes(), schema.as_bytes()] {
        hasher.update(&(field.len() as u64).to_le_bytes());
        hasher.update(field);
    }
    hasher.update(&request.sampling.temperature.to_bits().to_le_bytes());
    hasher.update(&request.sampling.seed.to_le_bytes());
    hasher.update(&request.sampling.context_tokens.to_le_bytes());
    hasher.update(&request.sampling.answer_tokens.to_le_bytes());
    hasher.finalize().to_hex().to_string()
}

/// Rebuilds objects with sorted keys, so the encoding does not depend on whether
/// `serde_json`'s `preserve_order` feature is enabled somewhere in the build.
fn canonical_json(value: &serde_json::Value) -> serde_json::Value {
    match value {
        serde_json::Value::Object(map) => {
            let mut entries: Vec<_> = map.iter().collect();
            entries.sort_by_key(|(key, _)| *key);
            serde_json::Value::Object(
                entries
                    .into_iter()
                    .map(|(key, value)| (key.clone(), canonical_json(value)))
                    .collect(),
            )
        }
        serde_json::Value::Array(items) => {
            serde_json::Value::Array(items.iter().map(canonical_json).collect())
        }
        scalar => scalar.clone(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn key_of(system: &str, user: &str, schema: &serde_json::Value, sampling: Sampling) -> String {
        request_key(&ChatRequest { system, user, schema, sampling, time_limit: None })
    }

    #[test]
    fn request_key_is_equal_for_equal_inputs() {
        let schema = json!({"type": "object"});
        let first = key_of("sys", "user", &schema, Sampling::default());
        let second = key_of("sys", "user", &schema.clone(), Sampling::default());
        assert_eq!(first, second);
    }

    #[test]
    fn request_key_changes_when_any_input_changes() {
        let schema = json!({"type": "object"});
        let base = key_of("sys", "user", &schema, Sampling::default());
        let variants = [
            key_of("sys2", "user", &schema, Sampling::default()),
            key_of("sys", "user2", &schema, Sampling::default()),
            key_of("sys", "user", &json!({"type": "array"}), Sampling::default()),
            key_of("sys", "user", &schema, Sampling { temperature: 0.5, ..Sampling::default() }),
            key_of("sys", "user", &schema, Sampling { seed: 1, ..Sampling::default() }),
            key_of(
                "sys",
                "user",
                &schema,
                Sampling { context_tokens: 4096, ..Sampling::default() },
            ),
            key_of("sys", "user", &schema, Sampling { answer_tokens: 1024, ..Sampling::default() }),
        ];
        for variant in variants {
            assert_ne!(base, variant);
        }
    }

    #[test]
    fn request_key_encoding_is_pinned() {
        let schema = json!({"type": "object", "required": ["findings"]});
        let key = key_of("You review code.", "Review this diff.", &schema, Sampling::default());
        // If this fails, every recorded fixture is invalidated: re-record them and bump the tag.
        assert_eq!(key, "68f89317d7bc6f2020eb78fb0a67fe6bebd6e028ba05fdbb6f865dd683a0c261");
    }

    #[test]
    fn request_key_ignores_the_time_limit() {
        let schema = json!({});
        let request = |time_limit| ChatRequest {
            system: "s",
            user: "u",
            schema: &schema,
            sampling: Sampling::default(),
            time_limit,
        };
        assert_eq!(
            request_key(&request(None)),
            request_key(&request(Some(Duration::from_secs(12))))
        );
    }

    #[test]
    fn request_key_keeps_field_boundaries() {
        let schema = json!({});
        assert_ne!(
            key_of("ab", "c", &schema, Sampling::default()),
            key_of("a", "bc", &schema, Sampling::default()),
        );
    }

    #[test]
    fn request_key_ignores_schema_key_order() {
        let mut forward = serde_json::Map::new();
        forward.insert("a".into(), json!(1));
        forward.insert("b".into(), json!({"y": 2, "x": 3}));
        let mut backward = serde_json::Map::new();
        backward.insert("b".into(), json!({"x": 3, "y": 2}));
        backward.insert("a".into(), json!(1));
        assert_eq!(
            key_of("s", "u", &forward.into(), Sampling::default()),
            key_of("s", "u", &backward.into(), Sampling::default()),
        );
    }

    #[test]
    fn embeddings_of_equal_nonzero_length_and_finite_values_are_accepted() {
        let vectors = vec![vec![0.5, -1.0], vec![0.0, 2.0]];
        let embeddings = Embeddings::new(vectors.clone(), 2).unwrap();
        assert_eq!(embeddings.into_vectors(), vectors);
        assert_eq!(Embeddings::new(Vec::new(), 0).unwrap().into_vectors(), Vec::<Vec<f32>>::new());
    }

    #[test]
    fn embeddings_are_rejected_when_malformed() {
        let cases = [
            (vec![vec![1.0]], 2, "fewer vectors than texts"),
            (vec![vec![1.0], vec![1.0]], 1, "more vectors than texts"),
            (vec![vec![]], 1, "an empty vector"),
            (vec![vec![], vec![]], 2, "all vectors empty"),
            (vec![vec![1.0, 2.0], vec![1.0]], 2, "unequal lengths"),
            (vec![vec![1.0], vec![f32::NAN]], 2, "NaN"),
            (vec![vec![f32::INFINITY]], 1, "infinity"),
        ];
        for (vectors, inputs, case) in cases {
            let error = Embeddings::new(vectors, inputs).unwrap_err();
            assert!(matches!(error, ModelError::InvalidResponse { .. }), "{case}: {error}");
        }
    }

    #[test]
    fn sampling_defaults_are_deterministic() {
        assert_eq!(
            Sampling::default(),
            Sampling { temperature: 0.0, seed: 0, context_tokens: 8192, answer_tokens: 2048 }
        );
    }
}
