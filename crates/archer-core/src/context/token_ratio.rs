//! How many bytes of prompt make one token, measured per model from the token counts the
//! model server reports, and stored in `token_ratios`.
//!
//! The rule: the bytes of the whole prompt, system and user messages, divided by the
//! server's prompt token count. Ollama counts every prompt token, a prefix it reused from its
//! cache included, and its count also holds the chat template's own tokens, which the bytes
//! leave out. So the ratio of the text measured is at most the true one. But one ratio
//! serves every repository, and another's text may tokenize differently, so each review
//! moves it by at most one `STEP`, and a call whose prompt Ollama may have cut is planned
//! again rather than trusted (see `review`).
//!
//! A ratio is stored under the model's name with its tag, `qwen2.5-coder:14b`, never its
//! digest, so that a review, which knows the exact model, and `archer context`, which may
//! know only the configured name because the server is down, read the same row.
//!
//! Bytes rather than characters, because a token of non-Latin script is about one character
//! but three bytes: in bytes, every script lands in the same sane range.

use rusqlite::{Connection, OptionalExtension, params};

use crate::model::with_default_tag;
use crate::store::{Store, StoreError};
use crate::time::Timestamp;

/// Below this many measured tokens, the default ratio is used.
const MIN_MEASURED_TOKENS: u64 = 2000;
/// Past this many tokens, a row is halved, so recent reviews count most.
const HALVING_TOKENS: u64 = 1_000_000;
/// The most one review moves a ratio: by a factor of 21/20, the 5% of the window left
/// spare. A repository whose text tokenizes unusually then makes the prompts of every other
/// overrun their estimate by no more than the spare absorbs, while a lasting change still
/// doubles or halves the ratio in about 15 reviews.
const STEP: (u64, u64) = (21, 20);
/// The sane range of bytes per token: 1.5, as bytes over tokens, to 6.
const MIN_RATIO: (u64, u64) = (3, 2);
const MAX_RATIO: u64 = 6;
const DEFAULT_RATIO: u64 = 3;

/// How many bytes of prompt make one token for a model.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct TokenRatio {
    bytes: u64,
    tokens: u64,
}

impl TokenRatio {
    /// Three bytes per token, which code averages, for a model not measured yet.
    pub(crate) const DEFAULT: TokenRatio = TokenRatio { bytes: DEFAULT_RATIO, tokens: 1 };

    /// How many bytes make one token.
    #[must_use]
    #[expect(
        clippy::cast_precision_loss,
        reason = "a stored row is halved before passing a few million, far below 2^53"
    )]
    pub(crate) fn bytes_per_token(self) -> f64 {
        self.bytes as f64 / self.tokens as f64
    }

    /// The most bytes of prompt estimated to take at most `tokens`.
    #[must_use]
    pub(crate) fn bytes_within(self, tokens: u64) -> usize {
        let scaled = u128::from(tokens) * u128::from(self.bytes) / u128::from(self.tokens);
        usize::try_from(scaled).unwrap_or(usize::MAX)
    }

    /// The tokens `bytes` of prompt are estimated to take, rounded up.
    #[must_use]
    pub(crate) fn tokens(self, bytes: usize) -> u64 {
        let scaled = u128::from(u64::try_from(bytes).unwrap_or(u64::MAX)) * u128::from(self.tokens);
        u64::try_from(scaled.div_ceil(u128::from(self.bytes))).unwrap_or(u64::MAX)
    }

    /// Of `self` and `other`, the one that estimates more tokens for the same bytes.
    #[must_use]
    pub(crate) fn stricter(self, other: TokenRatio) -> TokenRatio {
        let own = u128::from(self.bytes) * u128::from(other.tokens);
        let others = u128::from(other.bytes) * u128::from(self.tokens);
        if others < own { other } else { self }
    }

    /// `bytes` over `tokens`, clamped into the sane range.
    pub(crate) fn clamped(bytes: u64, tokens: u64) -> TokenRatio {
        let (bytes, tokens) =
            if bytes.saturating_mul(MIN_RATIO.1) < tokens.saturating_mul(MIN_RATIO.0) {
                MIN_RATIO
            } else if bytes > tokens.saturating_mul(MAX_RATIO) {
                (MAX_RATIO, 1)
            } else {
                (bytes, tokens)
            };
        TokenRatio { bytes, tokens }
    }
}

/// The prompt bytes and tokens of one review.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Measurement {
    bytes: u64,
    tokens: u64,
}

impl Measurement {
    /// The measurement of `bytes` of prompt read as `tokens`, or `None` if their ratio is
    /// outside the sane range, which only a wrong count can give.
    pub(crate) fn new(bytes: u64, tokens: u64) -> Option<Measurement> {
        let sane = tokens > 0
            && bytes.saturating_mul(MIN_RATIO.1) >= tokens.saturating_mul(MIN_RATIO.0)
            && bytes <= tokens.saturating_mul(MAX_RATIO);
        sane.then_some(Measurement { bytes, tokens })
    }
}

/// The key `model`'s ratio is stored under: a configured name such as `qwen2.5-coder`, or
/// an exact model such as `qwen2.5-coder:latest@sha256:…`, both give `qwen2.5-coder:latest`.
fn key(model: &str) -> String {
    with_default_tag(model.split_once('@').map_or(model, |(name, _)| name))
}

/// Moves `model`'s row towards `measurement`, by at most one [`STEP`].
///
/// # Errors
///
/// Fails if the database fails.
pub(crate) fn record(
    store: &mut Store,
    model: &str,
    measurement: Measurement,
    now: Timestamp,
) -> Result<(), StoreError> {
    store.write(|tx| {
        let model = key(model);
        let (bytes, tokens) = next_row(stored(tx, &model)?, measurement);
        tx.execute(
            "INSERT INTO token_ratios (model, bytes, tokens, updated_at) VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT (model) DO UPDATE
             SET bytes = excluded.bytes, tokens = excluded.tokens, updated_at = excluded.updated_at",
            params![
                model,
                i64::try_from(bytes).unwrap_or(i64::MAX),
                i64::try_from(tokens).unwrap_or(i64::MAX),
                now.as_millis()
            ],
        )?;
        Ok(())
    })
}

/// The row after `measurement`: the average of `row` and `measurement`, weighted by their
/// tokens, kept within one [`STEP`] of the ratio of `row`, or of the default without one.
/// Both columns are halved while its tokens are past one million.
fn next_row(row: Option<(u64, u64)>, measurement: Measurement) -> (u64, u64) {
    let (weight, from) = match row {
        Some((bytes, tokens)) if tokens > 0 => (tokens, TokenRatio::clamped(bytes, tokens)),
        _ => (0, TokenRatio::DEFAULT),
    };
    let mut tokens = weight.saturating_add(measurement.tokens);
    let (from_bytes, from_tokens) = (u128::from(from.bytes), u128::from(from.tokens));
    let averaged = (u128::from(weight).saturating_mul(from_bytes) / from_tokens)
        .saturating_add(u128::from(measurement.bytes));
    let within = |numerator: u64, denominator: u64| {
        u128::from(tokens).saturating_mul(from_bytes).saturating_mul(u128::from(numerator))
            / (from_tokens * u128::from(denominator))
    };
    let (at_least, at_most) = (within(STEP.1, STEP.0), within(STEP.0, STEP.1));
    let mut bytes = u64::try_from(averaged.clamp(at_least, at_most)).unwrap_or(u64::MAX);
    while tokens > HALVING_TOKENS {
        bytes /= 2;
        tokens /= 2;
    }
    (bytes, tokens)
}

/// The ratio measured for `model`, or `None` until enough of its tokens have been measured.
///
/// # Errors
///
/// Fails if the database fails.
pub(crate) fn read(store: &Store, model: &str) -> Result<Option<TokenRatio>, StoreError> {
    let model = key(model);
    Ok(store.read(|conn| Ok(stored(conn, &model)?))?.and_then(|(bytes, tokens)| {
        (tokens >= MIN_MEASURED_TOKENS).then(|| TokenRatio::clamped(bytes, tokens))
    }))
}

/// The bytes and tokens stored for `model`, or `None` without a row or with a negative count,
/// which only a damaged row can hold.
fn stored(conn: &Connection, model: &str) -> Result<Option<(u64, u64)>, rusqlite::Error> {
    let row = conn
        .query_row("SELECT bytes, tokens FROM token_ratios WHERE model = ?1", [model], |row| {
            Ok((row.get::<_, i64>(0)?, row.get::<_, i64>(1)?))
        })
        .optional()?;
    Ok(row.and_then(|(bytes, tokens)| {
        Some((u64::try_from(bytes).ok()?, u64::try_from(tokens).ok()?))
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    const MODEL: &str = "qwen2.5-coder:14b@sha256:test";
    const T0: Timestamp = Timestamp::from_millis(1_765_532_400_000);

    fn row(store: &Store) -> Option<(i64, i64, i64)> {
        store
            .read(|conn| {
                Ok(conn
                    .query_row(
                        "SELECT bytes, tokens, updated_at FROM token_ratios WHERE model = ?1",
                        [key(MODEL)],
                        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
                    )
                    .optional()?)
            })
            .unwrap()
    }

    fn write_row(store: &mut Store, bytes: i64, tokens: i64) {
        store
            .write(|tx| {
                tx.execute(
                    "INSERT INTO token_ratios (model, bytes, tokens, updated_at)
                     VALUES (?1, ?2, ?3, 0)",
                    params![key(MODEL), bytes, tokens],
                )?;
                Ok(())
            })
            .unwrap();
    }

    #[test]
    fn uses_three_bytes_per_token_for_a_model_never_measured() {
        let store = Store::open_in_memory().unwrap();

        assert_eq!(read(&store, MODEL).unwrap(), None);
        let ratio = TokenRatio::DEFAULT;
        assert_eq!([0, 1, 3, 4, 3000].map(|bytes| ratio.tokens(bytes)), [0, 1, 1, 2, 1000]);
        assert!((ratio.bytes_per_token() - 3.0).abs() < f64::EPSILON);
    }

    #[test]
    fn adds_each_measurement_within_a_step_to_the_models_row() {
        let mut store = Store::open_in_memory().unwrap();
        let later = Timestamp::from_millis(T0.as_millis() + 1000);

        record(&mut store, MODEL, Measurement::new(5800, 1900).unwrap(), T0).unwrap();
        record(&mut store, MODEL, Measurement::new(5600, 1800).unwrap(), later).unwrap();

        assert_eq!(row(&store), Some((11_400, 3700, later.as_millis())));
        let ratio = read(&store, MODEL).unwrap().unwrap();
        assert_eq!(ratio.tokens(11_400), 3700);
        assert!((ratio.bytes_per_token() - 11_400.0 / 3700.0).abs() < 1e-12);
    }

    #[test]
    fn one_review_moves_the_ratio_by_at_most_five_percent() {
        let mut store = Store::open_in_memory().unwrap();

        record(&mut store, MODEL, Measurement::new(12_000, 2000).unwrap(), T0).unwrap();
        let up = read(&store, MODEL).unwrap().unwrap();
        record(&mut store, MODEL, Measurement::new(3000, 2000).unwrap(), T0).unwrap();
        let down = read(&store, MODEL).unwrap().unwrap();

        assert_eq!(row(&store), Some((12_000, 4000, T0.as_millis())));
        assert!((up.bytes_per_token() - 3.15).abs() < 1e-12, "{}", up.bytes_per_token());
        assert!((down.bytes_per_token() - 3.0).abs() < 1e-12, "{}", down.bytes_per_token());
    }

    #[test]
    fn a_review_with_many_tokens_moves_the_ratio_no_further() {
        let mut store = Store::open_in_memory().unwrap();
        write_row(&mut store, 300_000, 100_000);

        record(&mut store, MODEL, Measurement::new(5_400_000, 900_000).unwrap(), T0).unwrap();

        assert_eq!(row(&store), Some((3_150_000, 1_000_000, T0.as_millis())));
    }

    #[test]
    fn a_review_and_the_configured_name_share_one_row() {
        let mut store = Store::open_in_memory().unwrap();

        let exact = "qwen2.5-coder:latest@sha256:0123abcd";
        record(&mut store, exact, Measurement::new(6200, 2000).unwrap(), T0).unwrap();

        for name in ["qwen2.5-coder", "qwen2.5-coder:latest", exact] {
            let ratio = read(&store, name).unwrap().unwrap();
            assert_eq!(ratio.tokens(6200), 2000, "{name}");
        }
        assert_eq!(read(&store, "qwen2.5-coder:14b").unwrap(), None);
    }

    #[test]
    fn the_bytes_within_some_tokens_take_at_most_those_tokens() {
        let measured = TokenRatio::clamped(14_600, 3700);

        for ratio in [TokenRatio::DEFAULT, measured] {
            for tokens in [0, 1, 7, 1000, 4096] {
                let bytes = ratio.bytes_within(tokens);
                assert!(ratio.tokens(bytes) <= tokens);
                assert!(ratio.tokens(bytes + 1) >= tokens);
            }
        }
    }

    #[test]
    fn keeps_the_default_until_two_thousand_tokens_are_measured() {
        let mut store = Store::open_in_memory().unwrap();

        record(&mut store, MODEL, Measurement::new(6200, 1999).unwrap(), T0).unwrap();
        let under = read(&store, MODEL).unwrap();
        record(&mut store, MODEL, Measurement::new(4, 1).unwrap(), T0).unwrap();
        let at = read(&store, MODEL).unwrap();

        assert_eq!(under, None);
        assert_eq!(at.unwrap().tokens(6204), 2000);
    }

    #[test]
    fn halves_both_columns_when_the_tokens_pass_one_million() {
        let mut store = Store::open_in_memory().unwrap();
        write_row(&mut store, 4_000_000, 1_000_000);

        record(&mut store, MODEL, Measurement::new(8, 2).unwrap(), T0).unwrap();

        assert_eq!(row(&store), Some((2_000_004, 500_001, T0.as_millis())));
    }

    #[test]
    fn does_not_halve_at_exactly_one_million_tokens() {
        let mut store = Store::open_in_memory().unwrap();
        write_row(&mut store, 3_999_992, 999_998);

        record(&mut store, MODEL, Measurement::new(8, 2).unwrap(), T0).unwrap();

        assert_eq!(row(&store), Some((4_000_000, 1_000_000, T0.as_millis())));
    }

    #[test]
    fn rejects_a_measurement_outside_one_and_a_half_to_six_bytes_per_token() {
        assert_eq!(Measurement::new(3, 2), Some(Measurement { bytes: 3, tokens: 2 }));
        assert_eq!(Measurement::new(6000, 1000), Some(Measurement { bytes: 6000, tokens: 1000 }));
        assert_eq!(Measurement::new(2999, 2000), None);
        assert_eq!(Measurement::new(6001, 1000), None);
        assert_eq!(Measurement::new(100, 0), None);
        assert_eq!(Measurement::new(0, 0), None);
    }

    #[test]
    fn clamps_a_stored_ratio_outside_the_sane_range() {
        let mut low = Store::open_in_memory().unwrap();
        write_row(&mut low, 2000, 2000);
        let mut high = Store::open_in_memory().unwrap();
        write_row(&mut high, 100_000, 2000);

        assert_eq!(read(&low, MODEL).unwrap().unwrap().tokens(3000), 2000);
        assert_eq!(read(&high, MODEL).unwrap().unwrap().tokens(6000), 1000);
    }

    #[test]
    fn uses_the_default_for_a_row_with_negative_counts() {
        let mut store = Store::open_in_memory().unwrap();
        write_row(&mut store, -1, 5000);

        assert_eq!(read(&store, MODEL).unwrap(), None);
    }
}
