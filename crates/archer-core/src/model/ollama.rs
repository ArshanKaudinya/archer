use std::io::{ErrorKind, Read};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use ureq::http::Response;

use super::{
    AnsweredBy, Backend, ChatRequest, ChatResponse, Embedder, Embeddings, ModelError, Probability,
    StopReason, Timings, YesNoAnswer, YesNoQuestion, YesNoReply,
};

const KEEP_ALIVE: &str = "15m";
const ERROR_BODY_LIMIT: u64 = 2048;
const DONE_REASON_LENGTH: &str = "length";
const EMBED_BATCH: usize = 32;
/// The most Ollama returns.
const TOP_LOGPROBS: u32 = 20;

/// A model served by a local Ollama server.
#[derive(Debug)]
pub struct Ollama {
    server: Server,
    model: String,
    model_id: String,
}

impl Ollama {
    /// Connects to the Ollama server at `base_url` and resolves `model` to its exact digest.
    ///
    /// `timeout` bounds each request from connecting to reading the last byte, and a chat
    /// request's own time limit can only shorten it.
    ///
    /// # Errors
    ///
    /// Fails if the URL is not `http://`, the server cannot be reached, or the model is not
    /// installed.
    pub fn connect(base_url: &str, model: &str, timeout: Duration) -> Result<Self, ModelError> {
        let server = Server::new(base_url, timeout)?;
        let model_id = server
            .installed(model)?
            .ok_or_else(|| ModelError::ModelNotFound { model: model.to_owned() })?;
        Ok(Self { server, model: model.to_owned(), model_id })
    }
}

impl Ollama {
    /// Posts one chat, within `time_limit` when that is less than the server's own.
    fn post_chat<T: for<'de> Deserialize<'de>>(
        &self,
        [system, user]: [&str; 2],
        answer_form: AnswerForm<'_>,
        options: Options,
        time_limit: Option<Duration>,
    ) -> Result<T, ModelError> {
        let body = ChatBody {
            model: &self.model,
            messages: [
                Message { role: "system", content: system },
                Message { role: "user", content: user },
            ],
            stream: false,
            answer_form,
            options,
            keep_alive: KEEP_ALIVE,
        };
        let timeout =
            time_limit.map_or(self.server.timeout, |limit| limit.min(self.server.timeout));
        self.server.post("/api/chat", &body, &self.model, timeout)
    }
}

impl Backend for Ollama {
    fn chat(&self, request: &ChatRequest<'_>) -> Result<ChatResponse, ModelError> {
        let reply: ChatReply = self.post_chat(
            [request.system, request.user],
            AnswerForm::Json { format: request.schema },
            Options {
                temperature: request.sampling.temperature,
                seed: request.sampling.seed,
                num_ctx: request.sampling.context_tokens,
                num_predict: request.sampling.answer_tokens,
            },
            request.time_limit,
        )?;
        let stop = if reply.done_reason.as_deref() == Some(DONE_REASON_LENGTH) {
            StopReason::TokenLimit
        } else {
            StopReason::Finished
        };
        Ok(ChatResponse {
            content: reply.message.content,
            prompt_tokens: reply.cost.prompt_eval_count,
            output_tokens: reply.cost.eval_count,
            stop,
            answered_by: AnsweredBy::Model(reply.cost.timings()),
        })
    }

    fn ask_yes_no(&self, question: &YesNoQuestion<'_>) -> Result<YesNoReply, ModelError> {
        let reply: LogprobsReply = self.post_chat(
            [question.system, question.user],
            AnswerForm::Logprobs { logprobs: true, top_logprobs: TOP_LOGPROBS },
            Options { temperature: 0.0, seed: 0, num_ctx: question.context_tokens, num_predict: 1 },
            question.time_limit,
        )?;
        let top_tokens = reply
            .logprobs
            .as_deref()
            .and_then(<[_]>::first)
            .map_or(&[][..], |first| &first.top_logprobs);
        let answer = match (top_tokens, reply.message.content.as_str()) {
            // An answer without a token has no logprobs to report.
            ([], "") => YesNoAnswer::Neither,
            ([], _) => YesNoAnswer::NoLogprobs,
            (top_tokens, _) => yes_no_answer(top_tokens)?,
        };
        Ok(YesNoReply {
            answer,
            prompt_tokens: reply.cost.prompt_eval_count,
            output_tokens: reply.cost.eval_count,
            answered_by: AnsweredBy::Model(reply.cost.timings()),
        })
    }

    fn model_id(&self) -> &str {
        &self.model_id
    }
}

/// The answer in the most probable first tokens of a reply, in which yes and no may each
/// appear in several spellings.
fn yes_no_answer(top_tokens: &[TokenLogprob]) -> Result<YesNoAnswer, ModelError> {
    let invalid = |detail: String| ModelError::InvalidResponse { detail };
    if let Some(TokenLogprob { logprob, .. }) =
        top_tokens.iter().find(|top| !top.logprob.is_finite() || top.logprob > 0.0)
    {
        return Err(invalid(format!("{logprob} is not the logarithm of a probability")));
    }
    let logprobs_of = |word: &str| -> Vec<f64> {
        top_tokens
            .iter()
            .filter(|top| top.token.trim().eq_ignore_ascii_case(word))
            .map(|top| top.logprob)
            .collect()
    };
    let (yes, no) = (logprobs_of("yes"), logprobs_of("no"));
    let Some(largest) = yes.iter().chain(&no).copied().reduce(f64::max) else {
        return Ok(YesNoAnswer::Neither);
    };
    // Taken relative to the largest, so that the sums cannot both round down to zero.
    let sum = |logprobs: &[f64]| logprobs.iter().map(|value| (value - largest).exp()).sum::<f64>();
    let (yes, no) = (sum(&yes), sum(&no));
    Probability::new(yes / (yes + no))
        .map(YesNoAnswer::ProbabilityOfYes)
        .ok_or_else(|| invalid(format!("yes and no weigh {yes} and {no}")))
}

/// An embedding model served by a local Ollama server.
#[derive(Debug)]
pub(crate) struct OllamaEmbedder {
    server: Server,
    model: String,
    model_id: String,
}

impl OllamaEmbedder {
    /// Connects to the Ollama server at `base_url` and resolves `model` to its exact digest,
    /// or returns `None` when `model` is not installed there.
    ///
    /// `lookup_timeout` bounds the lookup of the digest, and `timeout` each request to embed,
    /// from connecting to reading the last byte.
    ///
    /// # Errors
    ///
    /// Fails if the URL is not `http://` or the server cannot be reached or read.
    pub(crate) fn connect(
        base_url: &str,
        model: &str,
        lookup_timeout: Duration,
        timeout: Duration,
    ) -> Result<Option<Self>, ModelError> {
        let Some(model_id) = Server::new(base_url, lookup_timeout)?.installed(model)? else {
            return Ok(None);
        };
        let server = Server::new(base_url, timeout)?;
        Ok(Some(Self { server, model: model.to_owned(), model_id }))
    }
}

impl Embedder for OllamaEmbedder {
    fn embed(&self, texts: &[&str]) -> Result<Embeddings, ModelError> {
        let mut vectors = Vec::with_capacity(texts.len());
        for batch in texts.chunks(EMBED_BATCH) {
            let body = EmbedBody { model: &self.model, input: batch };
            let reply: EmbedReply =
                self.server.post("/api/embed", &body, &self.model, self.server.timeout)?;
            if reply.embeddings.len() != batch.len() {
                return Err(ModelError::InvalidResponse {
                    detail: format!(
                        "{} embeddings came back for {} texts",
                        reply.embeddings.len(),
                        batch.len()
                    ),
                });
            }
            vectors.extend(reply.embeddings);
        }
        Embeddings::new(vectors, texts.len())
    }

    fn model_id(&self) -> &str {
        &self.model_id
    }
}

/// The HTTP connection to one Ollama server.
#[derive(Debug)]
struct Server {
    base_url: BaseUrl,
    timeout: Duration,
    agent: ureq::Agent,
}

impl Server {
    fn new(base_url: &str, timeout: Duration) -> Result<Self, ModelError> {
        let base_url = BaseUrl::parse(base_url)?;
        let agent: ureq::Agent = ureq::Agent::config_builder()
            .timeout_global(Some(timeout))
            .http_status_as_error(false)
            // The server is local: never follow it elsewhere or route through a proxy.
            .max_redirects(0)
            .proxy(None)
            .build()
            .into();
        Ok(Self { base_url, timeout, agent })
    }

    /// The exact id of `model`, such as `qwen2.5-coder:14b@sha256:…`, or `None` when it is
    /// not installed.
    fn installed(&self, model: &str) -> Result<Option<String>, ModelError> {
        let response = self
            .agent
            .get(self.base_url.endpoint("/api/tags"))
            .call()
            .map_err(|error| self.request_error(error, self.timeout))?;
        let tags: Tags = self.read_json(response, self.timeout)?;
        let wanted = with_default_tag(model);
        Ok(tags.models.into_iter().find(|entry| entry.name == wanted || entry.model == wanted).map(
            |installed| {
                let digest = installed.digest.strip_prefix("sha256:").unwrap_or(&installed.digest);
                format!("{wanted}@sha256:{digest}")
            },
        ))
    }

    /// Posts `body` as JSON to `path` within `timeout` and reads the JSON answer, reporting a
    /// 404 that says `model` is not found as [`ModelError::ModelNotFound`].
    fn post<T: for<'de> Deserialize<'de>>(
        &self,
        path: &str,
        body: &impl Serialize,
        model: &str,
        timeout: Duration,
    ) -> Result<T, ModelError> {
        let encoded = serde_json::to_vec(body).map_err(|error| ModelError::InvalidResponse {
            detail: format!("cannot encode the request: {error}"),
        })?;
        let response = self
            .agent
            .post(self.base_url.endpoint(path))
            .config()
            .timeout_global(Some(timeout))
            .build()
            .header("content-type", "application/json")
            .send(&encoded[..])
            .map_err(|error| self.request_error(error, timeout))?;
        self.read_json(response, timeout).map_err(|error| match error {
            ModelError::Http { status: 404, body } if says_model_not_found(&body) => {
                ModelError::ModelNotFound { model: model.to_owned() }
            }
            other => other,
        })
    }

    fn read_json<T: for<'de> Deserialize<'de>>(
        &self,
        mut response: Response<ureq::Body>,
        timeout: Duration,
    ) -> Result<T, ModelError> {
        let status = response.status().as_u16();
        if !response.status().is_success() {
            let mut prefix = Vec::new();
            // The status is the useful part; a partial body is still worth showing.
            let _ = response.body_mut().as_reader().take(ERROR_BODY_LIMIT).read_to_end(&mut prefix);
            let body = String::from_utf8_lossy(&prefix).into_owned();
            return Err(ModelError::Http { status, body });
        }
        let bytes = response
            .body_mut()
            .read_to_vec()
            .map_err(|error| self.request_error(error, timeout))?;
        serde_json::from_slice(&bytes)
            .map_err(|error| ModelError::InvalidResponse { detail: error.to_string() })
    }

    /// `error` of a request made within `timeout`, as a [`ModelError`].
    fn request_error(&self, error: ureq::Error, timeout: Duration) -> ModelError {
        let url = self.base_url.as_str().to_owned();
        let timeout = ModelError::Timeout { after: timeout };
        match error {
            ureq::Error::Timeout(_) => timeout,
            ureq::Error::Io(io) => match io.kind() {
                ErrorKind::TimedOut => timeout,
                ErrorKind::ConnectionRefused => ModelError::Unreachable { url },
                _ => ModelError::Transport { url, detail: io.to_string() },
            },
            ureq::Error::HostNotFound => ModelError::Transport {
                url,
                detail: "the host name did not resolve; check the model server URL".to_owned(),
            },
            ureq::Error::ConnectionFailed => ModelError::Unreachable { url },
            ureq::Error::BadUri(_) => {
                ModelError::InvalidUrl { url, reason: "it is not a valid URL" }
            }
            ureq::Error::Protocol(_) | ureq::Error::BodyExceedsLimit(_) => {
                ModelError::InvalidResponse { detail: error.to_string() }
            }
            other => ModelError::Transport { url, detail: other.to_string() },
        }
    }
}

/// An `http://` server address without a trailing slash.
#[derive(Debug)]
struct BaseUrl(String);

impl BaseUrl {
    fn parse(url: &str) -> Result<Self, ModelError> {
        let invalid = |reason| ModelError::InvalidUrl { url: url.to_owned(), reason };
        let rest = url.strip_prefix("http://").ok_or_else(|| {
            invalid("only http:// is accepted, because the model server is local")
        })?;
        let trimmed = rest.trim_end_matches('/');
        if trimmed.is_empty() {
            return Err(invalid("it has no host"));
        }
        if trimmed.contains(['?', '#']) {
            return Err(invalid("it must not have a query or fragment"));
        }
        Ok(Self(format!("http://{trimmed}")))
    }

    fn as_str(&self) -> &str {
        &self.0
    }

    fn endpoint(&self, path: &str) -> String {
        format!("{}{path}", self.0)
    }
}

fn says_model_not_found(body: &str) -> bool {
    serde_json::from_str::<ErrorReply>(body).is_ok_and(|reply| reply.error.contains("not found"))
}

/// Ollama names an untagged model `<name>:latest`.
pub(crate) fn with_default_tag(model: &str) -> String {
    let last_segment = model.rsplit('/').next().unwrap_or(model);
    if last_segment.contains(':') { model.to_owned() } else { format!("{model}:latest") }
}

#[derive(Serialize)]
struct ChatBody<'a> {
    model: &'a str,
    messages: [Message<'a>; 2],
    stream: bool,
    #[serde(flatten)]
    answer_form: AnswerForm<'a>,
    options: Options,
    keep_alive: &'static str,
}

/// What a chat asks to get back.
#[derive(Serialize)]
#[serde(untagged)]
enum AnswerForm<'a> {
    /// JSON that follows the schema `format`.
    Json { format: &'a serde_json::Value },
    /// The logprobs of the `top_logprobs` most probable tokens at each place.
    Logprobs { logprobs: bool, top_logprobs: u32 },
}

#[derive(Serialize)]
struct Message<'a> {
    role: &'static str,
    content: &'a str,
}

#[derive(Serialize)]
struct Options {
    temperature: f32,
    seed: u64,
    num_ctx: u32,
    num_predict: u32,
}

#[derive(Serialize)]
struct EmbedBody<'a> {
    model: &'a str,
    input: &'a [&'a str],
}

#[derive(Deserialize)]
struct EmbedReply {
    embeddings: Vec<Vec<f32>>,
}

#[derive(Deserialize)]
struct ChatReply {
    message: ReplyMessage,
    done_reason: Option<String>,
    #[serde(flatten)]
    cost: Cost,
}

#[derive(Deserialize)]
struct LogprobsReply {
    message: ReplyMessage,
    // One entry per token of the answer. Absent from older servers.
    logprobs: Option<Vec<TokenLogprobs>>,
    #[serde(flatten)]
    cost: Cost,
}

#[derive(Deserialize)]
struct TokenLogprobs {
    #[serde(default)]
    top_logprobs: Vec<TokenLogprob>,
}

#[derive(Deserialize)]
struct TokenLogprob {
    token: String,
    logprob: f64,
}

/// What a chat cost, as Ollama reports it.
#[derive(Deserialize)]
struct Cost {
    // Ollama omits zero counts, for example when the whole prompt was cached.
    #[serde(default)]
    prompt_eval_count: u32,
    #[serde(default)]
    eval_count: u32,
    // Nanoseconds. Absent from older servers, so absent means unknown, not zero.
    load_duration: Option<u64>,
    prompt_eval_duration: Option<u64>,
    eval_duration: Option<u64>,
}

impl Cost {
    fn timings(&self) -> Timings {
        Timings {
            load: self.load_duration.map(Duration::from_nanos),
            prompt: self.prompt_eval_duration.map(Duration::from_nanos),
            output: self.eval_duration.map(Duration::from_nanos),
        }
    }
}

#[derive(Deserialize)]
struct ErrorReply {
    error: String,
}

#[derive(Deserialize)]
struct ReplyMessage {
    content: String,
}

#[derive(Deserialize)]
struct Tags {
    models: Vec<InstalledModel>,
}

#[derive(Deserialize)]
struct InstalledModel {
    name: String,
    model: String,
    digest: String,
}

#[cfg(test)]
mod tests {
    use std::io::{BufRead, BufReader, Write};
    use std::net::{SocketAddr, TcpListener, TcpStream};
    use std::sync::mpsc::{self, Receiver};
    use std::thread;

    use serde_json::{Value, json};

    use super::*;
    use crate::model::Sampling;

    const DIGEST: &str = "0a8c266910232fd3291e71e5ba1e058cc5af9d411192cf88b6d30e92b6e73163";

    struct Canned {
        status: u16,
        body: String,
        delay: Duration,
    }

    fn reply(status: u16, body: &str) -> Canned {
        Canned { status, body: body.to_owned(), delay: Duration::ZERO }
    }

    fn tags_reply() -> Canned {
        reply(
            200,
            &json!({"models": [
                {"name": "other:7b", "model": "other:7b", "digest": "ffff"},
                {"name": "qwen2.5-coder:14b", "model": "qwen2.5-coder:14b", "digest": DIGEST},
                {"name": "llama3:latest", "model": "llama3:latest", "digest": "abcd"},
                {"name": "nomic-embed-text:latest", "model": "nomic-embed-text:latest", "digest": "sha256:beef"}
            ]})
            .to_string(),
        )
    }

    struct Captured {
        request_line: String,
        body: Vec<u8>,
    }

    /// Answers one connection per canned reply, in order, and reports each request it read.
    fn serve(replies: Vec<Canned>) -> (String, Receiver<Captured>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let (sender, receiver) = mpsc::channel();
        thread::spawn(move || {
            for canned in replies {
                let (stream, _) = listener.accept().unwrap();
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut request_line = String::new();
                reader.read_line(&mut request_line).unwrap();
                let mut content_length = 0;
                loop {
                    let mut header = String::new();
                    reader.read_line(&mut header).unwrap();
                    if header == "\r\n" {
                        break;
                    }
                    if let Some((name, value)) = header.split_once(':')
                        && name.eq_ignore_ascii_case("content-length")
                    {
                        content_length = value.trim().parse().unwrap();
                    }
                }
                let mut body = vec![0; content_length];
                reader.read_exact(&mut body).unwrap();
                let _ = sender
                    .send(Captured { request_line: request_line.trim_end().to_owned(), body });
                thread::sleep(canned.delay);
                let mut stream = stream;
                let _ = write!(
                    stream,
                    "HTTP/1.1 {} Canned\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{}",
                    canned.status,
                    canned.body.len(),
                    canned.body
                );
            }
        });
        (format!("http://{address}"), receiver)
    }

    fn connect(url: &str, model: &str) -> Result<Ollama, ModelError> {
        Ollama::connect(url, model, Duration::from_secs(5))
    }

    fn chat(ollama: &Ollama, schema: &Value) -> Result<ChatResponse, ModelError> {
        chat_within(ollama, schema, None)
    }

    fn chat_within(
        ollama: &Ollama,
        schema: &Value,
        time_limit: Option<Duration>,
    ) -> Result<ChatResponse, ModelError> {
        ollama.chat(&ChatRequest {
            system: "You review code.",
            user: "Review this diff.",
            schema,
            files: None,
            sampling: Sampling {
                temperature: 0.5,
                seed: 7,
                context_tokens: 4096,
                answer_tokens: 512,
            },
            time_limit,
        })
    }

    #[test]
    fn connect_resolves_the_model_digest() {
        let (url, requests) = serve(vec![tags_reply()]);
        let ollama = connect(&url, "qwen2.5-coder:14b").unwrap();
        assert_eq!(ollama.model_id(), format!("qwen2.5-coder:14b@sha256:{DIGEST}"));
        assert_eq!(requests.recv().unwrap().request_line, "GET /api/tags HTTP/1.1");
    }

    #[test]
    fn connect_finds_an_untagged_model_under_latest() {
        let (url, _requests) = serve(vec![tags_reply()]);
        let ollama = connect(&format!("{url}/"), "llama3").unwrap();
        assert_eq!(ollama.model_id(), "llama3:latest@sha256:abcd");
    }

    #[test]
    fn connect_reports_a_missing_model() {
        let (url, _requests) = serve(vec![tags_reply()]);
        let error = connect(&url, "missing:1b").unwrap_err();
        assert!(matches!(&error, ModelError::ModelNotFound { model } if model == "missing:1b"));
        assert!(error.to_string().contains("ollama pull missing:1b"));
    }

    #[test]
    fn connect_reports_a_refused_connection() {
        // A connected client's own port stays bound for the whole test, so no other test can
        // listen on it, and nothing here listens on it either.
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let client = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        let _accepted = listener.accept().unwrap();
        let address: SocketAddr = client.local_addr().unwrap();
        let url = format!("http://{address}");
        let error = connect(&url, "qwen2.5-coder:14b").unwrap_err();
        assert!(matches!(&error, ModelError::Unreachable { url: reported } if *reported == url));
        assert!(error.to_string().contains("ollama serve"));
    }

    #[test]
    fn connect_rejects_urls_that_are_not_http() {
        for url in ["https://127.0.0.1:11434", "127.0.0.1:11434", "http://", "http://host/?q"] {
            let error = connect(url, "qwen2.5-coder:14b").unwrap_err();
            assert!(
                matches!(&error, ModelError::InvalidUrl { url: reported, .. } if reported == url),
                "{url}: {error}"
            );
        }
    }

    #[test]
    fn chat_sends_the_request_and_parses_the_answer() {
        let answer = json!({
            "model": "qwen2.5-coder:14b",
            "message": {"role": "assistant", "content": "{\"findings\":[]}"},
            "done": true,
            "done_reason": "stop",
            "prompt_eval_count": 34,
            "eval_count": 12,
            "load_duration": 1_500_000_000_u64,
            "prompt_eval_duration": 250_000_000,
            "eval_duration": 3_000_000_001_u64
        });
        let (url, requests) = serve(vec![tags_reply(), reply(200, &answer.to_string())]);
        let ollama = connect(&url, "qwen2.5-coder:14b").unwrap();
        let schema = json!({"type": "object", "required": ["findings"]});

        let response = chat(&ollama, &schema).unwrap();

        assert_eq!(
            response,
            ChatResponse {
                content: "{\"findings\":[]}".to_owned(),
                prompt_tokens: 34,
                output_tokens: 12,
                stop: StopReason::Finished,
                answered_by: AnsweredBy::Model(Timings {
                    load: Some(Duration::from_millis(1500)),
                    prompt: Some(Duration::from_millis(250)),
                    output: Some(Duration::from_nanos(3_000_000_001)),
                }),
            }
        );
        let _tags = requests.recv().unwrap();
        let captured = requests.recv().unwrap();
        assert_eq!(captured.request_line, "POST /api/chat HTTP/1.1");
        let sent: Value = serde_json::from_slice(&captured.body).unwrap();
        assert_eq!(
            sent,
            json!({
                "model": "qwen2.5-coder:14b",
                "messages": [
                    {"role": "system", "content": "You review code."},
                    {"role": "user", "content": "Review this diff."}
                ],
                "stream": false,
                "format": schema,
                "options": {"temperature": 0.5, "seed": 7, "num_ctx": 4096, "num_predict": 512},
                "keep_alive": "15m"
            })
        );
    }

    #[test]
    fn chat_sends_schema_properties_in_their_written_order() {
        let answer = json!({
            "message": {"role": "assistant", "content": "{}"},
            "done": true,
            "done_reason": "stop",
            "prompt_eval_count": 1,
            "eval_count": 1
        });
        let (url, requests) = serve(vec![tags_reply(), reply(200, &answer.to_string())]);
        let ollama = connect(&url, "qwen2.5-coder:14b").unwrap();
        let schema: Value = serde_json::from_str(
            r#"{"type": "object", "properties": {"path": {}, "evidence": {}, "line_start": {}, "body": {}, "confidence": {}}}"#,
        )
        .unwrap();

        chat(&ollama, &schema).unwrap();

        let _tags = requests.recv().unwrap();
        let body = String::from_utf8(requests.recv().unwrap().body).unwrap();
        let positions: Vec<usize> = ["path", "evidence", "line_start", "body", "confidence"]
            .iter()
            .map(|key| body.find(&format!("\"{key}\":{{}}")).unwrap())
            .collect();
        assert!(positions.is_sorted(), "{body}");
    }

    #[test]
    fn chat_reports_an_answer_cut_off_at_its_token_limit() {
        let answer = json!({
            "message": {"role": "assistant", "content": "{\"findings\": ["},
            "done": true,
            "done_reason": "length",
            "prompt_eval_count": 3000,
            "eval_count": 512
        });
        let (url, _requests) = serve(vec![tags_reply(), reply(200, &answer.to_string())]);
        let ollama = connect(&url, "qwen2.5-coder:14b").unwrap();

        let response = chat(&ollama, &json!({})).unwrap();

        assert_eq!(response.stop, StopReason::TokenLimit);
        assert_eq!(response.content, "{\"findings\": [");
    }

    #[test]
    fn chat_reads_a_reply_without_timings_or_done_reason() {
        let answer = json!({
            "message": {"role": "assistant", "content": "{}"},
            "done": true,
            "prompt_eval_count": 10,
            "eval_count": 2
        });
        let (url, _requests) = serve(vec![tags_reply(), reply(200, &answer.to_string())]);
        let ollama = connect(&url, "qwen2.5-coder:14b").unwrap();

        let response = chat(&ollama, &json!({})).unwrap();

        assert_eq!(response.stop, StopReason::Finished);
        assert_eq!(
            response.answered_by,
            AnsweredBy::Model(Timings { load: None, prompt: None, output: None })
        );
    }

    #[test]
    fn chat_keeps_an_unrelated_404_as_http() {
        let (url, _requests) = serve(vec![tags_reply(), reply(404, "404 page not found")]);
        let ollama = connect(&url, "qwen2.5-coder:14b").unwrap();
        let error = chat(&ollama, &json!({})).unwrap_err();
        assert!(matches!(error, ModelError::Http { status: 404, .. }), "{error}");
    }

    #[test]
    fn chat_reports_a_model_removed_after_connect() {
        let not_found = json!({"error": "model 'qwen2.5-coder:14b' not found"}).to_string();
        let (url, _requests) = serve(vec![tags_reply(), reply(404, &not_found)]);
        let ollama = connect(&url, "qwen2.5-coder:14b").unwrap();
        let error = chat(&ollama, &json!({})).unwrap_err();
        assert!(matches!(error, ModelError::ModelNotFound { .. }));
    }

    #[test]
    fn chat_reports_other_statuses_with_a_capped_body() {
        let huge = "x".repeat(10_000);
        let (url, _requests) = serve(vec![tags_reply(), reply(500, &huge)]);
        let ollama = connect(&url, "qwen2.5-coder:14b").unwrap();
        let error = chat(&ollama, &json!({})).unwrap_err();
        let ModelError::Http { status, body } = error else {
            panic!("expected an HTTP error, got {error}");
        };
        assert_eq!(status, 500);
        assert_eq!(body.len(), 2048);
    }

    #[test]
    fn chat_reports_a_timeout() {
        let slow = Canned { delay: Duration::from_secs(3), ..reply(200, "{}") };
        let (url, requests) = serve(vec![tags_reply(), slow]);
        let timeout = Duration::from_millis(500);
        let ollama = Ollama::connect(&url, "qwen2.5-coder:14b", timeout).unwrap();
        let error = chat(&ollama, &json!({})).unwrap_err();
        assert!(matches!(error, ModelError::Timeout { after } if after == timeout), "{error}");
        assert_eq!(requests.recv().unwrap().request_line, "GET /api/tags HTTP/1.1");
        assert_eq!(requests.recv().unwrap().request_line, "POST /api/chat HTTP/1.1");
    }

    #[test]
    fn a_chats_own_time_limit_shortens_the_servers_but_never_lengthens_it() {
        let slow = || Canned { delay: Duration::from_secs(3), ..reply(200, "{}") };
        let (url, _requests) = serve(vec![tags_reply(), slow(), slow()]);
        let timeout = Duration::from_millis(500);
        let ollama = Ollama::connect(&url, "qwen2.5-coder:14b", timeout).unwrap();

        let shorter = Duration::from_millis(200);
        let error = chat_within(&ollama, &json!({}), Some(shorter)).unwrap_err();
        assert!(matches!(error, ModelError::Timeout { after } if after == shorter), "{error}");

        let longer = Duration::from_secs(60);
        let error = chat_within(&ollama, &json!({}), Some(longer)).unwrap_err();
        assert!(matches!(error, ModelError::Timeout { after } if after == timeout), "{error}");
    }

    /// Asks a question of a server that sends `answer`, and returns what came of it and the
    /// body the server was sent.
    fn ask_yes_no(answer: &str) -> (Result<YesNoReply, ModelError>, Value) {
        let (url, requests) = serve(vec![tags_reply(), reply(200, answer)]);
        let ollama = connect(&url, "qwen2.5-coder:14b").unwrap();
        let result = ollama.ask_yes_no(&YesNoQuestion {
            system: "You review code.",
            user: "Is this a bug?",
            context_tokens: 4096,
            time_limit: None,
        });
        let _tags = requests.recv().unwrap();
        let captured = requests.recv().unwrap();
        assert_eq!(captured.request_line, "POST /api/chat HTTP/1.1");
        (result, serde_json::from_slice(&captured.body).unwrap())
    }

    fn answer_with_logprobs(logprobs: &Value) -> Value {
        json!({
            "model": "qwen2.5-coder:14b",
            "message": {"role": "assistant", "content": "Yes"},
            "done": true,
            "done_reason": "length",
            "logprobs": logprobs,
            "prompt_eval_count": 3000,
            "prompt_eval_cached_count": 2900,
            "eval_count": 1,
            "load_duration": 1_500_000_000_u64,
            "prompt_eval_duration": 250_000_000,
            "eval_duration": 20_000_000
        })
    }

    fn answer_with_top(top: &[(&str, f64)]) -> String {
        let top: Vec<Value> = top
            .iter()
            .map(|(token, logprob)| json!({"token": token, "logprob": logprob}))
            .collect();
        answer_with_logprobs(&json!([{"token": "Yes", "logprob": -0.1, "top_logprobs": top}]))
            .to_string()
    }

    fn probability_of_yes(top: &[(&str, f64)]) -> f64 {
        match ask_yes_no(&answer_with_top(top)).0.unwrap().answer {
            YesNoAnswer::ProbabilityOfYes(probability) => probability.get(),
            other => panic!("expected a probability, got {other:?}"),
        }
    }

    #[test]
    fn ask_yes_no_asks_for_the_logprobs_of_one_token_and_reports_what_it_cost() {
        let (result, sent) = ask_yes_no(&answer_with_top(&[("Yes", 0.0)]));

        assert_eq!(
            result.unwrap(),
            YesNoReply {
                answer: YesNoAnswer::ProbabilityOfYes(Probability::new(1.0).unwrap()),
                prompt_tokens: 3000,
                output_tokens: 1,
                answered_by: AnsweredBy::Model(Timings {
                    load: Some(Duration::from_millis(1500)),
                    prompt: Some(Duration::from_millis(250)),
                    output: Some(Duration::from_millis(20)),
                }),
            }
        );
        assert_eq!(
            sent,
            json!({
                "model": "qwen2.5-coder:14b",
                "messages": [
                    {"role": "system", "content": "You review code."},
                    {"role": "user", "content": "Is this a bug?"}
                ],
                "stream": false,
                "logprobs": true,
                "top_logprobs": 20,
                "options": {"temperature": 0.0, "seed": 0, "num_ctx": 4096, "num_predict": 1},
                "keep_alive": "15m"
            })
        );
    }

    #[test]
    fn the_probability_of_yes_sums_every_spelling_and_leaves_out_other_tokens() {
        let probability = probability_of_yes(&[
            ("Yes", 0.4_f64.ln()),
            (" yes", 0.1_f64.ln()),
            ("No", 0.2_f64.ln()),
            ("NO\n", 0.05_f64.ln()),
            ("Maybe", 0.2_f64.ln()),
            ("yesterday", 0.05_f64.ln()),
        ]);
        assert!((probability - 0.5 / 0.75).abs() < 1e-12, "{probability}");
    }

    #[test]
    fn the_probability_of_yes_is_certain_when_only_one_word_appears() {
        for (top, expected) in [([("yes", -3.0)], 1.0), ([("no", -3.0)], 0.0)] {
            assert!((probability_of_yes(&top) - expected).abs() < f64::EPSILON, "{top:?}");
        }
    }

    #[test]
    fn the_probability_of_yes_survives_logprobs_too_small_to_exponentiate() {
        let probability = probability_of_yes(&[("yes", -2000.0), ("no", -2000.0)]);
        assert!((probability - 0.5).abs() < 1e-12, "{probability}");
    }

    #[test]
    fn ask_yes_no_tells_neither_word_from_no_logprobs() {
        let mut older = answer_with_logprobs(&Value::Null);
        let null = older.to_string();
        older.as_object_mut().unwrap().remove("logprobs");
        let cases = [
            (answer_with_top(&[("Maybe", -0.1), ("The", -2.0)]), YesNoAnswer::Neither),
            (older.to_string(), YesNoAnswer::NoLogprobs),
            (null, YesNoAnswer::NoLogprobs),
            (answer_with_logprobs(&json!([])).to_string(), YesNoAnswer::NoLogprobs),
            (answer_with_top(&[]), YesNoAnswer::NoLogprobs),
        ];
        for (body, expected) in cases {
            let reply = ask_yes_no(&body).0.unwrap();
            assert_eq!((reply.answer, reply.prompt_tokens), (expected, 3000), "{body}");
        }
    }

    #[test]
    fn an_empty_answer_without_logprobs_is_neither_word() {
        for logprobs in [Value::Null, json!([])] {
            let mut empty = answer_with_logprobs(&logprobs);
            empty["message"]["content"] = json!("");
            let reply = ask_yes_no(&empty.to_string()).0.unwrap();
            assert_eq!(reply.answer, YesNoAnswer::Neither, "{empty}");
        }
    }

    #[test]
    fn ask_yes_no_rejects_malformed_logprobs() {
        let of = |logprob: &str| {
            answer_with_top(&[("Yes", -0.5), ("other", -7.25)]).replace("-7.25", logprob)
        };
        for logprob in ["0.1", "null", "1e999", "-1e999", "\"-1\""] {
            let error = ask_yes_no(&of(logprob)).0.unwrap_err();
            assert!(matches!(error, ModelError::InvalidResponse { .. }), "{logprob}: {error}");
        }
    }

    #[test]
    fn ask_yes_no_keeps_to_its_own_time_limit() {
        let slow = Canned { delay: Duration::from_secs(3), ..reply(200, "{}") };
        let (url, _requests) = serve(vec![tags_reply(), slow]);
        let ollama = connect(&url, "qwen2.5-coder:14b").unwrap();
        let limit = Duration::from_millis(200);

        let error = ollama
            .ask_yes_no(&YesNoQuestion {
                system: "s",
                user: "u",
                context_tokens: 4096,
                time_limit: Some(limit),
            })
            .unwrap_err();

        assert!(matches!(error, ModelError::Timeout { after } if after == limit), "{error}");
    }

    #[test]
    fn chat_reports_a_malformed_body() {
        let (url, _requests) = serve(vec![tags_reply(), reply(200, "{\"message\": 3")]);
        let ollama = connect(&url, "qwen2.5-coder:14b").unwrap();
        let error = chat(&ollama, &json!({})).unwrap_err();
        assert!(matches!(error, ModelError::InvalidResponse { .. }), "{error}");
    }

    fn connect_embedder(url: &str) -> OllamaEmbedder {
        OllamaEmbedder::connect(
            url,
            "nomic-embed-text",
            Duration::from_secs(5),
            Duration::from_secs(5),
        )
        .unwrap()
        .unwrap()
    }

    fn embeddings_reply(vectors: &[Vec<f32>]) -> Canned {
        reply(200, &json!({"model": "nomic-embed-text", "embeddings": vectors}).to_string())
    }

    #[test]
    fn embedder_connect_resolves_the_model_digest() {
        let (url, requests) = serve(vec![tags_reply()]);
        let embedder = connect_embedder(&url);
        assert_eq!(embedder.model_id(), "nomic-embed-text:latest@sha256:beef");
        assert_eq!(requests.recv().unwrap().request_line, "GET /api/tags HTTP/1.1");
    }

    #[test]
    fn embedder_connect_says_when_the_model_is_not_installed() {
        let (url, _requests) = serve(vec![tags_reply()]);
        let five = Duration::from_secs(5);
        let connected = OllamaEmbedder::connect(&url, "mxbai-embed-large", five, five);
        assert!(matches!(connected, Ok(None)));
    }

    #[test]
    fn embedder_connect_reports_a_server_it_cannot_read() {
        let (url, _requests) = serve(vec![reply(500, "boom")]);
        let five = Duration::from_secs(5);
        let error = OllamaEmbedder::connect(&url, "nomic-embed-text", five, five).unwrap_err();
        assert!(matches!(error, ModelError::Http { status: 500, .. }), "{error}");
    }

    #[test]
    fn embedder_connect_waits_for_the_model_list_only_the_lookup_timeout() {
        let slow = Canned { delay: Duration::from_secs(3), ..tags_reply() };
        let (url, _requests) = serve(vec![slow]);
        let lookup = Duration::from_millis(300);

        let error =
            OllamaEmbedder::connect(&url, "nomic-embed-text", lookup, Duration::from_secs(60))
                .unwrap_err();

        assert!(matches!(error, ModelError::Timeout { after } if after == lookup), "{error}");
    }

    #[test]
    fn embed_waits_the_request_timeout_not_the_lookup_timeout() {
        let slow =
            Canned { delay: Duration::from_millis(600), ..embeddings_reply(&[vec![1.0, 0.0]]) };
        let (url, _requests) = serve(vec![tags_reply(), slow]);
        let embedder = OllamaEmbedder::connect(
            &url,
            "nomic-embed-text",
            Duration::from_millis(300),
            Duration::from_secs(5),
        )
        .unwrap()
        .unwrap();

        let vectors = embedder.embed(&["text"]).unwrap().into_vectors();

        assert_eq!(vectors, [vec![1.0, 0.0]]);
    }

    #[test]
    fn embed_sends_the_texts_and_returns_their_vectors() {
        let (url, requests) =
            serve(vec![tags_reply(), embeddings_reply(&[vec![0.5, -1.0], vec![0.0, 2.0]])]);
        let embedder = connect_embedder(&url);

        let vectors = embedder.embed(&["first", "second"]).unwrap().into_vectors();

        assert_eq!(vectors, [vec![0.5, -1.0], vec![0.0, 2.0]]);
        let _tags = requests.recv().unwrap();
        let captured = requests.recv().unwrap();
        assert_eq!(captured.request_line, "POST /api/embed HTTP/1.1");
        let sent: Value = serde_json::from_slice(&captured.body).unwrap();
        assert_eq!(sent, json!({"model": "nomic-embed-text", "input": ["first", "second"]}));
    }

    #[test]
    fn embed_sends_at_most_32_texts_per_request() {
        let texts: Vec<String> = (0..70).map(|index| format!("text {index}")).collect();
        let texts: Vec<&str> = texts.iter().map(String::as_str).collect();
        #[expect(clippy::cast_precision_loss, reason = "the indices are below 70")]
        let vector_of = |index: usize| vec![index as f32, 1.0];
        let replies = [0..32, 32..64, 64..70]
            .into_iter()
            .map(|range| embeddings_reply(&range.map(vector_of).collect::<Vec<_>>()));
        let (url, requests) = serve([tags_reply()].into_iter().chain(replies).collect());
        let embedder = connect_embedder(&url);

        let vectors = embedder.embed(&texts).unwrap().into_vectors();

        assert_eq!(vectors, (0..70).map(vector_of).collect::<Vec<_>>());
        let _tags = requests.recv().unwrap();
        let sent: Vec<Vec<String>> = (0..3)
            .map(|_| {
                let body: Value = serde_json::from_slice(&requests.recv().unwrap().body).unwrap();
                serde_json::from_value(body["input"].clone()).unwrap()
            })
            .collect();
        assert_eq!(sent.iter().map(Vec::len).collect::<Vec<_>>(), [32, 32, 6]);
        assert_eq!(sent.concat(), texts);
    }

    #[test]
    fn embed_of_no_texts_sends_nothing() {
        let (url, requests) = serve(vec![tags_reply()]);
        let embedder = connect_embedder(&url);

        let vectors = embedder.embed(&[]).unwrap().into_vectors();

        assert!(vectors.is_empty());
        let _tags = requests.recv().unwrap();
        assert!(requests.try_recv().is_err());
    }

    #[test]
    fn embed_rejects_each_malformed_answer() {
        let cases = [
            (json!({"embeddings": [[1.0]]}).to_string(), "fewer vectors than texts"),
            (json!({"embeddings": [[1.0], [1.0], [1.0]]}).to_string(), "more vectors than texts"),
            (json!({"embeddings": [[], []]}).to_string(), "empty vectors"),
            (json!({"embeddings": [[1.0, 2.0], [1.0]]}).to_string(), "unequal lengths"),
            (json!({"embeddings": [[1.0], [null]]}).to_string(), "a value that is not a number"),
            (r#"{"embeddings": [[1.0], [1e39]]}"#.to_owned(), "a value too large for f32"),
            (json!({"embeddings": [[1.0], "x"]}).to_string(), "a vector that is not a list"),
            (json!({"vectors": [[1.0], [1.0]]}).to_string(), "no embeddings field"),
            ("{\"embeddings\": [[1.0".to_owned(), "a cut-off body"),
        ];
        for (body, case) in cases {
            let (url, _requests) = serve(vec![tags_reply(), reply(200, &body)]);
            let embedder = connect_embedder(&url);
            let error = embedder.embed(&["a", "b"]).unwrap_err();
            assert!(matches!(error, ModelError::InvalidResponse { .. }), "{case}: {error}");
        }
    }

    #[test]
    fn embed_rejects_batches_of_different_lengths() {
        let texts: Vec<String> = (0..33).map(|index| format!("text {index}")).collect();
        let texts: Vec<&str> = texts.iter().map(String::as_str).collect();
        let (url, _requests) = serve(vec![
            tags_reply(),
            embeddings_reply(&vec![vec![1.0, 0.0]; 32]),
            embeddings_reply(&[vec![1.0]]),
        ]);
        let embedder = connect_embedder(&url);

        let error = embedder.embed(&texts).unwrap_err();

        assert!(matches!(error, ModelError::InvalidResponse { .. }), "{error}");
    }

    #[test]
    fn embed_reports_a_model_removed_after_connect() {
        let not_found = json!({"error": "model \"nomic-embed-text\" not found"}).to_string();
        let (url, _requests) = serve(vec![tags_reply(), reply(404, &not_found)]);
        let embedder = connect_embedder(&url);
        let error = embedder.embed(&["a"]).unwrap_err();
        assert!(
            matches!(&error, ModelError::ModelNotFound { model } if model == "nomic-embed-text"),
            "{error}"
        );
    }
}
