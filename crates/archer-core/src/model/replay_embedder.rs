use std::collections::HashMap;

use super::{Embedder, Embeddings, ModelError};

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

#[cfg(test)]
mod tests {
    use super::*;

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
}
