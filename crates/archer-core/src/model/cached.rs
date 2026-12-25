use std::sync::{Mutex, MutexGuard, PoisonError};

use rusqlite::types::Type;
use rusqlite::{OptionalExtension, params};

use super::{
    AnsweredBy, Backend, ChatRequest, ChatResponse, ModelError, Probability, StopReason,
    YesNoAnswer, YesNoQuestion, YesNoReply, request_key, yes_no_key,
};
use crate::index::{PRUNED_AFTER_UNUSED_MS, USE_RECORDED_EVERY_MS};
use crate::store::{Store, StoreError};
use crate::time::Timestamp;

/// How `call_cache` stores [`YesNoAnswer::Neither`]; a probability is stored as its number.
const NEITHER: &str = "neither";

/// A backend that answers a request its model has answered before from the `call_cache`
/// table, and keeps every new answer there, invalid ones included, so that no call is made
/// twice.
///
/// The cache only saves time, so it never fails a call: a read that fails asks the model,
/// and a write that fails drops the answer from the cache but still returns it. Both are
/// counted in [`Cached::errors`]. Model errors are never kept, nor is
/// [`YesNoAnswer::NoLogprobs`], which a newer server would answer.
pub(crate) struct Cached<'a> {
    model: &'a dyn Backend,
    cache: Mutex<Cache<'a>>,
    now: Timestamp,
}

/// The job's own connection, lent for the review: a second connection would be one more
/// thing to open and fail, and the job does not use the store while the model answers.
struct Cache<'a> {
    store: &'a mut Store,
    errors: u32,
}

impl<'a> Cached<'a> {
    /// Wraps `model`, keeping its answers in `store` and recording their use at `now`.
    pub(crate) fn new(model: &'a dyn Backend, store: &'a mut Store, now: Timestamp) -> Self {
        Self { model, cache: Mutex::new(Cache { store, errors: 0 }), now }
    }

    /// How many reads and writes of the cache failed.
    pub(crate) fn errors(self) -> u32 {
        self.cache.into_inner().unwrap_or_else(PoisonError::into_inner).errors
    }

    /// Lends the job's connection to `f`, between model calls, so that the review can read
    /// the code index and the notes without a second connection.
    pub(crate) fn with_store<T>(&self, f: impl FnOnce(&mut Store) -> T) -> T {
        f(self.lock().store)
    }

    /// Deletes the answers unused for 30 days, and returns how many.
    ///
    /// # Errors
    ///
    /// Fails if the database cannot be written.
    pub(crate) fn prune(store: &mut Store, now: Timestamp) -> Result<usize, StoreError> {
        let unused_since = now.as_millis().saturating_sub(PRUNED_AFTER_UNUSED_MS);
        store.write(|tx| {
            Ok(tx.execute("DELETE FROM call_cache WHERE used_at < ?1", [unused_since])?)
        })
    }

    /// A panic elsewhere cannot leave the store half-written, because a failed write rolls
    /// back, so a poisoned lock is still safe to use.
    fn lock(&self) -> MutexGuard<'_, Cache<'a>> {
        self.cache.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl Backend for Cached<'_> {
    fn chat(&self, request: &ChatRequest<'_>) -> Result<ChatResponse, ModelError> {
        if let Some(answer) = self.kept_answer(request) {
            return Ok(answer);
        }
        let response = self.model.chat(request)?;
        let key = cache_key(&request_key(request), self.model.model_id());
        let kept = KeptAnswer::of_chat(&response);
        self.lock().keep(&key, self.model.model_id(), &kept, self.now);
        Ok(response)
    }

    fn kept_answer(&self, request: &ChatRequest<'_>) -> Option<ChatResponse> {
        let key = cache_key(&request_key(request), self.model.model_id());
        self.lock().find(&key, self.now, |kept| Some(kept.into_chat()))
    }

    fn ask_yes_no(&self, question: &YesNoQuestion<'_>) -> Result<YesNoReply, ModelError> {
        if let Some(reply) = self.kept_yes_no(question) {
            return Ok(reply);
        }
        let reply = self.model.ask_yes_no(question)?;
        if let Some(kept) = KeptAnswer::of_yes_no(&reply) {
            let key = cache_key(&yes_no_key(question), self.model.model_id());
            self.lock().keep(&key, self.model.model_id(), &kept, self.now);
        }
        Ok(reply)
    }

    fn kept_yes_no(&self, question: &YesNoQuestion<'_>) -> Option<YesNoReply> {
        let key = cache_key(&yes_no_key(question), self.model.model_id());
        self.lock().find(&key, self.now, KeptAnswer::into_yes_no)
    }

    fn model_id(&self) -> &str {
        self.model.model_id()
    }
}

impl Cache<'_> {
    /// The kept answer under `key`, if there is one and `read` can read it.
    fn find<T>(
        &mut self,
        key: &str,
        now: Timestamp,
        read: impl FnOnce(KeptAnswer) -> Option<T>,
    ) -> Option<T> {
        let Ok(found) = look_up(self.store, key) else {
            self.errors += 1;
            return None;
        };
        let (kept, used_at) = found?;
        let Some(answer) = read(kept) else {
            self.errors += 1;
            return None;
        };
        if now.as_millis().saturating_sub(used_at) >= USE_RECORDED_EVERY_MS
            && record_use(self.store, key, now).is_err()
        {
            self.errors += 1;
        }
        Some(answer)
    }

    fn keep(&mut self, key: &str, model: &str, kept: &KeptAnswer, now: Timestamp) {
        if insert(self.store, key, model, kept, now).is_err() {
            self.errors += 1;
        }
    }
}

/// An answer as a row of `call_cache` holds it.
struct KeptAnswer {
    text: String,
    prompt_tokens: u32,
    output_tokens: u32,
    stop: StopReason,
}

impl KeptAnswer {
    fn of_chat(response: &ChatResponse) -> Self {
        Self {
            text: response.content.clone(),
            prompt_tokens: response.prompt_tokens,
            output_tokens: response.output_tokens,
            stop: response.stop,
        }
    }

    fn into_chat(self) -> ChatResponse {
        ChatResponse {
            content: self.text,
            prompt_tokens: self.prompt_tokens,
            output_tokens: self.output_tokens,
            stop: self.stop,
            answered_by: AnsweredBy::Cache,
        }
    }

    /// `None` for an answer that is not kept.
    fn of_yes_no(reply: &YesNoReply) -> Option<Self> {
        let text = match reply.answer {
            // Rust prints a float with the digits that read back as the same float.
            YesNoAnswer::ProbabilityOfYes(probability) => probability.get().to_string(),
            YesNoAnswer::Neither => NEITHER.to_owned(),
            YesNoAnswer::NoLogprobs => return None,
        };
        Some(Self {
            text,
            prompt_tokens: reply.prompt_tokens,
            output_tokens: reply.output_tokens,
            stop: StopReason::Finished,
        })
    }

    /// `None` when the text is not an answer to a yes or no question.
    fn into_yes_no(self) -> Option<YesNoReply> {
        let answer = if self.text == NEITHER {
            YesNoAnswer::Neither
        } else {
            YesNoAnswer::ProbabilityOfYes(Probability::new(self.text.parse().ok()?)?)
        };
        Some(YesNoReply {
            answer,
            prompt_tokens: self.prompt_tokens,
            output_tokens: self.output_tokens,
            answered_by: AnsweredBy::Cache,
        })
    }
}

/// The key of what `identity` names, a [`request_key`] or a [`yes_no_key`], asked of `model`,
/// which names the model's exact digest, so a model pulled again under the same tag never
/// answers from another's cache.
fn cache_key(identity: &str, model: &str) -> String {
    let mut hasher = blake3::Hasher::new();
    hasher.update(identity.as_bytes());
    hasher.update(model.as_bytes());
    hasher.finalize().to_hex().to_string()
}

fn look_up(store: &Store, key: &str) -> Result<Option<(KeptAnswer, i64)>, StoreError> {
    store.read(|conn| {
        Ok(conn
            .query_row(
                "SELECT answer, prompt_tokens, output_tokens, stop, used_at
                 FROM call_cache WHERE key = ?1",
                [key],
                |row| {
                    let stop = match row.get_ref(3)?.as_str()? {
                        "finished" => StopReason::Finished,
                        "token_limit" => StopReason::TokenLimit,
                        _ => {
                            return Err(rusqlite::Error::InvalidColumnType(
                                3,
                                "stop".into(),
                                Type::Text,
                            ));
                        }
                    };
                    let kept = KeptAnswer {
                        text: row.get(0)?,
                        prompt_tokens: row.get(1)?,
                        output_tokens: row.get(2)?,
                        stop,
                    };
                    Ok((kept, row.get(4)?))
                },
            )
            .optional()?)
    })
}

fn record_use(store: &mut Store, key: &str, now: Timestamp) -> Result<(), StoreError> {
    store.write(|tx| {
        tx.execute(
            "UPDATE call_cache SET used_at = ?1 WHERE key = ?2",
            params![now.as_millis(), key],
        )?;
        Ok(())
    })
}

fn insert(
    store: &mut Store,
    key: &str,
    model: &str,
    kept: &KeptAnswer,
    now: Timestamp,
) -> Result<(), StoreError> {
    let stop = match kept.stop {
        StopReason::Finished => "finished",
        StopReason::TokenLimit => "token_limit",
    };
    store.write(|tx| {
        tx.execute(
            "INSERT OR REPLACE INTO call_cache
                 (key, model, answer, prompt_tokens, output_tokens, stop, created_at, used_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?7)",
            params![
                key,
                model,
                kept.text,
                kept.prompt_tokens,
                kept.output_tokens,
                stop,
                now.as_millis()
            ],
        )?;
        Ok(())
    })
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use serde_json::{Value, json};

    use super::*;
    use crate::model::{Sampling, Timings};

    const MODEL: &str = "qwen2.5-coder:14b@sha256:test";
    const DAY: i64 = 24 * 60 * 60 * 1000;
    const T0: Timestamp = Timestamp::from_millis(1_765_532_400_000);

    fn at(days: i64, millis: i64) -> Timestamp {
        Timestamp::from_millis(T0.as_millis() + days * DAY + millis)
    }

    /// A model that answers every request with `content`, or fails, and counts its calls.
    struct Counted {
        model_id: &'static str,
        answer: Result<ChatResponse, fn() -> ModelError>,
        calls: AtomicUsize,
    }

    impl Counted {
        fn answering(content: &str) -> Counted {
            Counted::with(Ok(ChatResponse {
                content: content.to_owned(),
                prompt_tokens: 900,
                output_tokens: 2048,
                stop: StopReason::TokenLimit,
                answered_by: AnsweredBy::Model(Timings::default()),
            }))
        }

        fn with(answer: Result<ChatResponse, fn() -> ModelError>) -> Counted {
            Counted { model_id: MODEL, answer, calls: AtomicUsize::new(0) }
        }

        fn calls(&self) -> usize {
            self.calls.load(Ordering::SeqCst)
        }
    }

    impl Backend for Counted {
        fn chat(&self, _: &ChatRequest<'_>) -> Result<ChatResponse, ModelError> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            self.answer.clone().map_err(|error| error())
        }

        fn model_id(&self) -> &str {
            self.model_id
        }
    }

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

    /// Asks `model` through the cache in `store` at `now`, and returns the answer and how
    /// many cache errors the call met.
    fn ask(
        store: &mut Store,
        model: &dyn Backend,
        request: &ChatRequest<'_>,
        now: Timestamp,
    ) -> (Result<ChatResponse, ModelError>, u32) {
        let cached = Cached::new(model, store, now);
        let answer = cached.chat(request);
        (answer, cached.errors())
    }

    fn used_at(store: &Store) -> Vec<i64> {
        store
            .read(|conn| {
                let mut statement = conn.prepare("SELECT used_at FROM call_cache ORDER BY key")?;
                let rows = statement.query_map([], |row| row.get(0))?;
                Ok(rows.collect::<Result<_, _>>()?)
            })
            .unwrap()
    }

    #[test]
    fn a_second_identical_request_is_answered_from_the_cache_without_the_model() {
        let mut store = Store::open_in_memory().unwrap();
        let model = Counted::answering("{\"findings\": [");
        let schema = json!({"type": "object"});

        let (first, _) = ask(&mut store, &model, &request(&schema), T0);
        let (second, errors) = ask(&mut store, &model, &request(&schema), at(0, 1));

        let first = first.unwrap();
        assert_eq!(first.answered_by, AnsweredBy::Model(Timings::default()));
        assert_eq!(second.unwrap(), ChatResponse { answered_by: AnsweredBy::Cache, ..first });
        assert_eq!((model.calls(), errors), (1, 0));
    }

    #[test]
    fn a_request_that_differs_in_any_keyed_field_misses() {
        let mut store = Store::open_in_memory().unwrap();
        let model = Counted::answering("{}");
        let schema = json!({"type": "object"});
        let other_schema = json!({"type": "array"});
        let base = request(&schema);
        ask(&mut store, &model, &base, T0).0.unwrap();
        let sampling = base.sampling;
        let variants = [
            ChatRequest { system: "other", ..base },
            ChatRequest { user: "other", ..base },
            ChatRequest { schema: &other_schema, ..base },
            ChatRequest { sampling: Sampling { temperature: 0.5, ..sampling }, ..base },
            ChatRequest { sampling: Sampling { seed: 1, ..sampling }, ..base },
            ChatRequest { sampling: Sampling { context_tokens: 4096, ..sampling }, ..base },
            ChatRequest { sampling: Sampling { answer_tokens: 1024, ..sampling }, ..base },
        ];

        for (index, variant) in variants.iter().enumerate() {
            ask(&mut store, &model, variant, T0).0.unwrap();
            assert_eq!(model.calls(), index + 2, "variant {index} was answered from the cache");
        }
        let another_model = Counted { model_id: "qwen2.5-coder:14b@sha256:other", ..model };
        ask(&mut store, &another_model, &base, T0).0.unwrap();
        assert_eq!(another_model.calls(), variants.len() + 2, "another model's digest");
    }

    /// A model that gives every yes or no question the same answer, and counts its calls.
    struct Judge {
        answer: YesNoAnswer,
        calls: AtomicUsize,
    }

    impl Judge {
        fn answering(answer: YesNoAnswer) -> Judge {
            Judge { answer, calls: AtomicUsize::new(0) }
        }

        fn calls(&self) -> usize {
            self.calls.load(Ordering::SeqCst)
        }
    }

    impl Backend for Judge {
        fn chat(&self, _: &ChatRequest<'_>) -> Result<ChatResponse, ModelError> {
            Err(ModelError::InvalidResponse { detail: "only yes or no".into() })
        }

        fn ask_yes_no(&self, _: &YesNoQuestion<'_>) -> Result<YesNoReply, ModelError> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            Ok(YesNoReply {
                answer: self.answer,
                prompt_tokens: 900,
                output_tokens: 1,
                answered_by: AnsweredBy::Model(Timings::default()),
            })
        }

        fn model_id(&self) -> &'static str {
            MODEL
        }
    }

    const QUESTION: YesNoQuestion<'_> =
        YesNoQuestion { system: "system", user: "user", context_tokens: 8192, time_limit: None };

    fn yes_with(probability: f64) -> YesNoAnswer {
        YesNoAnswer::ProbabilityOfYes(Probability::new(probability).unwrap())
    }

    #[test]
    fn a_second_identical_question_gets_the_same_answer_without_the_model() {
        let probabilities = [0.0, 1.0, 1.0 / 3.0, 0.1 + 0.2, 1.0 - f64::EPSILON, 1e-300];
        let answers = probabilities.map(yes_with).into_iter().chain([YesNoAnswer::Neither]);
        for answer in answers {
            let mut store = Store::open_in_memory().unwrap();
            let model = Judge::answering(answer);
            let cached = Cached::new(&model, &mut store, T0);

            assert_eq!(cached.kept_yes_no(&QUESTION), None);
            let first = cached.ask_yes_no(&QUESTION).unwrap();
            let second = cached.ask_yes_no(&QUESTION).unwrap();

            assert_eq!(first.answered_by, AnsweredBy::Model(Timings::default()));
            assert_eq!(second, YesNoReply { answered_by: AnsweredBy::Cache, ..first });
            assert_eq!(cached.kept_yes_no(&QUESTION), Some(second));
            assert_eq!((model.calls(), cached.errors()), (1, 0));
        }
    }

    #[test]
    fn an_answer_without_logprobs_is_asked_again() {
        let mut store = Store::open_in_memory().unwrap();
        let model = Judge::answering(YesNoAnswer::NoLogprobs);
        let cached = Cached::new(&model, &mut store, T0);

        for _ in 0..2 {
            assert_eq!(cached.ask_yes_no(&QUESTION).unwrap().answer, YesNoAnswer::NoLogprobs);
        }

        assert_eq!((model.calls(), cached.errors()), (2, 0));
    }

    #[test]
    fn a_kept_answer_that_is_not_a_probability_asks_the_model_and_is_replaced() {
        let mut store = Store::open_in_memory().unwrap();
        let model = Judge::answering(yes_with(0.75));
        Cached::new(&model, &mut store, T0).ask_yes_no(&QUESTION).unwrap();
        for broken in ["yes", "1.5", "NaN", ""] {
            store
                .write(|tx| Ok(tx.execute("UPDATE call_cache SET answer = ?1", [broken])?))
                .unwrap();
            let cached = Cached::new(&model, &mut store, T0);

            let reply = cached.ask_yes_no(&QUESTION).unwrap();

            assert_eq!(reply.answered_by, AnsweredBy::Model(Timings::default()), "{broken}");
            assert_eq!(cached.kept_yes_no(&QUESTION).unwrap().answer, yes_with(0.75));
            assert_eq!(cached.errors(), 1, "{broken}");
        }
    }

    #[test]
    fn a_question_and_a_request_with_the_same_prompt_never_share_an_answer() {
        let mut store = Store::open_in_memory().unwrap();
        ask(&mut store, &Counted::answering("0.5"), &request(&json!({})), T0).0.unwrap();
        let judge = Judge::answering(yes_with(0.75));
        let cached = Cached::new(&judge, &mut store, T0);

        assert_eq!(cached.kept_yes_no(&QUESTION), None);
        cached.ask_yes_no(&QUESTION).unwrap();

        assert_eq!(cached.kept_answer(&request(&json!({}))).unwrap().content, "0.5");
        assert_eq!(cached.kept_yes_no(&QUESTION).unwrap().answer, yes_with(0.75));
    }

    #[test]
    fn a_model_error_is_not_cached() {
        let mut store = Store::open_in_memory().unwrap();
        let unreachable =
            Counted::with(Err(|| ModelError::Unreachable { url: "http://127.0.0.1:11434".into() }));
        let schema = json!({"type": "object"});

        for _ in 0..2 {
            let (answer, errors) = ask(&mut store, &unreachable, &request(&schema), T0);
            assert!(matches!(answer, Err(ModelError::Unreachable { .. })), "{answer:?}");
            assert_eq!(errors, 0);
        }

        assert_eq!(unreachable.calls(), 2);
        assert_eq!(used_at(&store), Vec::<i64>::new());
    }

    #[test]
    fn a_hit_records_its_use_at_most_once_a_day() {
        let mut store = Store::open_in_memory().unwrap();
        let model = Counted::answering("{}");
        let schema = json!({"type": "object"});
        ask(&mut store, &model, &request(&schema), T0).0.unwrap();

        ask(&mut store, &model, &request(&schema), at(1, -1)).0.unwrap();
        let within_a_day = used_at(&store);
        ask(&mut store, &model, &request(&schema), at(1, 0)).0.unwrap();
        let a_day_later = used_at(&store);

        assert_eq!(within_a_day, [T0.as_millis()]);
        assert_eq!(a_day_later, [at(1, 0).as_millis()]);
        assert_eq!(model.calls(), 1);
    }

    #[test]
    fn pruning_deletes_answers_unused_for_30_days_and_keeps_newer_ones() {
        let mut store = Store::open_in_memory().unwrap();
        let model = Counted::answering("{}");
        let (old, new) = (json!({"old": true}), json!({"new": true}));
        ask(&mut store, &model, &request(&old), T0).0.unwrap();
        ask(&mut store, &model, &request(&new), at(1, 0)).0.unwrap();

        let on_day_30 = Cached::prune(&mut store, at(30, 0)).unwrap();
        let after_day_30 = Cached::prune(&mut store, at(30, 1)).unwrap();

        assert_eq!((on_day_30, after_day_30), (0, 1));
        assert_eq!(used_at(&store), [at(1, 0).as_millis()]);
        ask(&mut store, &model, &request(&new), at(30, 1)).0.unwrap();
        assert_eq!(model.calls(), 2, "the newer answer is still cached");
    }

    #[test]
    fn a_cache_that_cannot_be_written_still_returns_the_answer() {
        let mut store = Store::open_in_memory().unwrap();
        store.read(|conn| Ok(conn.pragma_update(None, "query_only", true)?)).unwrap();
        let model = Counted::answering("{}");
        let schema = json!({"type": "object"});

        let (first, first_errors) = ask(&mut store, &model, &request(&schema), T0);
        let (second, second_errors) = ask(&mut store, &model, &request(&schema), T0);

        assert_eq!(first.unwrap().content, "{}");
        assert_eq!(second.unwrap().answered_by, AnsweredBy::Model(Timings::default()));
        assert_eq!((first_errors, second_errors, model.calls()), (1, 1, 2));
    }

    #[test]
    fn a_cache_that_cannot_be_read_asks_the_model() {
        let mut store = Store::open_in_memory().unwrap();
        store.write(|tx| Ok(tx.execute("DROP TABLE call_cache", [])?)).unwrap();
        let model = Counted::answering("{}");
        let schema = json!({"type": "object"});

        let (answer, errors) = ask(&mut store, &model, &request(&schema), T0);

        assert_eq!(answer.unwrap().content, "{}");
        assert_eq!((errors, model.calls()), (2, 1), "the read and the write both failed");
    }
}
