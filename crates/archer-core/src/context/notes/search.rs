//! Finding notes by meaning, with an embedding model on the local model server.
//!
//! Each note's vector is cached in `note_embeddings`, keyed by the blake3 of the exact text
//! embedded and the exact model, so only new and changed notes are embedded. The query is
//! not cached.

use std::collections::HashMap;
use std::time::Duration;

use rusqlite::{Connection, OptionalExtension, params};

use super::Note;
use crate::model::{Embedder, ModelError, OllamaEmbedder};
use crate::store::{Store, StoreError};
use crate::time::Timestamp;

/// The most notes one search finds.
pub const SEARCH_LIMIT: usize = 3;

/// nomic-embed-text scores unrelated English texts 0.3 to 0.5, so 0.6 sits clear of them.
/// A first value, to tune on real reviews.
const MIN_SIMILARITY: f64 = 0.6;

const MAX_QUERY_BYTES: usize = 8 * 1024;

/// How long the lookup of the embedding model may take. The server answers it from its list
/// of installed models without loading one, so a server slower than this is hung, and
/// waiting the review's model timeout for it would hold up every job.
const LOOKUP_TIMEOUT: Duration = Duration::from_secs(5);

/// The embedding model notes are searched with, or why there is none.
pub enum NoteEmbedder {
    /// `notes.embed_model` is unset.
    Off,
    /// The model is not installed in Ollama.
    NotInstalled {
        /// The model's name, as configured.
        model: String,
    },
    /// The installed model.
    Ready(Box<dyn Embedder>),
}

impl NoteEmbedder {
    /// The embedder `embed_model`, the setting `notes.embed_model`, names on the Ollama server
    /// at `model_url`, whose requests to embed may take `timeout`. Archer never pulls a model.
    ///
    /// # Errors
    ///
    /// Fails if the model server cannot be reached or read.
    pub fn connect(
        model_url: &str,
        embed_model: Option<&str>,
        timeout: Duration,
    ) -> Result<NoteEmbedder, ModelError> {
        let Some(model) = embed_model else {
            return Ok(NoteEmbedder::Off);
        };
        Ok(match OllamaEmbedder::connect(model_url, model, LOOKUP_TIMEOUT, timeout)? {
            Some(embedder) => NoteEmbedder::Ready(Box::new(embedder)),
            None => NoteEmbedder::NotInstalled { model: model.to_owned() },
        })
    }
}

/// What a search for notes by meaning came to. None of these fails a review.
#[derive(Debug)]
pub enum Search<'n> {
    /// The search ran; these notes were found, most similar first.
    Found(Vec<&'n Note>),
    /// `notes.embed_model` is unset.
    Off,
    /// The model is not installed in Ollama; `ollama pull <model>` installs it.
    NotInstalled {
        /// The model's name, as configured.
        model: String,
    },
    /// The model server was unreachable or answered badly, or the cache failed.
    Failed(SearchError),
}

/// Why a search for notes by meaning failed.
#[derive(Debug, thiserror::Error)]
pub enum SearchError {
    /// The embedding model could not be asked, or its answer was invalid.
    #[error(transparent)]
    Model(#[from] ModelError),
    /// The cache of vectors could not be read or written.
    #[error(transparent)]
    Store(#[from] StoreError),
}

/// At most `k` of `notes` whose cosine similarity to `query` reaches `MIN_SIMILARITY`,
/// most similar first and ties by path.
///
/// `notes` are those not already found by scope or links. `query` is cut to its first
/// 8 KiB.
pub fn search<'n>(
    store: &mut Store,
    embedder: &NoteEmbedder,
    notes: &[&'n Note],
    query: &str,
    k: usize,
) -> Search<'n> {
    let embedder = match embedder {
        NoteEmbedder::Off => return Search::Off,
        NoteEmbedder::NotInstalled { model } => {
            return Search::NotInstalled { model: model.clone() };
        }
        NoteEmbedder::Ready(embedder) => embedder.as_ref(),
    };
    match closest(store, embedder, notes, query, k) {
        Ok(found) => Search::Found(found),
        Err(SearchError::Model(ModelError::ModelNotFound { model })) => {
            Search::NotInstalled { model }
        }
        Err(error) => Search::Failed(error),
    }
}

fn closest<'n>(
    store: &mut Store,
    embedder: &dyn Embedder,
    notes: &[&'n Note],
    query: &str,
    k: usize,
) -> Result<Vec<&'n Note>, SearchError> {
    let query = capped(query).trim();
    if notes.is_empty() || query.is_empty() || k == 0 {
        return Ok(Vec::new());
    }
    let prefixes = TaskPrefixes::of(embedder.model_id());
    let query = format!("{}{query}", prefixes.query);
    let Some(query_vector) = embedder.embed(&[&query])?.into_vectors().pop() else {
        return Ok(Vec::new());
    };
    let texts: Vec<String> =
        notes.iter().map(|note| format!("{}{}", prefixes.document, embedded_text(note))).collect();
    let hashes: Vec<String> = texts.iter().map(|text| content_hash(text)).collect();
    let vectors = vectors(store, embedder, &texts, &hashes, query_vector.len())?;

    let mut scored: Vec<(f64, &Note)> = notes
        .iter()
        .zip(&hashes)
        .filter_map(|(note, hash)| {
            let similarity = cosine(&query_vector, vectors.get(hash.as_str())?);
            (similarity >= MIN_SIMILARITY).then_some((similarity, *note))
        })
        .collect();
    scored.sort_by(|a, b| b.0.total_cmp(&a.0).then_with(|| a.1.path.cmp(&b.1.path)));
    scored.truncate(k);
    Ok(scored.into_iter().map(|(_, note)| note).collect())
}

/// The vector of each text, by its hash: from the cache when one of `dimensions` values is
/// stored, and otherwise from the embedder, which are then cached.
fn vectors<'h>(
    store: &mut Store,
    embedder: &dyn Embedder,
    texts: &[String],
    hashes: &'h [String],
    dimensions: usize,
) -> Result<HashMap<&'h str, Vec<f32>>, SearchError> {
    let model = embedder.model_id();
    let mut vectors = store.read(|conn| {
        let mut found = HashMap::new();
        for hash in hashes {
            if let Some(vector) = cached(conn, hash, model, dimensions)? {
                found.insert(hash.as_str(), vector);
            }
        }
        Ok(found)
    })?;

    let mut missing: Vec<(&str, &str)> = Vec::new();
    for (hash, text) in hashes.iter().zip(texts) {
        if !vectors.contains_key(hash.as_str()) && !missing.iter().any(|(seen, _)| seen == hash) {
            missing.push((hash, text));
        }
    }
    if missing.is_empty() {
        return Ok(vectors);
    }
    let missing_texts: Vec<&str> = missing.iter().map(|(_, text)| *text).collect();
    let fresh = embedder.embed(&missing_texts)?.into_vectors();
    if let Some(vector) = fresh.first().filter(|vector| vector.len() != dimensions) {
        return Err(ModelError::InvalidResponse {
            detail: format!(
                "the notes' embeddings have {} values, but the query's has {dimensions}",
                vector.len()
            ),
        }
        .into());
    }
    store.write(|tx| {
        let now = Timestamp::now().as_millis();
        for ((hash, _), vector) in missing.iter().zip(&fresh) {
            tx.execute(
                "INSERT OR REPLACE INTO note_embeddings (content_hash, model, vector, created_at)
                 VALUES (?1, ?2, ?3, ?4)",
                params![hash, model, encoded(vector), now],
            )?;
        }
        Ok(())
    })?;
    vectors.extend(missing.into_iter().map(|(hash, _)| hash).zip(fresh));
    Ok(vectors)
}

/// The cached vector, or `None` when there is none or it is not `dimensions` finite values,
/// so that it is embedded again and replaced. A value that is not a blob is no vector.
fn cached(
    conn: &Connection,
    hash: &str,
    model: &str,
    dimensions: usize,
) -> Result<Option<Vec<f32>>, StoreError> {
    let bytes: Option<Vec<u8>> = conn
        .query_row(
            "SELECT vector FROM note_embeddings WHERE content_hash = ?1 AND model = ?2",
            params![hash, model],
            |row| Ok(row.get_ref(0)?.as_blob().ok().map(<[u8]>::to_vec)),
        )
        .optional()?
        .flatten();
    Ok(bytes.and_then(|bytes| {
        if bytes.len() != dimensions * size_of::<f32>() {
            return None;
        }
        let vector: Vec<f32> = bytes
            .chunks_exact(size_of::<f32>())
            .map(|chunk| f32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]))
            .collect();
        vector.iter().all(|value| value.is_finite()).then_some(vector)
    }))
}

fn encoded(vector: &[f32]) -> Vec<u8> {
    vector.iter().flat_map(|value| value.to_le_bytes()).collect()
}

/// The texts an embedding model was trained to see before what it embeds, to tell a query
/// from a document searched.
#[derive(Debug, PartialEq, Eq)]
struct TaskPrefixes {
    document: &'static str,
    query: &'static str,
}

impl TaskPrefixes {
    /// nomic-embed-text's model card requires `search_document: ` before each text searched
    /// and `search_query: ` before the query. Other models get no prefix.
    fn of(model_id: &str) -> TaskPrefixes {
        const NOMIC: &str = "nomic-embed-text";
        let is_nomic = model_id == NOMIC
            || model_id.strip_prefix(NOMIC).is_some_and(|rest| rest.starts_with(':'));
        if is_nomic {
            TaskPrefixes { document: "search_document: ", query: "search_query: " }
        } else {
            TaskPrefixes { document: "", query: "" }
        }
    }
}

/// What is embedded for a note, before any task prefix: its body, after its type and tags,
/// so that they count.
fn embedded_text(note: &Note) -> String {
    let mut text = note.kind.as_str().to_owned();
    if !note.tags.is_empty() {
        text.push_str("\ntags: ");
        text.push_str(&note.tags.join(", "));
    }
    text.push_str("\n\n");
    text.push_str(&note.body);
    text
}

fn content_hash(text: &str) -> String {
    blake3::hash(text.as_bytes()).to_hex().to_string()
}

/// The first [`MAX_QUERY_BYTES`] of `query`, cut at a character boundary.
fn capped(query: &str) -> &str {
    let mut end = query.len().min(MAX_QUERY_BYTES);
    while !query.is_char_boundary(end) {
        end -= 1;
    }
    &query[..end]
}

/// The cosine of the angle between `a` and `b`, or 0 when either is all zeros. Summed in
/// `f64`, so that large finite values cannot overflow.
fn cosine(a: &[f32], b: &[f32]) -> f64 {
    let (mut dot, mut a_norm, mut b_norm) = (0.0, 0.0, 0.0);
    for (&x, &y) in a.iter().zip(b) {
        let (x, y) = (f64::from(x), f64::from(y));
        dot += x * y;
        a_norm += x * x;
        b_norm += y * y;
    }
    if a_norm == 0.0 || b_norm == 0.0 {
        return 0.0;
    }
    dot / (a_norm.sqrt() * b_norm.sqrt())
}

#[cfg(test)]
mod tests {
    use std::net::{TcpListener, TcpStream};
    use std::sync::{Arc, Mutex};

    use super::*;
    use crate::context::notes::NoteKind;
    use crate::model::{Embeddings, ReplayEmbedder};

    const QUERY: &str = "a refund is issued for a partial capture";
    const MODEL: &str = "all-minilm:latest@sha256:aaaa";

    fn note(path: &str, body: &str) -> Note {
        let name = path.rsplit('/').next().unwrap().trim_end_matches(".md").to_owned();
        Note {
            name,
            path: path.to_owned(),
            scope: Vec::new(),
            kind: NoteKind::Invariant,
            tags: Vec::new(),
            body: body.to_owned(),
            links: Vec::new(),
        }
    }

    /// A replay embedder that records the texts of each call.
    #[derive(Clone)]
    struct Recorded {
        replay: ReplayEmbedder,
        calls: Arc<Mutex<Vec<Vec<String>>>>,
    }

    impl Recorded {
        fn calls(&self) -> Vec<Vec<String>> {
            self.calls.lock().unwrap().clone()
        }
    }

    impl Embedder for Recorded {
        fn embed(&self, texts: &[&str]) -> Result<Embeddings, ModelError> {
            self.calls.lock().unwrap().push(texts.iter().map(|text| (*text).to_owned()).collect());
            self.replay.embed(texts)
        }

        fn model_id(&self) -> &str {
            self.replay.model_id()
        }
    }

    /// An embedder giving the query `[1, 0]` and each note its vector.
    fn embedder(model: &str, notes: &[(&Note, [f32; 2])]) -> Recorded {
        let vectors = notes
            .iter()
            .map(|(note, vector)| (embedded_text(note), vector.to_vec()))
            .chain([(QUERY.to_owned(), vec![1.0, 0.0])]);
        Recorded {
            replay: ReplayEmbedder::new(model, vectors),
            calls: Arc::new(Mutex::new(Vec::new())),
        }
    }

    fn ready(embedder: &Recorded) -> NoteEmbedder {
        NoteEmbedder::Ready(Box::new(embedder.clone()))
    }

    fn found_paths(search: Search<'_>) -> Vec<String> {
        match search {
            Search::Found(notes) => notes.iter().map(|note| note.path.clone()).collect(),
            other => panic!("expected notes, got {other:?}"),
        }
    }

    fn search_all<'n>(
        store: &mut Store,
        embedder: &NoteEmbedder,
        notes: &'n [Note],
        k: usize,
    ) -> Search<'n> {
        let notes: Vec<&Note> = notes.iter().collect();
        search(store, embedder, &notes, QUERY, k)
    }

    #[test]
    fn finds_the_notes_that_reach_the_threshold_most_similar_first() {
        let notes = [
            note("n/far.md", "Logs are JSON."),
            note("n/close.md", "Captures can be partial."),
            note("n/same.md", "A refund never exceeds the capture."),
            note("n/at_threshold.md", "Refunds are idempotent."),
        ];
        let replay = embedder(
            MODEL,
            &[
                (&notes[0], [1.0, 2.0]),
                (&notes[1], [4.0, 3.0]),
                (&notes[2], [2.0, 0.0]),
                (&notes[3], [3.0, 4.0]),
            ],
        );
        let mut store = Store::open_in_memory().unwrap();

        let found = search_all(&mut store, &ready(&replay), &notes, 10);

        assert_eq!(found_paths(found), ["n/same.md", "n/close.md", "n/at_threshold.md"]);
    }

    #[test]
    fn finds_at_most_k_notes_and_breaks_ties_by_path() {
        let notes = [
            note("n/d.md", "d"),
            note("n/c.md", "c"),
            note("n/b.md", "b"),
            note("n/a.md", "a"),
            note("n/best.md", "best"),
        ];
        let tied = [0.9, 0.1];
        let replay = embedder(
            MODEL,
            &[
                (&notes[0], tied),
                (&notes[1], tied),
                (&notes[2], tied),
                (&notes[3], tied),
                (&notes[4], [1.0, 0.0]),
            ],
        );
        let mut store = Store::open_in_memory().unwrap();

        let found = search_all(&mut store, &ready(&replay), &notes, SEARCH_LIMIT);

        assert_eq!(found_paths(found), ["n/best.md", "n/a.md", "n/b.md"]);
        assert!(found_paths(search_all(&mut store, &ready(&replay), &notes, 0)).is_empty());
    }

    #[test]
    fn embeds_type_and_tags_before_the_body() {
        let mut tagged = note("n/refunds.md", "A refund never exceeds the capture.");
        tagged.kind = NoteKind::Gotcha;
        tagged.tags = vec!["money".to_owned(), "refunds".to_owned()];
        assert_eq!(
            embedded_text(&tagged),
            "gotcha\ntags: money, refunds\n\nA refund never exceeds the capture."
        );
        assert_eq!(embedded_text(&note("n/plain.md", "Body.")), "invariant\n\nBody.");
    }

    #[test]
    fn nomic_embed_text_gets_its_task_prefixes_and_misses_unprefixed_vectors() {
        let nomic = "nomic-embed-text:latest@sha256:cccc";
        let notes = [note("n/a.md", "a")];
        let document = format!("search_document: {}", embedded_text(&notes[0]));
        let query = format!("search_query: {QUERY}");
        let replay = Recorded {
            replay: ReplayEmbedder::new(
                nomic,
                [(document.clone(), vec![1.0, 0.0]), (query.clone(), vec![1.0, 0.0])],
            ),
            calls: Arc::new(Mutex::new(Vec::new())),
        };
        let mut store = Store::open_in_memory().unwrap();
        let unprefixed = content_hash(&embedded_text(&notes[0]));
        store
            .write(|tx| {
                tx.execute(
                    "INSERT INTO note_embeddings (content_hash, model, vector, created_at)
                     VALUES (?1, ?2, ?3, 0)",
                    params![unprefixed, nomic, encoded(&[0.0, 1.0])],
                )?;
                Ok(())
            })
            .unwrap();

        let found = search_all(&mut store, &ready(&replay), &notes, 3);

        assert_eq!(found_paths(found), ["n/a.md"]);
        assert_eq!(replay.calls(), [vec![query], vec![document]]);
    }

    #[test]
    fn only_nomic_embed_text_gets_task_prefixes() {
        let nomic = TaskPrefixes { document: "search_document: ", query: "search_query: " };
        let none = TaskPrefixes { document: "", query: "" };
        for model in
            ["nomic-embed-text", "nomic-embed-text:latest@sha256:aaaa", "nomic-embed-text:v1.5"]
        {
            assert_eq!(TaskPrefixes::of(model), nomic, "{model}");
        }
        for model in [
            "all-minilm:latest@sha256:aaaa",
            "nomic-embed-text-v2:latest",
            "mxbai-embed-large",
            "my/nomic-embed-text:latest",
            "",
        ] {
            assert_eq!(TaskPrefixes::of(model), none, "{model}");
        }
    }

    #[test]
    fn a_second_search_embeds_only_the_query() {
        let notes = [note("n/a.md", "a"), note("n/b.md", "b")];
        let replay = embedder(MODEL, &[(&notes[0], [1.0, 0.0]), (&notes[1], [0.0, 1.0])]);
        let mut store = Store::open_in_memory().unwrap();

        let first = found_paths(search_all(&mut store, &ready(&replay), &notes, 3));
        let second = found_paths(search_all(&mut store, &ready(&replay), &notes, 3));

        assert_eq!(first, ["n/a.md"]);
        assert_eq!(second, first);
        let texts = |notes: &[Note]| notes.iter().map(embedded_text).collect::<Vec<_>>();
        assert_eq!(replay.calls(), [vec![QUERY.to_owned()], texts(&notes), vec![QUERY.to_owned()]]);
    }

    #[test]
    fn a_changed_note_is_embedded_again() {
        let notes = [note("n/a.md", "a"), note("n/b.md", "b")];
        let changed = [note("n/a.md", "a, edited"), note("n/b.md", "b")];
        let replay = embedder(
            MODEL,
            &[(&notes[0], [1.0, 0.0]), (&notes[1], [0.0, 1.0]), (&changed[0], [0.0, 1.0])],
        );
        let mut store = Store::open_in_memory().unwrap();

        search_all(&mut store, &ready(&replay), &notes, 3);
        let found = search_all(&mut store, &ready(&replay), &changed, 3);

        assert!(found_paths(found).is_empty());
        assert_eq!(replay.calls()[3], [embedded_text(&changed[0])]);
        assert_eq!(replay.calls().len(), 4);
    }

    #[test]
    fn another_model_misses_the_cache() {
        let notes = [note("n/a.md", "a")];
        let first = embedder(MODEL, &[(&notes[0], [1.0, 0.0])]);
        let second = embedder("all-minilm:latest@sha256:bbbb", &[(&notes[0], [1.0, 0.0])]);
        let mut store = Store::open_in_memory().unwrap();

        search_all(&mut store, &ready(&first), &notes, 3);
        search_all(&mut store, &ready(&second), &notes, 3);

        assert_eq!(second.calls(), [vec![QUERY.to_owned()], vec![embedded_text(&notes[0])]]);
    }

    #[test]
    fn a_cached_vector_of_the_wrong_length_or_not_finite_is_replaced() {
        let stored: [rusqlite::types::Value; 4] = [
            encoded(&[1.0, 0.0, 0.0]).into(),
            vec![0, 0, 128].into(),
            encoded(&[f32::NAN, 1.0]).into(),
            "not a blob".to_owned().into(),
        ];
        for stored in stored {
            let notes = [note("n/a.md", "a")];
            let replay = embedder(MODEL, &[(&notes[0], [1.0, 0.0])]);
            let mut store = Store::open_in_memory().unwrap();
            let hash = content_hash(&embedded_text(&notes[0]));
            store
                .write(|tx| {
                    tx.execute(
                        "INSERT INTO note_embeddings (content_hash, model, vector, created_at)
                         VALUES (?1, ?2, ?3, 0)",
                        params![hash, MODEL, stored],
                    )?;
                    Ok(())
                })
                .unwrap();

            let found = search_all(&mut store, &ready(&replay), &notes, 3);

            assert_eq!(found_paths(found), ["n/a.md"]);
            let row: Vec<u8> = store
                .read(|conn| {
                    Ok(conn.query_row(
                        "SELECT vector FROM note_embeddings WHERE content_hash = ?1",
                        [&hash],
                        |row| row.get(0),
                    )?)
                })
                .unwrap();
            assert_eq!(row, encoded(&[1.0, 0.0]));
        }
    }

    #[test]
    fn nothing_is_embedded_without_notes_or_with_a_blank_query() {
        let notes = [note("n/a.md", "a")];
        let replay = embedder(MODEL, &[(&notes[0], [1.0, 0.0])]);
        let mut store = Store::open_in_memory().unwrap();

        let none = search_all(&mut store, &ready(&replay), &[], 3);
        let blank = search(&mut store, &ready(&replay), &[&notes[0]], " \n ", 3);

        assert!(found_paths(none).is_empty());
        assert!(found_paths(blank).is_empty());
        assert!(replay.calls().is_empty());
    }

    #[test]
    fn the_query_is_cut_to_8_kib_at_a_character_boundary() {
        let query = "aé".repeat(4000);
        let cut = capped(&query);
        assert_eq!(cut.len(), 8191);
        assert!(query.starts_with(cut));
        assert_eq!(capped("short"), "short");

        let notes = [note("n/a.md", "a")];
        let long = format!("{QUERY}{}", " padding".repeat(2000));
        let replay = embedder(MODEL, &[(&notes[0], [1.0, 0.0])]);
        let mut store = Store::open_in_memory().unwrap();
        search(&mut store, &ready(&replay), &[&notes[0]], &long, 3);
        assert_eq!(replay.calls()[0], [capped(&long).trim()]);
    }

    #[test]
    fn off_and_not_installed_are_reported_without_embedding() {
        let notes = [note("n/a.md", "a")];
        let mut store = Store::open_in_memory().unwrap();

        let off = search_all(&mut store, &NoteEmbedder::Off, &notes, 3);
        let missing = NoteEmbedder::NotInstalled { model: "nomic-embed-text".to_owned() };
        let not_installed = search_all(&mut store, &missing, &notes, 3);

        assert!(matches!(off, Search::Off));
        assert!(
            matches!(not_installed, Search::NotInstalled { model } if model == "nomic-embed-text")
        );
        let unset = NoteEmbedder::connect("http://127.0.0.1:1", None, Duration::from_secs(1));
        assert!(matches!(unset, Ok(NoteEmbedder::Off)));
    }

    struct Failing(fn() -> ModelError);

    impl Embedder for Failing {
        fn embed(&self, _texts: &[&str]) -> Result<Embeddings, ModelError> {
            Err((self.0)())
        }

        fn model_id(&self) -> &str {
            MODEL
        }
    }

    #[test]
    fn a_model_removed_after_connecting_is_not_installed() {
        let notes = [note("n/a.md", "a")];
        let removed = NoteEmbedder::Ready(Box::new(Failing(|| ModelError::ModelNotFound {
            model: "nomic-embed-text".to_owned(),
        })));
        let mut store = Store::open_in_memory().unwrap();

        let found = search_all(&mut store, &removed, &notes, 3);

        assert!(matches!(found, Search::NotInstalled { model } if model == "nomic-embed-text"));
    }

    #[test]
    fn a_model_server_that_fails_or_answers_badly_fails_the_search() {
        let notes = [note("n/a.md", "a")];
        let mut store = Store::open_in_memory().unwrap();
        let unreachable = NoteEmbedder::Ready(Box::new(Failing(|| ModelError::Unreachable {
            url: "http://127.0.0.1:11434".to_owned(),
        })));
        let other_length = ReplayEmbedder::new(
            MODEL,
            [(QUERY.to_owned(), vec![1.0, 0.0]), (embedded_text(&notes[0]), vec![1.0, 0.0, 0.0])],
        );

        let failed = search_all(&mut store, &unreachable, &notes, 3);
        let mismatched =
            search_all(&mut store, &NoteEmbedder::Ready(Box::new(other_length)), &notes, 3);

        assert!(
            matches!(failed, Search::Failed(SearchError::Model(ModelError::Unreachable { .. }))),
            "{failed:?}"
        );
        assert!(
            matches!(
                mismatched,
                Search::Failed(SearchError::Model(ModelError::InvalidResponse { .. }))
            ),
            "{mismatched:?}"
        );
    }

    #[test]
    fn connecting_to_a_server_that_is_not_there_fails() {
        // A connected client's own port stays bound for the whole test, and nothing listens
        // on it.
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let client = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        let _accepted = listener.accept().unwrap();
        let url = format!("http://{}", client.local_addr().unwrap());

        let connected =
            NoteEmbedder::connect(&url, Some("nomic-embed-text"), Duration::from_secs(5));

        assert!(matches!(connected, Err(ModelError::Unreachable { .. })));
    }

    #[test]
    fn cosine_is_zero_for_a_zero_vector_and_does_not_overflow() {
        assert!((cosine(&[0.0, 0.0], &[1.0, 0.0])).abs() < f64::EPSILON);
        let large = [f32::MAX, f32::MAX];
        assert!((cosine(&large, &large) - 1.0).abs() < 1e-9);
    }
}
