//! Questions about one indexed tree. The tree's paths and blobs are held in memory; each
//! question is one query, limited in SQL to the tree's blobs.

use std::ops::RangeInclusive;
use std::rc::Rc;

use rusqlite::types::Value;
use rusqlite::vtab::array::Array;
use rusqlite::{OptionalExtension, Row, params};

use super::{
    Definition, DefinitionKind, Import, IndexError, IndexSummary, IndexedTree, Located, Outcome,
    Reference, ReferenceKind,
};
use crate::escape;
use crate::store::Store;

struct DefinitionRow {
    name: String,
    kind: String,
    line_start: u32,
    line_end: u32,
    signature: String,
}

impl DefinitionRow {
    const COLUMNS: &str = "name, kind, line_start, line_end, signature";
    /// [`Self::COLUMNS`] of a table named `d`.
    const COLUMNS_OF_D: &str = "d.name, d.kind, d.line_start, d.line_end, d.signature";

    /// Reads the columns in [`Self::COLUMNS`], starting at `first`.
    fn read(row: &Row<'_>, first: usize) -> rusqlite::Result<DefinitionRow> {
        Ok(DefinitionRow {
            name: row.get(first)?,
            kind: row.get(first + 1)?,
            line_start: row.get(first + 2)?,
            line_end: row.get(first + 3)?,
            signature: row.get(first + 4)?,
        })
    }

    fn parse(self) -> Result<Definition, IndexError> {
        let kind = DefinitionKind::parse(&self.kind).ok_or_else(|| IndexError::InvalidRow {
            detail: format!("an unknown definition kind `{}`", escape::for_display(&self.kind)),
        })?;
        Ok(Definition {
            name: self.name,
            kind,
            lines: self.line_start..=self.line_end,
            signature: self.signature,
        })
    }
}

/// `limit` as SQL takes it; a limit past what SQL can count means none.
fn sql_limit(limit: usize) -> i64 {
    i64::try_from(limit).unwrap_or(-1)
}

fn reference_kind(text: &str) -> Result<ReferenceKind, IndexError> {
    ReferenceKind::parse(text).ok_or_else(|| IndexError::InvalidRow {
        detail: format!("an unknown reference kind `{}`", escape::for_display(text)),
    })
}

impl IndexedTree {
    /// What indexing the tree found and did.
    #[must_use]
    pub(crate) fn summary(&self) -> &IndexSummary {
        &self.summary
    }

    /// The paths of the tree's files in a language the index reads, in no particular order,
    /// except those missing from the repository or out of time. Files too large to parse
    /// are among them.
    pub(crate) fn paths(&self) -> impl Iterator<Item = &str> {
        self.blob_of_path.keys().map(String::as_str)
    }

    /// Forgets every file at a path `keep` refuses, so that no answer holds it.
    pub(crate) fn retain_paths(&mut self, keep: impl Fn(&str) -> bool) {
        self.blob_of_path.retain(|path, _| keep(path));
        self.out_of_time.retain(|path| keep(path));
        self.paths_of_blob.retain(|_, paths| {
            paths.retain(|path| keep(path));
            !paths.is_empty()
        });
        self.blob_ids = Rc::new(self.paths_of_blob.keys().copied().map(Value::from).collect());
    }

    /// Whether the tree's file at `path` was parsed: it is in a language the index reads,
    /// and was neither too large to parse nor out of time nor missing. A file with no
    /// symbols in it is still indexed.
    ///
    /// # Errors
    ///
    /// [`IndexError::Store`] when the database fails, or [`IndexError::InvalidRow`].
    pub(crate) fn indexes(&self, store: &Store, path: &str) -> Result<bool, IndexError> {
        Ok(self.outcome_of(store, path)? == Some(Outcome::Indexed))
    }

    /// Whether the tree's file at `path` was not parsed because it was too large or ran out
    /// of time.
    ///
    /// # Errors
    ///
    /// [`IndexError::Store`] when the database fails, or [`IndexError::InvalidRow`].
    pub(crate) fn gave_up_on(&self, store: &Store, path: &str) -> Result<bool, IndexError> {
        Ok(self.outcome_of(store, path)?.is_some_and(|outcome| outcome != Outcome::Indexed))
    }

    fn outcome_of(&self, store: &Store, path: &str) -> Result<Option<Outcome>, IndexError> {
        if self.out_of_time.contains(path) {
            return Ok(Some(Outcome::TimedOut));
        }
        let Some(blob) = self.blob_of_path.get(path) else { return Ok(None) };
        let outcome: Option<String> = store.read(|conn| {
            Ok(conn
                .prepare_cached("SELECT outcome FROM indexed_blobs WHERE id = ?1")?
                .query_row([blob], |row| row.get(0))
                .optional()?)
        })?;
        outcome.map(|outcome| Outcome::parse(&outcome)).transpose()
    }

    /// The definitions in the file at `path` that overlap `lines`, in reading order. Empty
    /// when the tree has no such file or its language is not indexed.
    ///
    /// # Errors
    ///
    /// [`IndexError::Store`] when the database fails, or [`IndexError::InvalidRow`].
    pub(crate) fn definitions_in(
        &self,
        store: &Store,
        path: &str,
        lines: RangeInclusive<u32>,
    ) -> Result<Vec<Definition>, IndexError> {
        let Some(blob) = self.blob_of_path.get(path) else { return Ok(Vec::new()) };
        let rows = store.read(|conn| {
            let mut statement = conn.prepare_cached(&format!(
                "SELECT {} FROM definitions
                 WHERE blob_id = ?1 AND line_start <= ?2 AND line_end >= ?3",
                DefinitionRow::COLUMNS
            ))?;
            let rows = statement
                .query_map(params![blob, lines.end(), lines.start()], |row| {
                    DefinitionRow::read(row, 0)
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            Ok(rows)
        })?;
        let mut definitions =
            rows.into_iter().map(DefinitionRow::parse).collect::<Result<Vec<_>, _>>()?;
        definitions.sort_by(Definition::reading_order);
        Ok(definitions)
    }

    /// At most `limit` of the definitions named `name` in the tree, sorted by path and then
    /// as [`IndexedTree::definitions_in`] orders them. The database chooses which, by git's
    /// id for the file's content and then by line, so the choice depends only on the tree.
    ///
    /// # Errors
    ///
    /// [`IndexError::Store`] when the database fails, or [`IndexError::InvalidRow`].
    pub(crate) fn definitions_named(
        &self,
        store: &Store,
        name: &str,
        limit: usize,
    ) -> Result<Vec<Located<Definition>>, IndexError> {
        let blobs = self.blob_ids();
        let rows = store.read(|conn| {
            let mut statement = conn.prepare_cached(&format!(
                "SELECT d.blob_id, {} FROM definitions d JOIN indexed_blobs b ON b.id = d.blob_id
                 WHERE d.name = ?1 AND d.blob_id IN rarray(?2)
                 ORDER BY b.oid, d.line_start, d.line_end DESC
                 LIMIT ?3",
                DefinitionRow::COLUMNS_OF_D
            ))?;
            let rows = statement
                .query_map((name, blobs, sql_limit(limit)), |row| {
                    Ok((row.get::<_, i64>(0)?, DefinitionRow::read(row, 1)?))
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            Ok(rows)
        })?;
        let mut found = Vec::new();
        for (blob, row) in rows {
            let definition = row.parse()?;
            found.extend(self.located(blob, &definition));
        }
        found.sort_by(|a, b| {
            a.path.cmp(&b.path).then_with(|| Definition::reading_order(&a.item, &b.item))
        });
        found.truncate(limit);
        Ok(found)
    }

    /// At most `limit` of the uses of `name` in the tree, sorted by path, then line, then
    /// kind. The database chooses which: calls first, then uses as a type, then others, each
    /// by git's id for the file's content and then by line, so the choice depends only on the
    /// tree.
    ///
    /// # Errors
    ///
    /// [`IndexError::Store`] when the database fails, or [`IndexError::InvalidRow`].
    pub(crate) fn references_to(
        &self,
        store: &Store,
        name: &str,
        limit: usize,
    ) -> Result<Vec<Located<Reference>>, IndexError> {
        let blobs = self.blob_ids();
        let rows = store.read(|conn| {
            let mut statement = conn.prepare_cached(
                "SELECT r.blob_id, r.line, r.kind FROM symbol_references r
                 JOIN indexed_blobs b ON b.id = r.blob_id
                 WHERE r.name = ?1 AND r.blob_id IN rarray(?2)
                 ORDER BY CASE r.kind WHEN 'call' THEN 0 WHEN 'type' THEN 1 ELSE 2 END, b.oid, r.line
                 LIMIT ?3",
            )?;
            let rows = statement
                .query_map((name, blobs, sql_limit(limit)), |row| {
                    Ok((row.get::<_, i64>(0)?, row.get::<_, u32>(1)?, row.get::<_, String>(2)?))
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            Ok(rows)
        })?;
        let mut found = Vec::new();
        for (blob, line, kind) in rows {
            let reference = Reference { line, name: name.to_owned(), kind: reference_kind(&kind)? };
            found.extend(self.located(blob, &reference));
        }
        found.sort_by(|a, b| (&a.path, &a.item).cmp(&(&b.path, &b.item)));
        found.truncate(limit);
        Ok(found)
    }

    /// The uses of names on `lines` of the file at `path`, sorted by line, then name, then
    /// kind. Empty when the tree has no such file or its language is not indexed.
    ///
    /// # Errors
    ///
    /// [`IndexError::Store`] when the database fails, or [`IndexError::InvalidRow`].
    pub(crate) fn references_in(
        &self,
        store: &Store,
        path: &str,
        lines: RangeInclusive<u32>,
    ) -> Result<Vec<Reference>, IndexError> {
        let Some(blob) = self.blob_of_path.get(path) else { return Ok(Vec::new()) };
        let rows = store.read(|conn| {
            let mut statement = conn.prepare_cached(
                "SELECT line, name, kind FROM symbol_references
                 WHERE blob_id = ?1 AND line BETWEEN ?2 AND ?3",
            )?;
            let rows = statement
                .query_map(params![blob, lines.start(), lines.end()], |row| {
                    Ok((row.get::<_, u32>(0)?, row.get::<_, String>(1)?, row.get::<_, String>(2)?))
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            Ok(rows)
        })?;
        let mut references = rows
            .into_iter()
            .map(|(line, name, kind)| Ok(Reference { line, name, kind: reference_kind(&kind)? }))
            .collect::<Result<Vec<_>, IndexError>>()?;
        references.sort();
        Ok(references)
    }

    /// What the file at `path` imports, by line. Empty when the tree has no such file or its
    /// language is not indexed.
    ///
    /// # Errors
    ///
    /// [`IndexError::Store`] when the database fails.
    pub(crate) fn imports_of(&self, store: &Store, path: &str) -> Result<Vec<Import>, IndexError> {
        let Some(blob) = self.blob_of_path.get(path) else { return Ok(Vec::new()) };
        Ok(store.read(|conn| {
            let mut statement = conn.prepare_cached(
                "SELECT module, line FROM imports WHERE blob_id = ?1 ORDER BY line, module",
            )?;
            let imports = statement
                .query_map([blob], |row| Ok(Import { module: row.get(0)?, line: row.get(1)? }))?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            Ok(imports)
        })?)
    }

    /// The ids of the tree's indexed blobs, as one query parameter.
    fn blob_ids(&self) -> Array {
        Rc::clone(&self.blob_ids)
    }

    /// `item` at every path of the tree whose content is `blob`.
    fn located<'a, T: Clone>(
        &'a self,
        blob: i64,
        item: &'a T,
    ) -> impl Iterator<Item = Located<T>> + 'a {
        self.paths_of_blob
            .get(&blob)
            .into_iter()
            .flatten()
            .map(|path| Located { path: path.clone(), item: item.clone() })
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::Path;
    use std::process::Command;

    use tempfile::TempDir;

    use super::super::update;
    use super::*;
    use crate::git::Repo;
    use crate::time::Timestamp;

    const T0: Timestamp = Timestamp::from_millis(1_700_000_000_000);

    fn run_git(dir: &Path, args: &[&str]) -> String {
        let output = Command::new("git")
            .args(args)
            .current_dir(dir)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_AUTHOR_NAME", "Ada Author")
            .env("GIT_AUTHOR_EMAIL", "ada@example.com")
            .env("GIT_COMMITTER_NAME", "Cy Committer")
            .env("GIT_COMMITTER_EMAIL", "cy@example.com")
            .output()
            .expect("git runs");
        assert!(output.status.success(), "git failed: {}", String::from_utf8_lossy(&output.stderr));
        String::from_utf8(output.stdout).expect("utf-8 output").trim_end().to_owned()
    }

    fn reference(line: u32, name: &str, kind: ReferenceKind) -> Reference {
        Reference { line, name: name.to_owned(), kind }
    }

    #[test]
    fn references_in_a_line_range_are_listed_by_line_then_name() {
        let dir = TempDir::new().expect("temp dir");
        run_git(dir.path(), &["init", "-q", "-b", "main"]);
        fs::write(
            dir.path().join("lib.rs"),
            "\
fn pay(order: Order) -> u32 {
    let total = sum(order);
    refund(audit(total))
}

fn later() {
    after();
}
",
        )
        .expect("write file");
        run_git(dir.path(), &["add", "-A"]);
        run_git(dir.path(), &["commit", "-q", "-m", "Commit"]);
        let repo = Repo::discover(dir.path()).expect("discover");
        let mut store = Store::open_in_memory().expect("store");
        let indexed = update(&mut store, &repo, "HEAD", T0).expect("update");

        let found = indexed.references_in(&store, "lib.rs", 2..=3).expect("query");
        let unknown = indexed.references_in(&store, "nowhere.rs", 1..=9).expect("query");

        assert_eq!(
            found,
            [
                reference(2, "sum", ReferenceKind::Call),
                reference(3, "audit", ReferenceKind::Call),
                reference(3, "refund", ReferenceKind::Call),
            ]
        );
        assert_eq!(unknown, []);
    }

    #[test]
    fn a_file_is_indexed_when_parsed_even_with_no_symbols_but_not_when_too_large_though_listed() {
        let dir = TempDir::new().expect("temp dir");
        run_git(dir.path(), &["init", "-q", "-b", "main"]);
        fs::write(dir.path().join("empty.rs"), "// nothing here\n").expect("write file");
        fs::write(dir.path().join("huge.rs"), "//".repeat(600_000)).expect("write file");
        fs::write(dir.path().join("shop.rb"), "def pay; end\n").expect("write file");
        run_git(dir.path(), &["add", "-A"]);
        run_git(dir.path(), &["commit", "-q", "-m", "Commit"]);
        let repo = Repo::discover(dir.path()).expect("discover");
        let mut store = Store::open_in_memory().expect("store");
        let indexed = update(&mut store, &repo, "HEAD", T0).expect("update");

        let answers = ["empty.rs", "huge.rs", "shop.rb", "nowhere.rs"]
            .map(|path| indexed.indexes(&store, path).expect("query"));

        assert_eq!(answers, [true, false, false, false]);
        let mut paths: Vec<&str> = indexed.paths().collect();
        paths.sort_unstable();
        assert_eq!(paths, ["empty.rs", "huge.rs"]);
    }
}
