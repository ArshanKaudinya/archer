//! The languages the code index parses, and the rules it parses each one with.

use std::path::Path;

use tree_sitter::Node;

use super::extract::{Deadline, TimedOut};
use super::{DefinitionKind, Import, ReferenceKind, go, javascript, python, rust};

/// A language the code index can parse.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum Language {
    Go,
    Python,
    Rust,
    JavaScript,
    TypeScript,
    Tsx,
}

impl Language {
    pub(crate) const ALL: [Language; 6] = [
        Language::Go,
        Language::Python,
        Language::Rust,
        Language::JavaScript,
        Language::TypeScript,
        Language::Tsx,
    ];

    /// The language of the file at `path`, judged by its extension.
    pub(crate) fn of_path(path: &str) -> Option<Language> {
        let extension = Path::new(path).extension()?.to_str()?;
        Language::ALL
            .into_iter()
            .find(|language| language.grammar().extensions.contains(&extension))
    }

    /// As stored in `indexed_blobs.language`.
    pub(crate) fn as_str(self) -> &'static str {
        self.grammar().name
    }

    pub(crate) fn grammar(self) -> &'static Grammar {
        match self {
            Language::Go => &go::GRAMMAR,
            Language::Python => &python::GRAMMAR,
            Language::Rust => &rust::GRAMMAR,
            Language::JavaScript => &javascript::JAVASCRIPT,
            Language::TypeScript => &javascript::TYPESCRIPT,
            Language::Tsx => &javascript::TSX,
        }
    }
}

/// Turns a node captured as `@import` into the modules it imports, checking the deadline as
/// it goes.
pub(crate) type ReadImports =
    fn(Node<'_>, &[u8], Deadline, &mut Vec<Import>) -> Result<(), TimedOut>;

/// Everything the index needs to know about one language. Adding a language means adding
/// one of these and a variant of [`Language`].
pub(crate) struct Grammar {
    pub(crate) name: &'static str,
    /// Raised whenever this language's extraction changes, so its blobs are parsed again.
    pub(crate) indexer_version: u32,
    pub(crate) extensions: &'static [&'static str],
    pub(crate) tree_sitter: fn() -> tree_sitter::Language,
    /// Compiled as one query. When several patterns capture the same definition the first
    /// wins, as in tree-sitter's tags convention, so Archer's corrections come before the
    /// grammar's published tags query. A correction captured as `@not_a_definition` says a
    /// node is not a definition at all. A definition's lines are those of the node captured
    /// as `@span` when its pattern has one, such as a function with its decorators. Its
    /// signature stops at the last token before the node captured as `@body`, when its
    /// pattern has one, for a body that is not in [`Grammar::body_field`], such as the fields
    /// of a Go struct or the body of a function assigned to a name. `(#adjacent? @a @b)`
    /// keeps a match only when nothing but whitespace separates the two captured nodes.
    pub(crate) queries: &'static [&'static str],
    /// The `@definition.*` capture names this language uses. `@name` captures the name.
    pub(crate) definitions: &'static [(&'static str, DefinitionKind)],
    /// The `@reference.*` capture names this language uses. `@name` captures the name.
    pub(crate) references: &'static [(&'static str, ReferenceKind)],
    /// The field that holds a definition's body: its signature is everything before it, but
    /// for a comment just before it.
    pub(crate) body_field: &'static str,
    pub(crate) imports: ReadImports,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_language_is_judged_by_its_extension() {
        assert_eq!(Language::of_path("src/main.rs"), Some(Language::Rust));
        assert_eq!(Language::of_path("lib.rs"), Some(Language::Rust));
        assert_eq!(Language::of_path("src/main.rs.orig"), None);
        assert_eq!(Language::of_path("src/.rs"), None);
        assert_eq!(Language::of_path("rs"), None);
        assert_eq!(Language::of_path("README.md"), None);
        assert_eq!(Language::of_path("app/main.py"), Some(Language::Python));
        assert_eq!(Language::of_path("typings/os.pyi"), Some(Language::Python));
        assert_eq!(Language::of_path("app/main.pyc"), None);
        assert_eq!(Language::of_path("cmd/server/main.go"), Some(Language::Go));
        assert_eq!(Language::of_path("go.mod"), None);
    }

    #[test]
    fn javascript_typescript_and_tsx_are_judged_by_their_extensions() {
        for path in ["a.js", "a.mjs", "a.cjs", "src/a.jsx"] {
            assert_eq!(Language::of_path(path), Some(Language::JavaScript), "{path}");
        }
        for path in ["a.ts", "a.mts", "a.cts", "types/index.d.ts"] {
            assert_eq!(Language::of_path(path), Some(Language::TypeScript), "{path}");
        }
        assert_eq!(Language::of_path("src/App.tsx"), Some(Language::Tsx));
        assert_eq!(Language::of_path("a.json"), None);
    }
}
