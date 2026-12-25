//! Model backends: the Ollama client and the call cache, for chat and for embeddings, and
//! the replay backends that tests use, behind the `test-support` feature outside this crate.

mod cached;
mod hosted;
mod ollama;
#[cfg(test)]
mod replay;
#[cfg(any(test, feature = "test-support"))]
mod replay_embedder;

use std::ffi::OsStr;
use std::path::Path;
use std::time::Duration;

pub(crate) use cached::Cached;
use ollama::Ollama;
pub(crate) use ollama::{OllamaEmbedder, with_default_tag};
#[cfg(test)]
pub(crate) use replay::Replay;
#[cfg(any(test, feature = "test-support"))]
pub use replay_embedder::ReplayEmbedder;

use crate::checkout::Checkout;
use crate::config::ModelConfig;
pub use crate::hosted::{HostedError, Provider};

/// One prompt sent to a model, with the JSON schema its answer must follow.
#[derive(Debug, Clone, Copy)]
pub struct ChatRequest<'a> {
    /// The system message.
    pub(crate) system: &'a str,
    /// The user message.
    pub(crate) user: &'a str,
    /// The JSON schema the model's answer is constrained to.
    pub(crate) schema: &'a serde_json::Value,
    /// The files the model may read before it answers, if any. Only a hosted model can.
    pub(crate) files: Option<&'a Checkout>,
    /// How the model samples its answer.
    pub(crate) sampling: Sampling,
    /// The most time the call may take, when that is less than the backend's own time limit;
    /// `None` for the backend's own. It is not part of the request's identity.
    pub(crate) time_limit: Option<Duration>,
}

/// Sampling settings for one request.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct Sampling {
    /// Sampling temperature; 0.0 is the most deterministic.
    pub(crate) temperature: f32,
    /// Random seed, so that equal requests give equal answers.
    pub(crate) seed: u64,
    /// Size of the context window in tokens.
    pub(crate) context_tokens: u32,
    /// The most tokens the answer may take. The model is stopped there, so an answer stuck
    /// in a loop ends quickly.
    pub(crate) answer_tokens: u32,
}

/// A model's answer and what it cost.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChatResponse {
    /// The answer text, which should be JSON matching the request's schema.
    pub(crate) content: String,
    /// Tokens the model read.
    pub(crate) prompt_tokens: u32,
    /// Tokens the model wrote.
    pub(crate) output_tokens: u32,
    /// Why the model stopped writing.
    pub(crate) stop: StopReason,
    /// Whether the model wrote the answer now, or the call cache kept it from earlier.
    pub(crate) answered_by: AnsweredBy,
}

/// One prompt that ends in a question whose answer is the single word yes or no. The model
/// writes one token, and what comes back is how probable it found yes, not the word.
#[derive(Debug, Clone, Copy)]
pub struct YesNoQuestion<'a> {
    /// The system message.
    pub(crate) system: &'a str,
    /// The user message.
    pub(crate) user: &'a str,
    /// Size of the context window in tokens. Ollama reloads the model when it differs from
    /// the last call's.
    pub(crate) context_tokens: u32,
    /// As [`ChatRequest::time_limit`].
    pub(crate) time_limit: Option<Duration>,
}

/// What came back for a [`YesNoQuestion`] and what it cost. It has no [`StopReason`]: the
/// one token it takes is the whole answer.
#[derive(Debug, Clone, PartialEq)]
pub struct YesNoReply {
    /// The model's answer.
    pub(crate) answer: YesNoAnswer,
    /// Tokens the model read. A prompt that was cut shows here as it does in
    /// [`ChatResponse::prompt_tokens`], if compared with the same room for an answer: a
    /// prompt that lost its system message falls short of the window by more than one token.
    pub(crate) prompt_tokens: u32,
    /// Tokens the model wrote.
    pub(crate) output_tokens: u32,
    /// Whether the model answered now, or the call cache kept the answer from earlier.
    pub(crate) answered_by: AnsweredBy,
}

/// How a model answered a [`YesNoQuestion`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) enum YesNoAnswer {
    /// The probability of yes, out of yes and no alone.
    ProbabilityOfYes(Probability),
    /// Neither yes nor no was among the tokens the model found most probable, or it answered
    /// nothing.
    Neither,
    /// The server did not say how probable the token it answered was, as an older one does
    /// not.
    NoLogprobs,
}

/// A number from 0 to 1.
#[derive(Debug, Clone, Copy, PartialEq, PartialOrd)]
pub(crate) struct Probability(f64);

impl Probability {
    /// `value` as a probability, or `None` when it is not from 0 to 1.
    pub(crate) fn new(value: f64) -> Option<Self> {
        (0.0..=1.0).contains(&value).then_some(Self(value))
    }

    pub(crate) fn get(self) -> f64 {
        self.0
    }
}

/// What gave an answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum AnsweredBy {
    /// The model, in the time the server reported.
    Model(Timings),
    /// A hosted model, which does not say how long it took.
    Hosted {
        /// What it cost, in millionths of a US dollar, when its program said.
        cost_micros: Option<u32>,
    },
    /// The call cache, which kept the model's earlier answer to the same request. Its token
    /// counts are those of that answer.
    Cache,
}

/// Why a model stopped writing its answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum StopReason {
    /// The model ended the answer itself.
    Finished,
    /// The answer reached [`Sampling::answer_tokens`] or filled the context window, so it is
    /// cut off.
    TokenLimit,
}

/// How long the model server spent on one answer. A time it did not report is `None`, never
/// zero, so the default reports nothing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) struct Timings {
    /// Loading the model into memory.
    pub(crate) load: Option<Duration>,
    /// Reading the prompt.
    pub(crate) prompt: Option<Duration>,
    /// Writing the answer.
    pub(crate) output: Option<Duration>,
}

/// Connects to the model `config` reviews with. A hosted one is asked through its provider's
/// program in `search_path` outside the folders of `repository`, which keeps what it needs in a
/// folder of `cache_dir` named for the provider.
///
/// # Errors
///
/// Returns a [`ModelError`] saying why the model cannot be asked now.
pub fn connect(
    config: &ModelConfig,
    search_path: &OsStr,
    repository: &[&Path],
    cache_dir: &Path,
) -> Result<Box<dyn Backend>, ModelError> {
    Ok(match config.provider {
        Some(provider) => {
            let dir = cache_dir.join(provider.as_str());
            let timeout = config.timeout;
            Box::new(hosted::Hosted::connect(provider, search_path, repository, &dir, timeout)?)
        }
        None => Box::new(Ollama::connect(&config.url, &config.name, config.timeout)?),
    })
}

/// Something that answers a prompt with structured JSON, or a question with yes or no.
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

    /// Asks one yes or no question and waits for the answer. Never retries. A backend that
    /// cannot say how probable its answer was keeps this default, which refuses.
    ///
    /// # Errors
    ///
    /// Returns a [`ModelError`] saying why no answer was obtained.
    fn ask_yes_no(&self, _question: &YesNoQuestion<'_>) -> Result<YesNoReply, ModelError> {
        Err(ModelError::YesNoUnsupported { model: self.model_id().to_owned() })
    }

    /// As [`Backend::kept_answer`], for a yes or no question.
    fn kept_yes_no(&self, _question: &YesNoQuestion<'_>) -> Option<YesNoReply> {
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
    pub(crate) fn into_vectors(self) -> Vec<Vec<f32>> {
        self.0
    }
}

/// Why a model backend could not produce an answer.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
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
    /// The hosted model gave no answer.
    #[error(transparent)]
    Hosted(#[from] HostedError),
    /// The backend cannot give the probability of a yes or no answer.
    #[error("model `{model}` cannot be asked how probable a yes or no answer is")]
    YesNoUnsupported {
        /// The exact model.
        model: String,
    },
    /// A replay backend has no recording for a request.
    #[cfg(any(test, feature = "test-support"))]
    #[error(
        "no recorded model response for request key {key}: a test fixture is missing; record one for this request"
    )]
    NoRecording {
        /// The request's [`request_key`], the question's [`yes_no_key`], or for an embedding, the blake3 of the text.
        key: String,
    },
}

impl ModelError {
    /// The shell command that makes the model usable again, when one does. It is not escaped.
    #[must_use]
    pub fn remedy(&self) -> Option<String> {
        match self {
            ModelError::Unreachable { .. } => Some("ollama serve".to_owned()),
            ModelError::ModelNotFound { model } => Some(format!("ollama pull {model}")),
            _ => None,
        }
    }

    /// Whether the model was stopped before it answered.
    pub(crate) fn is_timeout(&self) -> bool {
        matches!(
            self,
            ModelError::Timeout { .. } | ModelError::Hosted(HostedError::TimedOut { .. })
        )
    }

    /// Whether asking the same again later may succeed, rather than fail the same way.
    pub(crate) fn may_pass(&self) -> bool {
        match self {
            ModelError::Unreachable { .. }
            | ModelError::Transport { .. }
            | ModelError::Timeout { .. }
            // The user may still pull the model.
            | ModelError::ModelNotFound { .. }
            // The user may sign in or a usage limit pass, and the same question can get
            // another answer.
            | ModelError::Hosted(_) => true,
            // A server error or rate limit may pass; any other status repeats for the same
            // request.
            ModelError::Http { status, .. } => *status == 429 || *status >= 500,
            ModelError::InvalidResponse { .. }
            | ModelError::YesNoUnsupported { .. }
            // A backend's URL does not change while it runs.
            | ModelError::InvalidUrl { .. } => false,
            // A replay backend answers the same request the same way.
            #[cfg(any(test, feature = "test-support"))]
            ModelError::NoRecording { .. } => false,
        }
    }
}

/// The identity of a request, used to key recorded responses.
///
/// The call cache stores answers under this key, so any change to the encoding below
/// invalidates every cached answer. Bump the domain tag when changing it.
#[must_use]
pub(crate) fn request_key(request: &ChatRequest<'_>) -> String {
    let schema = canonical_json(request.schema).to_string();
    let mut hasher = blake3::Hasher::new();
    hasher.update(b"archer.request_key.v2\0");
    for field in [request.system, request.user, &schema] {
        hash_with_length(&mut hasher, field);
    }
    hasher.update(&request.sampling.temperature.to_bits().to_le_bytes());
    hasher.update(&request.sampling.seed.to_le_bytes());
    hasher.update(&request.sampling.context_tokens.to_le_bytes());
    hasher.update(&request.sampling.answer_tokens.to_le_bytes());
    if let Some(files) = request.files {
        hash_with_length(&mut hasher, files.revision());
    }
    hasher.finalize().to_hex().to_string()
}

/// The identity of a yes or no question, as [`request_key`] is of a request. Its own domain
/// tag keeps the two apart.
///
/// The call cache stores the probability under this key, so bump the tag when changing the
/// encoding below, what the backend sends for a question, or how it computes the probability.
#[must_use]
pub(crate) fn yes_no_key(question: &YesNoQuestion<'_>) -> String {
    let mut hasher = blake3::Hasher::new();
    hasher.update(b"archer.yes_no_key.v1\0");
    hash_with_length(&mut hasher, question.system);
    hash_with_length(&mut hasher, question.user);
    hasher.update(&question.context_tokens.to_le_bytes());
    hasher.finalize().to_hex().to_string()
}

/// Hashes `field` after its length, so that no two lists of fields hash the same bytes.
fn hash_with_length(hasher: &mut blake3::Hasher, field: &str) {
    hasher.update(&(field.len() as u64).to_le_bytes());
    hasher.update(field.as_bytes());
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

    const SAMPLING: Sampling =
        Sampling { temperature: 0.0, seed: 0, context_tokens: 8192, answer_tokens: 2048 };

    fn key_of(system: &str, user: &str, schema: &serde_json::Value, sampling: Sampling) -> String {
        request_key(&ChatRequest { system, user, schema, files: None, sampling, time_limit: None })
    }

    #[test]
    fn request_key_is_equal_for_equal_inputs() {
        let schema = json!({"type": "object"});
        let first = key_of("sys", "user", &schema, SAMPLING);
        let second = key_of("sys", "user", &schema.clone(), SAMPLING);
        assert_eq!(first, second);
    }

    #[test]
    fn request_key_changes_when_any_input_changes() {
        let schema = json!({"type": "object"});
        let base = key_of("sys", "user", &schema, SAMPLING);
        let variants = [
            key_of("sys2", "user", &schema, SAMPLING),
            key_of("sys", "user2", &schema, SAMPLING),
            key_of("sys", "user", &json!({"type": "array"}), SAMPLING),
            key_of("sys", "user", &schema, Sampling { temperature: 0.5, ..SAMPLING }),
            key_of("sys", "user", &schema, Sampling { seed: 1, ..SAMPLING }),
            key_of("sys", "user", &schema, Sampling { context_tokens: 4096, ..SAMPLING }),
            key_of("sys", "user", &schema, Sampling { answer_tokens: 1024, ..SAMPLING }),
        ];
        for variant in variants {
            assert_ne!(base, variant);
        }
    }

    #[test]
    fn request_key_encoding_is_pinned() {
        let schema = json!({"type": "object", "required": ["findings"]});
        let key = key_of("You review code.", "Review this diff.", &schema, SAMPLING);
        // If this fails, every cached answer is invalidated: bump the tag.
        assert_eq!(key, "68f89317d7bc6f2020eb78fb0a67fe6bebd6e028ba05fdbb6f865dd683a0c261");
    }

    #[test]
    fn request_key_ignores_the_time_limit() {
        let schema = json!({});
        let request = |time_limit| ChatRequest {
            system: "s",
            user: "u",
            schema: &schema,
            files: None,
            sampling: SAMPLING,
            time_limit,
        };
        assert_eq!(
            request_key(&request(None)),
            request_key(&request(Some(Duration::from_secs(12))))
        );
    }

    #[test]
    fn request_key_tells_apart_the_files_the_model_could_read() {
        let dir = tempfile::TempDir::new().unwrap();
        let schema = json!({});
        let key = |revision: Option<&str>| {
            let files = revision.map(|name| Checkout::empty(dir.path().join(name), name));
            request_key(&ChatRequest {
                system: "s",
                user: "u",
                schema: &schema,
                files: files.as_ref(),
                sampling: SAMPLING,
                time_limit: None,
            })
        };

        assert_eq!(key(Some("a")), key(Some("a")));
        assert_ne!(key(Some("a")), key(Some("b")));
        assert_ne!(key(Some("a")), key(None));
    }

    #[test]
    fn request_key_keeps_field_boundaries() {
        let schema = json!({});
        assert_ne!(key_of("ab", "c", &schema, SAMPLING), key_of("a", "bc", &schema, SAMPLING),);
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
            key_of("s", "u", &forward.into(), SAMPLING),
            key_of("s", "u", &backward.into(), SAMPLING),
        );
    }

    const QUESTION: YesNoQuestion<'_> = YesNoQuestion {
        system: "You review code.",
        user: "Is this a bug?",
        context_tokens: 8192,
        time_limit: None,
    };

    #[test]
    fn yes_no_key_encoding_is_pinned() {
        // If this fails, every cached probability is invalidated: bump the tag.
        assert_eq!(
            yes_no_key(&QUESTION),
            "9f5f036047ec94ab5d52170430676686b8880c35859332a7bb49db0afbc26c88"
        );
    }

    #[test]
    fn yes_no_key_changes_with_every_field_but_the_time_limit() {
        let base = yes_no_key(&QUESTION);
        let others = [
            YesNoQuestion { system: "other", ..QUESTION },
            YesNoQuestion { user: "other", ..QUESTION },
            YesNoQuestion { context_tokens: 4096, ..QUESTION },
            YesNoQuestion { system: "You review code.I", user: "s this a bug?", ..QUESTION },
        ];
        for other in others {
            assert_ne!(base, yes_no_key(&other), "{other:?}");
        }
        let limited = YesNoQuestion { time_limit: Some(Duration::from_secs(12)), ..QUESTION };
        assert_eq!(base, yes_no_key(&limited));
    }

    #[test]
    fn a_probability_is_a_number_from_0_to_1() {
        for value in [0.0, 0.25, 1.0] {
            assert_eq!(Probability::new(value).map(Probability::get), Some(value));
        }
        for value in [-0.1, 1.1, f64::NAN, f64::INFINITY] {
            assert_eq!(Probability::new(value), None, "{value}");
        }
    }

    #[test]
    fn a_backend_without_probabilities_refuses_a_yes_no_question() {
        struct JsonOnly;
        impl Backend for JsonOnly {
            fn chat(&self, _: &ChatRequest<'_>) -> Result<ChatResponse, ModelError> {
                Err(ModelError::InvalidResponse { detail: "not asked".to_owned() })
            }
            fn model_id(&self) -> &'static str {
                "json-only"
            }
        }

        let error = JsonOnly.ask_yes_no(&QUESTION).unwrap_err();

        assert!(matches!(&error, ModelError::YesNoUnsupported { model } if model == "json-only"));
        assert!(!error.may_pass());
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
}
