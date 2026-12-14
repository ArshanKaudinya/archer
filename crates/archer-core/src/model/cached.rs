use std::sync::{Mutex, MutexGuard, PoisonError};

use rusqlite::types::Type;
use rusqlite::{OptionalExtension, params};

use super::{AnsweredBy, Backend, ChatRequest, ChatResponse, ModelError, StopReason, request_key};
use crate::index::{PRUNED_AFTER_UNUSED_MS, USE_RECORDED_EVERY_MS};
use crate::store::{Store, StoreError};
use crate::time::Timestamp;

/// A backend that answers a request its model has answered before from the `call_cache`
/// table, and keeps every new answer there, invalid ones included, so that no call is made
/// twice.
///
/// The cache only saves time, so it never fails a call: a read that fails asks the model,
/// and a write that fails drops the answer from the cache but still returns it. Both are
/// counted in [`Cached::errors`]. Model errors are never kept.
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
        let key = cache_key(request, self.model.model_id());
        if let Some(answer) = self.lock().answer(&key, self.now) {
            return Ok(answer);
        }
        let response = self.model.chat(request)?;
        self.lock().keep(&key, self.model.model_id(), &response, self.now);
        Ok(response)
    }

    fn kept_answer(&self, request: &ChatRequest<'_>) -> Option<ChatResponse> {
        self.lock().answer(&cache_key(request, self.model.model_id()), self.now)
    }

    fn model_id(&self) -> &str {
        self.model.model_id()
    }
}

impl Cache<'_> {
    /// The kept answer under `key`, if there is one and it can be read.
    fn answer(&mut self, key: &str, now: Timestamp) -> Option<ChatResponse> {
        let Ok(found) = look_up(self.store, key) else {
            self.errors += 1;
            return None;
        };
        let (answer, used_at) = found?;
        if now.as_millis().saturating_sub(used_at) >= USE_RECORDED_EVERY_MS
            && record_use(self.store, key, now).is_err()
        {
            self.errors += 1;
        }
        Some(answer)
    }

    fn keep(&mut self, key: &str, model: &str, response: &ChatResponse, now: Timestamp) {
        if insert(self.store, key, model, response, now).is_err() {
            self.errors += 1;
        }
    }
}

/// The key of `request` to `model`, which names the model's exact digest, so a model pulled
/// again under the same tag never answers from another's cache.
fn cache_key(request: &ChatRequest<'_>, model: &str) -> String {
    let mut hasher = blake3::Hasher::new();
    hasher.update(request_key(request).as_bytes());
    hasher.update(model.as_bytes());
    hasher.finalize().to_hex().to_string()
}

fn look_up(store: &Store, key: &str) -> Result<Option<(ChatResponse, i64)>, StoreError> {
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
                    let answer = ChatResponse {
                        content: row.get(0)?,
                        prompt_tokens: row.get(1)?,
                        output_tokens: row.get(2)?,
                        stop,
                        answered_by: AnsweredBy::Cache,
                    };
                    Ok((answer, row.get(4)?))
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
    response: &ChatResponse,
    now: Timestamp,
) -> Result<(), StoreError> {
    let stop = match response.stop {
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
                response.content,
                response.prompt_tokens,
                response.output_tokens,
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
