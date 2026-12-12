//! Questions about one indexed tree. The tree's paths and blobs are held in memory; each
//! question is one query, limited in SQL to the tree's blobs.

use std::ops::RangeInclusive;
use std::rc::Rc;

use rusqlite::types::Value;
use rusqlite::vtab::array::Array;
use rusqlite::{Row, params};

use super::{
    Definition, DefinitionKind, Import, IndexError, IndexSummary, IndexedTree, Located, Reference,
    ReferenceKind,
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

fn reference_kind(text: &str) -> Result<ReferenceKind, IndexError> {
    ReferenceKind::parse(text).ok_or_else(|| IndexError::InvalidRow {
        detail: format!("an unknown reference kind `{}`", escape::for_display(text)),
    })
}

impl IndexedTree {
    /// What indexing the tree found and did.
    #[must_use]
    pub fn summary(&self) -> &IndexSummary {
        &self.summary
    }

    /// The definitions in the file at `path` that overlap `lines`, in reading order. Empty
    /// when the tree has no such file or its language is not indexed.
    ///
    /// # Errors
    ///
    /// [`IndexError::Store`] when the database fails, or [`IndexError::InvalidRow`].
    pub fn definitions_in(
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

    /// The definitions named `name` in the tree, sorted by path and then as
    /// [`IndexedTree::definitions_in`] orders them, cut to the first `limit`.
    ///
    /// # Errors
    ///
    /// [`IndexError::Store`] when the database fails, or [`IndexError::InvalidRow`].
    pub fn definitions_named(
        &self,
        store: &Store,
        name: &str,
        limit: usize,
    ) -> Result<Vec<Located<Definition>>, IndexError> {
        let blobs = self.blob_ids();
        let rows = store.read(|conn| {
            let mut statement = conn.prepare_cached(&format!(
                "SELECT blob_id, {} FROM definitions WHERE name = ?1 AND blob_id IN rarray(?2)",
                DefinitionRow::COLUMNS
            ))?;
            let rows = statement
                .query_map((name, blobs), |row| {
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

    /// The uses of `name` in the tree, sorted by path, then line, then kind, cut to the
    /// first `limit`.
    ///
    /// # Errors
    ///
    /// [`IndexError::Store`] when the database fails, or [`IndexError::InvalidRow`].
    pub fn references_to(
        &self,
        store: &Store,
        name: &str,
        limit: usize,
    ) -> Result<Vec<Located<Reference>>, IndexError> {
        let blobs = self.blob_ids();
        let rows = store.read(|conn| {
            let mut statement = conn.prepare_cached(
                "SELECT blob_id, line, kind FROM symbol_references
                 WHERE name = ?1 AND blob_id IN rarray(?2)",
            )?;
            let rows = statement
                .query_map((name, blobs), |row| {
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

    /// What the file at `path` imports, by line. Empty when the tree has no such file or its
    /// language is not indexed.
    ///
    /// # Errors
    ///
    /// [`IndexError::Store`] when the database fails.
    pub fn imports_of(&self, store: &Store, path: &str) -> Result<Vec<Import>, IndexError> {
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
        Rc::new(self.paths_of_blob.keys().copied().map(Value::from).collect())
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
