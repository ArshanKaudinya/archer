//! The SQLite database: connections, transactions and schema migrations.

use std::fs::File;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::time::Duration;

use rusqlite::{Connection, ErrorCode, OpenFlags, Transaction, TransactionBehavior};

use crate::finding;

/// Migration *n* (counting from 1) moves the schema from version *n − 1* to *n*.
/// Released migrations are never edited.
const MIGRATIONS: &[Migration] = &[
    Migration { sql: include_str!("store/migrations/0001_initial.sql"), backfill: None },
    Migration { sql: include_str!("store/migrations/0002_context.sql"), backfill: None },
    Migration {
        sql: include_str!("store/migrations/0003_review.sql"),
        backfill: Some(finding::recompute_fingerprints),
    },
    Migration { sql: include_str!("store/migrations/0004_rounds.sql"), backfill: None },
    Migration { sql: include_str!("store/migrations/0005_dictated.sql"), backfill: None },
    Migration { sql: include_str!("store/migrations/0006_rule_pieces.sql"), backfill: None },
    Migration { sql: include_str!("store/migrations/0007_model_failures.sql"), backfill: None },
    Migration { sql: include_str!("store/migrations/0008_kinds.sql"), backfill: None },
    Migration { sql: include_str!("store/migrations/0009_failed_range.sql"), backfill: None },
    Migration { sql: include_str!("store/migrations/0010_request_checks.sql"), backfill: None },
];

struct Migration {
    sql: &'static str,
    /// Rewrites rows in a way SQL alone cannot, after `sql` and in the same transaction.
    backfill: Option<fn(&Connection) -> rusqlite::Result<()>>,
}

#[expect(
    clippy::cast_possible_truncation,
    reason = "the number of migrations will never approach u32::MAX"
)]
const SCHEMA_VERSION: u32 = MIGRATIONS.len() as u32;

const BUSY_TIMEOUT: Duration = Duration::from_millis(5000);

const SQLITE_HEADER: &[u8; 16] = b"SQLite format 3\0";

/// A connection to Archer's database at the current schema.
pub struct Store {
    conn: Connection,
    path: PathBuf,
}

impl Store {
    /// Opens the database at `path`, creating the file if it is missing, and brings it to
    /// the current schema. The parent directory must already exist.
    ///
    /// # Errors
    ///
    /// Fails if the file cannot be opened, is not an SQLite database, is in use by another
    /// process for too long, has a schema newer than this build of Archer supports, or
    /// cannot be migrated.
    pub fn open(path: &Path) -> Result<Store, StoreError> {
        // SQLite treats a file shorter than its header as empty and would overwrite it.
        check_header(path)?;
        // Without SQLITE_OPEN_URI, a file whose name starts with `file:` is still a file.
        let flags = OpenFlags::SQLITE_OPEN_READ_WRITE
            | OpenFlags::SQLITE_OPEN_CREATE
            | OpenFlags::SQLITE_OPEN_NO_MUTEX;
        let conn = Connection::open_with_flags(path, flags).map_err(|e| open_error(path, e))?;
        let journal_mode = configure(&conn).map_err(|e| open_error(path, e))?;
        if !journal_mode.eq_ignore_ascii_case("wal") {
            return Err(StoreError::WalUnavailable { path: path.to_path_buf(), journal_mode });
        }
        Store::migrated(conn, path.to_path_buf())
    }

    /// Opens the existing database at `path` for reading only, for a reader that must never
    /// wait or change anything: it creates no database, migrates nothing, and fails at once
    /// instead of waiting while another connection holds a lock it needs.
    ///
    /// # Errors
    ///
    /// Fails if the file is missing or cannot be opened, is not an SQLite database, is locked
    /// by another connection, or has a schema older or newer than this build of Archer's.
    pub fn open_read_only(path: &Path) -> Result<Store, StoreError> {
        check_header(path)?;
        let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX;
        let conn = Connection::open_with_flags(path, flags).map_err(|e| open_error(path, e))?;
        conn.busy_timeout(Duration::ZERO).map_err(|e| open_error(path, e))?;
        rusqlite::vtab::array::load_module(&conn).map_err(|e| open_error(path, e))?;
        let found = user_version(&conn).map_err(|e| query_error(path, e))?;
        if refuse_newer(path, found)? < SCHEMA_VERSION {
            return Err(StoreError::SchemaTooOld {
                path: path.to_path_buf(),
                found,
                current: SCHEMA_VERSION,
            });
        }
        Ok(Store { conn, path: path.to_path_buf() })
    }

    #[cfg(test)]
    pub(crate) fn open_in_memory() -> Result<Store, StoreError> {
        let path = PathBuf::from(":memory:");
        let conn = Connection::open_in_memory().map_err(|e| open_error(&path, e))?;
        configure(&conn).map_err(|e| open_error(&path, e))?;
        Store::migrated(conn, path)
    }

    fn migrated(mut conn: Connection, path: PathBuf) -> Result<Store, StoreError> {
        migrate(&mut conn, &path)?;
        Ok(Store { conn, path })
    }

    /// Runs `f` in a `BEGIN IMMEDIATE` transaction, committing if it returns `Ok` and
    /// rolling back if it returns `Err`.
    pub(crate) fn write<T>(
        &mut self,
        f: impl FnOnce(&Transaction<'_>) -> Result<T, StoreError>,
    ) -> Result<T, StoreError> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|e| query_error(&self.path, e))?;
        let value = f(&tx).map_err(|e| locate(&self.path, e))?;
        tx.commit().map_err(|e| query_error(&self.path, e))?;
        Ok(value)
    }

    /// Runs `f` as [`Store::write`] does, except that it also rolls back when `f` refuses,
    /// returning `Ok(Err(refusal))`, so that a refusal after some writes leaves none of them.
    pub(crate) fn write_unless_refused<T, R>(
        &mut self,
        f: impl FnOnce(&Transaction<'_>) -> Result<Result<T, R>, StoreError>,
    ) -> Result<Result<T, R>, StoreError> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|e| query_error(&self.path, e))?;
        let value = f(&tx).map_err(|e| locate(&self.path, e))?;
        if value.is_ok() {
            tx.commit().map_err(|e| query_error(&self.path, e))?;
        }
        Ok(value)
    }

    /// Runs the queries in `f` outside any transaction.
    pub(crate) fn read<T>(
        &self,
        f: impl FnOnce(&Connection) -> Result<T, StoreError>,
    ) -> Result<T, StoreError> {
        f(&self.conn).map_err(|e| locate(&self.path, e))
    }

    /// The schema version the database is at.
    #[cfg(test)]
    pub(crate) fn schema_version(&self) -> Result<u32, StoreError> {
        user_version(&self.conn).map_err(|e| query_error(&self.path, e))
    }

    /// The [`DataVersion`] of the database as this connection sees it now.
    ///
    /// # Errors
    ///
    /// Fails if the version cannot be read from the database.
    pub fn data_version(&self) -> Result<DataVersion, StoreError> {
        self.conn
            .query_row("PRAGMA data_version", [], |row| row.get(0))
            .map(DataVersion)
            .map_err(|e| query_error(&self.path, e))
    }
}

/// What the database holds, as one connection sees it: SQLite's `data_version`, which changes
/// when another connection commits a change. A reader that keeps a [`Store`] open compares two
/// to learn whether anything changed, without reading it again.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DataVersion(i64);

/// Why the database could not be opened, migrated or queried.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum StoreError {
    /// The database file could not be opened.
    #[error(
        "could not open the database at {}; check that its directory exists and is writable",
        path.display()
    )]
    Open {
        /// The database file.
        path: PathBuf,
        /// What SQLite reported.
        source: rusqlite::Error,
    },

    /// The start of the database file could not be read.
    #[error("could not read the database at {}; check its permissions", path.display())]
    Unreadable {
        /// The database file.
        path: PathBuf,
        /// What the operating system reported.
        source: io::Error,
    },

    /// The file exists but is not an SQLite database.
    #[error(
        "{} is not an SQLite database, and Archer has left it unchanged; move it elsewhere \
         so Archer can start a new database there",
        path.display()
    )]
    NotADatabase {
        /// The file.
        path: PathBuf,
    },

    /// The file is an SQLite database, but SQLite found it damaged.
    #[error(
        "the database at {} is corrupt, and Archer has left it unchanged; restore it from a \
         backup, or move it elsewhere so Archer can start a new one",
        path.display()
    )]
    Corrupt {
        /// The database file.
        path: PathBuf,
        /// What SQLite reported.
        source: rusqlite::Error,
    },

    /// The database could not be switched to write-ahead logging.
    #[error(
        "the database at {} could not be switched to WAL journal mode (it is in {journal_mode} \
         mode); keep Archer's data directory on a local file system",
        path.display()
    )]
    WalUnavailable {
        /// The database file.
        path: PathBuf,
        /// The journal mode SQLite left the database in.
        journal_mode: String,
    },

    /// Another connection held the database lock for longer than the busy timeout.
    #[error(
        "the database at {} is busy: another Archer process is using it; try again in a moment",
        path.display()
    )]
    Busy {
        /// The database file.
        path: PathBuf,
        /// What SQLite reported.
        source: rusqlite::Error,
    },

    /// The database was written by a newer version of Archer.
    #[error(
        "the database at {} has schema version {found}, but this Archer supports only up to \
         version {supported}; upgrade Archer",
        path.display()
    )]
    SchemaTooNew {
        /// The database file.
        path: PathBuf,
        /// The schema version found in the database.
        found: u32,
        /// The newest schema version this build knows.
        supported: u32,
    },

    /// The database has an older schema, and was opened read-only, so it was not upgraded.
    #[error(
        "the database at {} has schema version {found}, older than version {current} that \
         this Archer reads; run `archer status` once to upgrade it",
        path.display()
    )]
    SchemaTooOld {
        /// The database file.
        path: PathBuf,
        /// The schema version found in the database.
        found: u32,
        /// The schema version this build reads.
        current: u32,
    },

    /// Bringing the database to the current schema failed. Nothing was changed.
    #[error(
        "could not upgrade the database at {} to schema version {SCHEMA_VERSION}",
        path.display()
    )]
    Migrate {
        /// The database file.
        path: PathBuf,
        /// What SQLite reported.
        source: rusqlite::Error,
    },

    /// A query or transaction on the database failed.
    #[error("a query on the database at {} failed", path.display())]
    Query {
        /// The database file.
        path: PathBuf,
        /// What SQLite reported.
        source: rusqlite::Error,
    },

    /// A query failed before the database it ran on was known. [`Store`] turns this into
    /// a variant that names the database before returning it.
    #[error(transparent)]
    Sqlite(#[from] rusqlite::Error),
}

fn check_header(path: &Path) -> Result<(), StoreError> {
    let unreadable = |source| StoreError::Unreadable { path: path.to_path_buf(), source };
    let file = match File::open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(unreadable(error)),
    };
    let mut header = Vec::with_capacity(SQLITE_HEADER.len());
    file.take(SQLITE_HEADER.len() as u64).read_to_end(&mut header).map_err(unreadable)?;
    if header.is_empty() || header == SQLITE_HEADER {
        Ok(())
    } else {
        Err(StoreError::NotADatabase { path: path.to_path_buf() })
    }
}

/// Configures the connection and returns the journal mode SQLite settled on.
fn configure(conn: &Connection) -> rusqlite::Result<String> {
    // First, so that switching the journal mode waits for a concurrent opener instead of failing.
    conn.busy_timeout(BUSY_TIMEOUT)?;
    let journal_mode =
        conn.pragma_update_and_check(None, "journal_mode", "WAL", |row| row.get(0))?;
    conn.pragma_update(None, "synchronous", "NORMAL")?;
    conn.pragma_update(None, "foreign_keys", true)?;
    // `rarray()`, so a query can take a list of ids as one parameter.
    rusqlite::vtab::array::load_module(conn)?;
    Ok(journal_mode)
}

fn migrate(conn: &mut Connection, path: &Path) -> Result<(), StoreError> {
    let failed =
        |source| classify(path, source, |path, source| StoreError::Migrate { path, source });

    // An up-to-date database opens without taking the write lock. `user_version` only
    // grows, so this answer cannot go stale.
    let found = user_version(conn).map_err(failed)?;
    if refuse_newer(path, found)? == SCHEMA_VERSION {
        return Ok(());
    }

    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate).map_err(failed)?;
    let found = refuse_newer(path, user_version(&tx).map_err(failed)?)?;
    for migration in MIGRATIONS.iter().skip(found as usize) {
        tx.execute_batch(migration.sql).map_err(failed)?;
        if let Some(backfill) = migration.backfill {
            backfill(&tx).map_err(failed)?;
        }
    }
    tx.pragma_update(None, "user_version", SCHEMA_VERSION).map_err(failed)?;
    tx.commit().map_err(failed)
}

fn user_version(conn: &Connection) -> rusqlite::Result<u32> {
    conn.pragma_query_value(None, "user_version", |row| row.get(0))
}

fn refuse_newer(path: &Path, found: u32) -> Result<u32, StoreError> {
    if found > SCHEMA_VERSION {
        return Err(StoreError::SchemaTooNew {
            path: path.to_path_buf(),
            found,
            supported: SCHEMA_VERSION,
        });
    }
    Ok(found)
}

/// Busy and corruption errors get their own variants wherever they occur; any other
/// SQLite error becomes `otherwise`.
fn classify(
    path: &Path,
    source: rusqlite::Error,
    otherwise: impl FnOnce(PathBuf, rusqlite::Error) -> StoreError,
) -> StoreError {
    let path = path.to_path_buf();
    match source.sqlite_error_code() {
        Some(ErrorCode::DatabaseBusy) => StoreError::Busy { path, source },
        Some(ErrorCode::NotADatabase | ErrorCode::DatabaseCorrupt) => {
            StoreError::Corrupt { path, source }
        }
        _ => otherwise(path, source),
    }
}

fn open_error(path: &Path, source: rusqlite::Error) -> StoreError {
    classify(path, source, |path, source| StoreError::Open { path, source })
}

fn query_error(path: &Path, source: rusqlite::Error) -> StoreError {
    classify(path, source, |path, source| StoreError::Query { path, source })
}

fn locate(path: &Path, error: StoreError) -> StoreError {
    match error {
        StoreError::Sqlite(source) => query_error(path, source),
        other => other,
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;
    use std::ffi::c_int;

    use rusqlite::types::Value;
    use rusqlite::{ffi, params};
    use tempfile::TempDir;

    use super::*;
    use crate::finding::{
        Category, FindingId, MinConfidence, NewFinding, Origin, Pass, Severity, Stored, Threshold,
    };
    use crate::queue::JobId;
    use crate::time::Timestamp;

    fn temp_db() -> (TempDir, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("archer.db");
        (dir, path)
    }

    #[test]
    fn the_data_version_changes_when_another_connection_commits_and_only_then() {
        let (_dir, path) = temp_db();
        let reader = Store::open(&path).unwrap();
        let mut writer = Store::open(&path).unwrap();
        let before = reader.data_version().unwrap();

        assert_eq!(reader.data_version().unwrap(), before);
        writer.write(|tx| Ok(insert_repo(tx, "/home/ana/src/shop/.git"))).unwrap();
        assert_ne!(reader.data_version().unwrap(), before);
    }

    fn insert_repo(conn: &Connection, git_dir: &str) -> i64 {
        conn.execute("INSERT INTO repos (git_dir, created_at) VALUES (?1, 0)", params![git_dir])
            .unwrap();
        conn.last_insert_rowid()
    }

    fn insert_job(
        conn: &Connection,
        repo_id: i64,
        target: &str,
        state: &str,
    ) -> rusqlite::Result<i64> {
        conn.execute(
            "INSERT INTO jobs (repo_id, worktree, target_kind, target, pipeline_version, priority,
                               state, next_attempt_at, created_at, updated_at)
             VALUES (?1, '/src/shop', 'commit', ?2, 1, 1, ?3, 0, 0, 0)",
            params![repo_id, target, state],
        )?;
        Ok(conn.last_insert_rowid())
    }

    fn insert_finding(
        conn: &Connection,
        repo_id: i64,
        job_id: i64,
        fingerprint: &str,
        severity: &str,
        state: &str,
    ) -> rusqlite::Result<i64> {
        conn.execute(
            "INSERT INTO findings (repo_id, fingerprint, job_id, path, line_start, line_end, pass,
                                   category, severity, confidence, title, body, evidence, model,
                                   prompt_version, state, created_at, updated_at)
             VALUES (?1, ?2, ?3, 'a.py', 1, 1, 'correctness', 'logic', ?4, 0.5, 't', 'b', 'e',
                     'm', 1, ?5, 0, 0)",
            params![repo_id, fingerprint, job_id, severity, state],
        )?;
        Ok(conn.last_insert_rowid())
    }

    fn count_repos(store: &Store) -> i64 {
        store
            .read(|conn| Ok(conn.query_row("SELECT count(*) FROM repos", [], |row| row.get(0))?))
            .unwrap()
    }

    fn extended_code<T: std::fmt::Debug>(result: Result<T, StoreError>) -> c_int {
        match result.unwrap_err() {
            StoreError::Query { source: rusqlite::Error::SqliteFailure(error, _), .. } => {
                error.extended_code.get()
            }
            other => panic!("expected a failed query, got {other:?}"),
        }
    }

    fn names(store: &Store, kind: &str) -> BTreeSet<String> {
        store
            .read(|conn| {
                let mut stmt = conn.prepare(
                    "SELECT name FROM sqlite_master WHERE type = ?1 AND name NOT LIKE 'sqlite_%'",
                )?;
                Ok(stmt.query_map([kind], |row| row.get(0))?.collect::<rusqlite::Result<_>>()?)
            })
            .unwrap()
    }

    fn assert_pragmas(store: &Store) {
        let (journal_mode, synchronous, foreign_keys, busy_timeout) = store
            .read(|conn| {
                let text =
                    |name| conn.pragma_query_value(None, name, |row| row.get::<_, String>(0));
                let number = |name| conn.pragma_query_value(None, name, |row| row.get::<_, i64>(0));
                Ok((
                    text("journal_mode")?,
                    number("synchronous")?,
                    number("foreign_keys")?,
                    number("busy_timeout")?,
                ))
            })
            .unwrap();

        assert_eq!(journal_mode, "wal");
        assert_eq!(synchronous, 1, "NORMAL");
        assert_eq!(foreign_keys, 1);
        assert_eq!(busy_timeout, 5000);
    }

    fn doc_schema(heading: &str) -> &'static str {
        let doc = include_str!("../../../docs/data-model.md");
        let Some((block, _)) = doc
            .split_once(heading)
            .and_then(|(_, rest)| rest.split_once("```sql\n"))
            .and_then(|(_, rest)| rest.split_once("```"))
        else {
            panic!("docs/data-model.md has a ```sql block under {heading:?}");
        };
        block
    }

    #[test]
    fn the_first_migration_is_the_schema_in_the_data_model_doc() {
        assert_eq!(
            doc_schema("### Schema version 1"),
            MIGRATIONS[0].sql,
            "update docs/data-model.md and 0001_initial.sql together"
        );
    }

    #[test]
    fn the_second_migration_is_the_schema_in_the_data_model_doc() {
        assert_eq!(
            doc_schema("### Schema version 2"),
            MIGRATIONS[1].sql,
            "update docs/data-model.md and 0002_context.sql together"
        );
    }

    #[test]
    fn the_third_migration_is_the_schema_in_the_data_model_doc() {
        assert_eq!(
            doc_schema("### Schema version 3"),
            MIGRATIONS[2].sql,
            "update docs/data-model.md and 0003_review.sql together"
        );
    }

    #[test]
    fn the_fourth_migration_is_the_schema_in_the_data_model_doc() {
        assert_eq!(
            doc_schema("### Schema version 4"),
            MIGRATIONS[3].sql,
            "update docs/data-model.md and 0004_rounds.sql together"
        );
    }

    #[test]
    fn the_fifth_migration_is_the_schema_in_the_data_model_doc() {
        assert_eq!(
            doc_schema("### Schema version 5"),
            MIGRATIONS[4].sql,
            "update docs/data-model.md and 0005_dictated.sql together"
        );
    }

    #[test]
    fn the_sixth_migration_is_the_schema_in_the_data_model_doc() {
        assert_eq!(
            doc_schema("### Schema version 6"),
            MIGRATIONS[5].sql,
            "update docs/data-model.md and 0006_rule_pieces.sql together"
        );
    }

    #[test]
    fn the_seventh_migration_is_the_schema_in_the_data_model_doc() {
        assert_eq!(
            doc_schema("### Schema version 7"),
            MIGRATIONS[6].sql,
            "update docs/data-model.md and 0007_model_failures.sql together"
        );
    }

    #[test]
    fn the_eighth_migration_is_the_schema_in_the_data_model_doc() {
        assert_eq!(
            doc_schema("### Schema version 8"),
            MIGRATIONS[7].sql,
            "update docs/data-model.md and 0008_kinds.sql together"
        );
    }

    #[test]
    fn the_ninth_migration_is_the_schema_in_the_data_model_doc() {
        assert_eq!(
            doc_schema("### Schema version 9"),
            MIGRATIONS[8].sql,
            "update docs/data-model.md and 0009_failed_range.sql together"
        );
    }

    #[test]
    fn the_tenth_migration_is_the_schema_in_the_data_model_doc() {
        assert_eq!(
            doc_schema("### Schema version 10"),
            MIGRATIONS[9].sql,
            "update docs/data-model.md and 0010_request_checks.sql together"
        );
    }

    #[test]
    fn a_fresh_database_reaches_the_current_schema() {
        let (_dir, path) = temp_db();
        let store = Store::open(&path).unwrap();

        assert_eq!(store.schema_version().unwrap(), 10);
        assert_eq!(
            names(&store, "table"),
            BTreeSet::from(
                [
                    "agent_sessions",
                    "call_cache",
                    "definitions",
                    "deliveries",
                    "discarded",
                    "finding_fingerprints",
                    "finding_reports",
                    "findings",
                    "imports",
                    "indexed_blobs",
                    "instruction_rule_pieces",
                    "instruction_rules",
                    "jobs",
                    "model_calls",
                    "note_embeddings",
                    "refutations",
                    "repos",
                    "request_checks",
                    "request_gaps",
                    "symbol_references",
                    "token_ratios",
                    "verdicts",
                ]
                .map(String::from)
            )
        );
        assert_eq!(
            names(&store, "index"),
            BTreeSet::from(
                [
                    "call_cache_by_use",
                    "definitions_by_blob",
                    "definitions_by_name",
                    "deliveries_by_session",
                    "discarded_by_job",
                    "finding_fingerprints_by_fingerprint",
                    "finding_reports_by_job",
                    "findings_by_state",
                    "findings_live_fingerprint",
                    "indexed_blobs_by_row_count",
                    "jobs_by_failed_range",
                    "jobs_ready",
                    "model_calls_by_job",
                    "request_checks_by_repo",
                    "request_gaps_by_check",
                    "symbol_references_by_blob",
                ]
                .map(String::from)
            )
        );
    }

    #[test]
    fn opening_an_up_to_date_database_again_changes_nothing() {
        let (_dir, path) = temp_db();
        let mut store = Store::open(&path).unwrap();
        store.write(|tx| Ok(insert_repo(tx, "/src/shop/.git"))).unwrap();
        drop(store);

        let store = Store::open(&path).unwrap();

        assert_eq!(store.schema_version().unwrap(), 10);
        assert_eq!(count_repos(&store), 1);
    }

    #[test]
    fn an_opener_that_waited_for_a_concurrent_migration_does_not_repeat_it() {
        let (_dir, path) = temp_db();
        let mut other = Connection::open(&path).unwrap();
        other.pragma_update_and_check(None, "journal_mode", "WAL", |_| Ok(())).unwrap();
        let migration = other.transaction_with_behavior(TransactionBehavior::Immediate).unwrap();
        for step in MIGRATIONS {
            migration.execute_batch(step.sql).unwrap();
            if let Some(backfill) = step.backfill {
                backfill(&migration).unwrap();
            }
        }
        migration.pragma_update(None, "user_version", SCHEMA_VERSION).unwrap();

        let opener = std::thread::spawn({
            let path = path.clone();
            move || Store::open(&path).and_then(|store| store.schema_version())
        });
        std::thread::sleep(Duration::from_millis(100));
        migration.commit().unwrap();

        assert_eq!(opener.join().unwrap().unwrap(), 10);
    }

    #[test]
    fn a_database_from_a_newer_archer_is_refused() {
        let (_dir, path) = temp_db();
        Connection::open(&path).unwrap().pragma_update(None, "user_version", 99).unwrap();

        let error = Store::open(&path).err().unwrap();

        assert!(
            matches!(
                &error,
                StoreError::SchemaTooNew { path: p, found: 99, supported: 10 } if *p == path
            ),
            "{error:?}"
        );
        assert!(error.to_string().contains("upgrade Archer"), "{error}");
    }

    #[test]
    fn a_read_only_store_reads_an_up_to_date_database() {
        let (_dir, path) = temp_db();
        let mut store = Store::open(&path).unwrap();
        store.write(|tx| Ok(insert_repo(tx, "/src/shop/.git"))).unwrap();

        let mut reader = Store::open_read_only(&path).unwrap();

        assert_eq!(count_repos(&reader), 1);
        let write = reader.write(|tx| Ok(tx.execute("DELETE FROM repos", [])?));
        assert!(matches!(write, Err(StoreError::Query { .. })), "{write:?}");
    }

    #[test]
    fn a_read_only_store_creates_no_missing_database() {
        let (dir, path) = temp_db();

        let error = Store::open_read_only(&path).err().unwrap();

        assert!(matches!(&error, StoreError::Open { path: p, .. } if *p == path), "{error:?}");
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
    }

    #[test]
    fn a_read_only_store_refuses_an_older_schema_and_leaves_it_unmigrated() {
        let (_dir, path) = temp_db();
        Connection::open(&path).unwrap().pragma_update(None, "user_version", 4).unwrap();

        let error = Store::open_read_only(&path).err().unwrap();

        assert!(
            matches!(
                &error,
                StoreError::SchemaTooOld { path: p, found: 4, current: 10 } if *p == path
            ),
            "{error:?}"
        );
        assert!(error.to_string().contains("run `archer status`"), "{error}");
        let found: u32 = Connection::open(&path)
            .unwrap()
            .pragma_query_value(None, "user_version", |row| row.get(0))
            .unwrap();
        assert_eq!(found, 4);
    }

    #[test]
    fn a_read_only_store_refuses_a_newer_schema() {
        let (_dir, path) = temp_db();
        Connection::open(&path).unwrap().pragma_update(None, "user_version", 99).unwrap();

        let error = Store::open_read_only(&path).err().unwrap();

        assert!(matches!(&error, StoreError::SchemaTooNew { found: 99, .. }), "{error:?}");
    }

    #[test]
    fn a_read_only_store_fails_at_once_on_a_database_a_writer_holds() {
        let (_dir, path) = temp_db();
        drop(Store::open(&path).unwrap());
        let writer = Connection::open(&path).unwrap();
        writer.pragma_update(None, "locking_mode", "EXCLUSIVE").unwrap();
        writer.execute_batch("BEGIN IMMEDIATE; CREATE TABLE held (x); COMMIT;").unwrap();

        let error = Store::open_read_only(&path).err().unwrap();

        assert!(matches!(&error, StoreError::Busy { path: p, .. } if *p == path), "{error:?}");
    }

    #[test]
    fn every_connection_gets_the_required_pragmas() {
        let (_dir, path) = temp_db();
        let migrating = Store::open(&path).unwrap();
        let up_to_date = Store::open(&path).unwrap();

        assert_pragmas(&migrating);
        assert_pragmas(&up_to_date);
    }

    #[test]
    fn finding_severity_must_be_a_known_value() {
        let mut store = Store::open_in_memory().unwrap();
        let (repo, job) = store
            .write(|tx| {
                let repo = insert_repo(tx, "/src/shop/.git");
                Ok((repo, insert_job(tx, repo, "abc", "queued")?))
            })
            .unwrap();

        let result = store.write(|tx| Ok(insert_finding(tx, repo, job, "f1", "urgent", "open")?));

        assert_eq!(extended_code(result), ffi::SQLITE_CONSTRAINT_CHECK);
    }

    #[test]
    fn job_state_must_be_a_known_value() {
        let mut store = Store::open_in_memory().unwrap();
        let repo = store.write(|tx| Ok(insert_repo(tx, "/src/shop/.git"))).unwrap();

        let result = store.write(|tx| Ok(insert_job(tx, repo, "abc", "paused")?));

        assert_eq!(extended_code(result), ffi::SQLITE_CONSTRAINT_CHECK);
    }

    #[test]
    fn a_job_for_a_missing_repo_is_rejected() {
        let mut store = Store::open_in_memory().unwrap();

        let result = store.write(|tx| Ok(insert_job(tx, 42, "abc", "queued")?));

        assert_eq!(extended_code(result), ffi::SQLITE_CONSTRAINT_FOREIGNKEY);
    }

    #[test]
    fn a_job_is_unique_on_repo_target_and_pipeline_version() {
        let mut store = Store::open_in_memory().unwrap();
        let repo = store
            .write(|tx| {
                let repo = insert_repo(tx, "/src/shop/.git");
                insert_job(tx, repo, "abc", "queued")?;
                Ok(repo)
            })
            .unwrap();

        let result = store.write(|tx| Ok(insert_job(tx, repo, "abc", "queued")?));

        assert_eq!(extended_code(result), ffi::SQLITE_CONSTRAINT_UNIQUE);
    }

    #[test]
    fn a_fingerprint_has_at_most_one_live_finding() {
        let mut store = Store::open_in_memory().unwrap();
        let (repo, job, first) = store
            .write(|tx| {
                let repo = insert_repo(tx, "/src/shop/.git");
                let job = insert_job(tx, repo, "abc", "done")?;
                Ok((repo, job, insert_finding(tx, repo, job, "f1", "high", "open")?))
            })
            .unwrap();

        let while_open = store.write(|tx| Ok(insert_finding(tx, repo, job, "f1", "high", "open")?));
        assert_eq!(extended_code(while_open), ffi::SQLITE_CONSTRAINT_UNIQUE);

        store
            .write(|tx| {
                tx.execute("UPDATE findings SET state = 'fixed' WHERE id = ?1", [first])?;
                Ok(insert_finding(tx, repo, job, "f1", "high", "open")?)
            })
            .unwrap();
    }

    #[test]
    fn write_commits_when_the_closure_succeeds() {
        let mut store = Store::open_in_memory().unwrap();

        store.write(|tx| Ok(insert_repo(tx, "/src/shop/.git"))).unwrap();

        assert_eq!(count_repos(&store), 1);
    }

    #[test]
    fn write_rolls_back_when_the_closure_fails() {
        let (_dir, path) = temp_db();
        let mut store = Store::open(&path).unwrap();

        let error = store
            .write(|tx| {
                let insert = "INSERT INTO repos (git_dir, created_at) VALUES ('/src/shop/.git', 0)";
                tx.execute(insert, [])?;
                tx.execute(insert, [])?;
                Ok(())
            })
            .unwrap_err();

        assert!(matches!(&error, StoreError::Query { path: p, .. } if *p == path), "{error:?}");
        assert_eq!(count_repos(&store), 0);
    }

    #[test]
    fn read_errors_name_the_database() {
        let (_dir, path) = temp_db();
        let store = Store::open(&path).unwrap();

        let error = store
            .read(|conn| Ok(conn.query_row("SELECT * FROM no_such_table", [], |_| Ok(()))?))
            .unwrap_err();

        assert!(matches!(&error, StoreError::Query { path: p, .. } if *p == path), "{error:?}");
    }

    #[test]
    fn a_write_blocked_past_the_busy_timeout_reports_busy() {
        let (_dir, path) = temp_db();
        let mut store = Store::open(&path).unwrap();
        store.conn.busy_timeout(Duration::ZERO).unwrap();
        let mut other = Connection::open(&path).unwrap();
        let _held = other.transaction_with_behavior(TransactionBehavior::Immediate).unwrap();

        let error = store.write(|_| Ok(())).unwrap_err();

        assert!(matches!(&error, StoreError::Busy { path: p, .. } if *p == path), "{error:?}");
        assert!(error.to_string().contains("another Archer process"), "{error}");
    }

    #[test]
    fn a_file_that_is_not_a_database_is_refused_and_left_unchanged() {
        let (_dir, path) = temp_db();
        let contents = "not a database\n".repeat(400);
        std::fs::write(&path, &contents).unwrap();

        let error = Store::open(&path).err().unwrap();

        assert!(matches!(&error, StoreError::NotADatabase { path: p } if *p == path), "{error:?}");
        assert!(error.to_string().contains(&path.display().to_string()));
        assert_eq!(std::fs::read_to_string(&path).unwrap(), contents);
    }

    #[test]
    fn a_one_byte_file_is_refused_and_left_unchanged() {
        let (_dir, path) = temp_db();
        std::fs::write(&path, b"x").unwrap();

        let error = Store::open(&path).err().unwrap();

        assert!(matches!(&error, StoreError::NotADatabase { path: p } if *p == path), "{error:?}");
        assert_eq!(std::fs::read(&path).unwrap(), b"x");
    }

    #[test]
    fn a_corrupt_database_is_refused_and_left_unchanged() {
        let (_dir, path) = temp_db();
        let mut contents = SQLITE_HEADER.to_vec();
        contents.extend(std::iter::repeat_n(0xA5, 4096));
        std::fs::write(&path, &contents).unwrap();

        let error = Store::open(&path).err().unwrap();

        assert!(matches!(&error, StoreError::Corrupt { path: p, .. } if *p == path), "{error:?}");
        assert_eq!(std::fs::read(&path).unwrap(), contents);
    }

    #[test]
    fn open_does_not_create_a_missing_parent_directory() {
        let dir = tempfile::tempdir().unwrap();
        let parent = dir.path().join("missing");
        let path = parent.join("archer.db");

        let error = Store::open(&path).err().unwrap();

        assert!(matches!(&error, StoreError::Open { path: p, .. } if *p == path), "{error:?}");
        assert!(!parent.exists());
    }

    fn version_1_database(path: &Path) -> Connection {
        let conn = Connection::open(path).unwrap();
        conn.execute_batch(MIGRATIONS[0].sql).unwrap();
        conn.pragma_update(None, "user_version", 1).unwrap();
        let repo = insert_repo(&conn, "/src/shop/.git");
        let job = insert_job(&conn, repo, "abc", "done").unwrap();
        insert_finding(&conn, repo, job, "f1", "high", "open").unwrap();
        conn
    }

    fn rows(conn: &Connection, table: &str) -> Vec<Vec<Value>> {
        let mut stmt = conn.prepare(&format!("SELECT * FROM {table} ORDER BY rowid")).unwrap();
        let width = stmt.column_count();
        stmt.query_map([], |row| (0..width).map(|i| row.get(i)).collect())
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap()
    }

    fn schema(conn: &Connection) -> Vec<Vec<Value>> {
        let mut stmt =
            conn.prepare("SELECT type, name, sql FROM sqlite_master ORDER BY name").unwrap();
        stmt.query_map([], |row| (0..3).map(|i| row.get(i)).collect())
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap()
    }

    fn insert_indexed_blob(conn: &Connection, oid: &str, outcome: &str) -> rusqlite::Result<i64> {
        conn.execute(
            "INSERT INTO indexed_blobs (oid, language, indexer_version, outcome, used_at)
             VALUES (?1, 'rust', 1, ?2, 0)",
            params![oid, outcome],
        )?;
        Ok(conn.last_insert_rowid())
    }

    fn insert_definition(
        conn: &Connection,
        blob_id: i64,
        line_start: i64,
        line_end: i64,
    ) -> rusqlite::Result<()> {
        conn.execute(
            "INSERT INTO definitions (blob_id, name, kind, line_start, line_end, signature)
             VALUES (?1, 'refund', 'function', ?2, ?3, 'fn refund()')",
            params![blob_id, line_start, line_end],
        )?;
        Ok(())
    }

    fn index_rows_of(store: &Store, blob_id: i64) -> [i64; 3] {
        store
            .read(|conn| {
                let count = |table: &str| {
                    conn.query_row(
                        &format!("SELECT count(*) FROM {table} WHERE blob_id = ?1"),
                        [blob_id],
                        |row| row.get(0),
                    )
                };
                Ok([count("definitions")?, count("symbol_references")?, count("imports")?])
            })
            .unwrap()
    }

    #[test]
    fn a_version_1_database_migrates_keeping_every_row_but_the_fingerprint() {
        let (_dir, path) = temp_db();
        let tables = ["repos", "jobs", "findings"];
        let conn = version_1_database(&path);
        let mut expected = tables.map(|table| rows(&conn, table));
        drop(conn);
        let fingerprint_column = 2;
        expected[2][0][fingerprint_column] =
            Value::Text(finding::fingerprint("a.py", "e").to_string());

        let store = Store::open(&path).unwrap();

        assert_eq!(store.schema_version().unwrap(), 10);
        for (table, old) in tables.into_iter().zip(expected) {
            assert_eq!(old.len(), 1, "{table}");
            let kept: Vec<_> = rows(&store.conn, table)
                .into_iter()
                .map(|row| row[..old[0].len()].to_vec())
                .collect();
            assert_eq!(kept, old, "{table}");
        }
    }

    #[test]
    fn columns_added_by_version_2_are_null_on_old_rows() {
        let (_dir, path) = temp_db();
        drop(version_1_database(&path));

        let store = Store::open(&path).unwrap();

        let (trusted_at, transcript) = store
            .read(|conn| {
                let trusted_at: Option<i64> =
                    conn.query_row("SELECT trusted_at FROM repos", [], |row| row.get(0))?;
                let transcript: Option<String> =
                    conn.query_row("SELECT transcript FROM jobs", [], |row| row.get(0))?;
                Ok((trusted_at, transcript))
            })
            .unwrap();
        assert_eq!(trusted_at, None);
        assert_eq!(transcript, None);
    }

    #[test]
    fn version_4_counts_every_session_delivered_to_before_it_as_just_prompted() {
        let (_dir, path) = temp_db();
        let conn = Connection::open(&path).unwrap();
        for step in &MIGRATIONS[..3] {
            conn.execute_batch(step.sql).unwrap();
        }
        conn.pragma_update(None, "user_version", 3).unwrap();
        let repo = insert_repo(&conn, "/src/shop/.git");
        let job = insert_job(&conn, repo, "abc", "done").unwrap();
        let first = insert_finding(&conn, repo, job, "f1", "high", "delivered").unwrap();
        let second = insert_finding(&conn, repo, job, "f2", "high", "delivered").unwrap();
        for (finding, agent, session, at) in [
            (first, "claude", "s1", 100),
            (second, "claude", "s1", 200),
            (first, "codex", "s1", 150),
            (second, "claude", "", 300),
        ] {
            conn.execute(
                "INSERT INTO deliveries (finding_id, agent, session, at) VALUES (?1, ?2, ?3, ?4)",
                params![finding, agent, session, at],
            )
            .unwrap();
        }
        drop(conn);

        let store = Store::open(&path).unwrap();

        let sessions = store
            .read(|conn| {
                Ok(conn
                    .prepare("SELECT * FROM agent_sessions ORDER BY agent, session")?
                    .query_map([], |row| {
                        Ok((
                            row.get::<_, String>(0)?,
                            row.get::<_, String>(1)?,
                            row.get::<_, Option<i64>>(2)?,
                            row.get::<_, Option<i64>>(3)?,
                        ))
                    })?
                    .collect::<rusqlite::Result<Vec<_>>>()?)
            })
            .unwrap();
        assert_eq!(
            sessions,
            [
                ("claude".to_owned(), "s1".to_owned(), Some(200), None),
                ("codex".to_owned(), "s1".to_owned(), Some(150), None),
            ]
        );
    }

    #[test]
    fn version_5_reads_every_finding_stored_before_it_as_not_dictated() {
        let (_dir, path) = temp_db();
        let conn = Connection::open(&path).unwrap();
        for step in &MIGRATIONS[..4] {
            conn.execute_batch(step.sql).unwrap();
        }
        conn.pragma_update(None, "user_version", 4).unwrap();
        let repo = insert_repo(&conn, "/src/shop/.git");
        let job = insert_job(&conn, repo, "abc", "done").unwrap();
        insert_finding(&conn, repo, job, "f1", "high", "open").unwrap();
        insert_finding(&conn, repo, job, "f2", "low", "delivered").unwrap();
        drop(conn);

        let store = Store::open(&path).unwrap();

        let dictated = store
            .read(|conn| {
                Ok(conn
                    .prepare("SELECT dictated FROM findings ORDER BY id")?
                    .query_map([], |row| row.get::<_, i64>(0))?
                    .collect::<rusqlite::Result<Vec<_>>>()?)
            })
            .unwrap();
        assert_eq!(store.schema_version().unwrap(), 10);
        assert_eq!(dictated, [0, 0]);
    }

    #[test]
    fn version_8_keeps_every_model_call_and_discarded_claim_stored_before_it() {
        let (_dir, path) = temp_db();
        let conn = Connection::open(&path).unwrap();
        for step in &MIGRATIONS[..7] {
            conn.execute_batch(step.sql).unwrap();
        }
        conn.pragma_update(None, "user_version", 7).unwrap();
        let repo = insert_repo(&conn, "/src/shop/.git");
        let job = insert_job(&conn, repo, "abc", "done").unwrap();
        conn.execute_batch(&format!(
            "INSERT INTO model_calls (id, job_id, stage, chunk, seed, cached, outcome, at)
             VALUES (4, {job}, 'correctness', 1, 0, 0, 'answered', 200);
             INSERT INTO discarded (id, job_id, pass, path, line_start, line_end, category,
                 severity, confidence, title, body, evidence, reason, created_at)
             VALUES (9, {job}, 'security', 'a.py', 2, 3, 'security', 'high', 0.75, 'Title',
                 'Body', 'return 1', 'ungrounded', 200);"
        ))
        .unwrap();
        drop(conn);

        let mut store = Store::open(&path).unwrap();

        assert_eq!(store.schema_version().unwrap(), 10);
        let old = |table: &str, columns: &str| -> Vec<Value> {
            let query = format!("SELECT {columns} FROM {table}");
            store
                .read(|conn| {
                    let mut statement = conn.prepare(&query)?;
                    let width = statement.column_count();
                    Ok(statement.query_row([], |row| (0..width).map(|i| row.get(i)).collect())?)
                })
                .unwrap()
        };
        let text = |text: &str| Value::Text(text.to_owned());
        assert_eq!(
            old("model_calls", "id, stage, chunk, outcome, kind, probability"),
            [
                Value::Integer(4),
                text("correctness"),
                Value::Integer(1),
                text("answered"),
                Value::Null,
                Value::Null
            ]
        );
        assert_eq!(
            old(
                "discarded",
                "id, job_id, pass, kind, path, line_start, line_end, category, severity,
                 confidence, title, body, evidence, reason, created_at"
            ),
            [
                Value::Integer(9),
                Value::Integer(job),
                text("security"),
                Value::Null,
                text("a.py"),
                Value::Integer(2),
                Value::Integer(3),
                text("security"),
                text("high"),
                Value::Real(0.75),
                text("Title"),
                text("Body"),
                text("return 1"),
                text("ungrounded"),
                Value::Integer(200)
            ]
        );
        for (reason, confidence) in [("unverified", None), ("unlikely", Some(0.02))] {
            let kept = store.write(|tx| {
                Ok(tx.execute(
                    "INSERT INTO discarded (job_id, pass, kind, path, line_start, line_end,
                         category, severity, confidence, title, body, evidence, reason, created_at)
                     VALUES (?1, 'correctness', 'units', 'a.py', 2, 2, 'logic', 'low', ?2, 't',
                         'b', 'e', ?3, 300)",
                    rusqlite::params![job, confidence, reason],
                )?)
            });
            assert_eq!(kept.unwrap(), 1, "{reason}");
        }
    }

    #[test]
    fn migrating_a_migrated_database_again_changes_nothing() {
        let (_dir, path) = temp_db();
        drop(version_1_database(&path));
        let mut store = Store::open(&path).unwrap();
        let schema_before = schema(&store.conn);
        let rows_before = ["repos", "jobs", "findings"].map(|table| rows(&store.conn, table));

        migrate(&mut store.conn, &path).unwrap();

        assert_eq!(store.schema_version().unwrap(), 10);
        assert_eq!(schema(&store.conn), schema_before);
        assert_eq!(
            ["repos", "jobs", "findings"].map(|table| rows(&store.conn, table)),
            rows_before
        );
    }

    #[test]
    fn deleting_an_indexed_blob_deletes_its_definitions_references_and_imports() {
        let mut store = Store::open_in_memory().unwrap();
        let (gone, kept) = store
            .write(|tx| {
                let gone = insert_indexed_blob(tx, &"a".repeat(40), "indexed")?;
                let kept = insert_indexed_blob(tx, &"b".repeat(40), "indexed")?;
                for blob in [gone, kept] {
                    insert_definition(tx, blob, 1, 3)?;
                    tx.execute(
                        "INSERT INTO symbol_references (name, blob_id, line, kind)
                         VALUES ('refund', ?1, 2, 'call')",
                        [blob],
                    )?;
                    tx.execute(
                        "INSERT INTO imports (blob_id, module, line) VALUES (?1, './refund', 1)",
                        [blob],
                    )?;
                }
                Ok((gone, kept))
            })
            .unwrap();

        store
            .write(|tx| Ok(tx.execute("DELETE FROM indexed_blobs WHERE id = ?1", [gone])?))
            .unwrap();

        assert_eq!(index_rows_of(&store, gone), [0, 0, 0]);
        assert_eq!(index_rows_of(&store, kept), [1, 1, 1]);
    }

    #[test]
    fn an_indexed_blob_outcome_must_be_a_known_value() {
        let mut store = Store::open_in_memory().unwrap();

        let result = store.write(|tx| Ok(insert_indexed_blob(tx, &"a".repeat(40), "skipped")?));

        assert_eq!(extended_code(result), ffi::SQLITE_CONSTRAINT_CHECK);
    }

    #[test]
    fn a_definition_cannot_end_before_it_starts() {
        let mut store = Store::open_in_memory().unwrap();
        let blob =
            store.write(|tx| Ok(insert_indexed_blob(tx, &"a".repeat(40), "indexed")?)).unwrap();

        store.write(|tx| Ok(insert_definition(tx, blob, 4, 4)?)).unwrap();
        let result = store.write(|tx| Ok(insert_definition(tx, blob, 4, 3)?));

        assert_eq!(extended_code(result), ffi::SQLITE_CONSTRAINT_CHECK);
    }

    #[test]
    fn columns_added_by_version_3_take_their_defaults_on_old_rows() {
        let (_dir, path) = temp_db();
        drop(version_1_database(&path));

        let store = Store::open(&path).unwrap();

        let (triage, token_ratio, gate) = store
            .read(|conn| {
                let (triage, token_ratio): (Option<String>, Option<f64>) =
                    conn.query_row("SELECT triage, token_ratio FROM jobs", [], |row| {
                        Ok((row.get(0)?, row.get(1)?))
                    })?;
                let gate: String =
                    conn.query_row("SELECT gate FROM findings", [], |row| row.get(0))?;
                Ok((triage, token_ratio, gate))
            })
            .unwrap();
        assert_eq!(triage, None);
        assert_eq!(token_ratio, None);
        assert_eq!(gate, "deliver");
    }

    #[test]
    fn the_review_tables_reject_values_outside_their_closed_sets() {
        let mut store = Store::open_in_memory().unwrap();
        let (job, finding) = store
            .write(|tx| {
                let repo = insert_repo(tx, "/src/shop/.git");
                let job = insert_job(tx, repo, "abc", "done")?;
                Ok((job, insert_finding(tx, repo, job, "f1", "high", "open")?))
            })
            .unwrap();
        let invalid = [
            format!("UPDATE findings SET gate = 'hidden' WHERE id = {finding}"),
            format!(
                "INSERT INTO model_calls (job_id, stage, chunk, seed, cached, outcome, at)
                 VALUES ({job}, 'correctness', 1, 0, 0, 'timed_out', 0)"
            ),
            format!(
                "INSERT INTO model_calls (job_id, stage, chunk, seed, cached, outcome, at)
                 VALUES ({job}, 'correctness', 0, 0, 0, 'answered', 0)"
            ),
            format!(
                "INSERT INTO refutations (finding_id, job_id, verdict, failing_input, trace,
                                          preventing_code, reason)
                 VALUES ({finding}, {job}, 'refuted', '', '', '', '')"
            ),
            format!(
                "INSERT INTO discarded (job_id, pass, path, line_start, line_end, category,
                                        severity, confidence, title, body, evidence, reason,
                                        created_at)
                 VALUES ({job}, 'correctness', 'a.py', 1, 1, 'logic', 'high', 0.9, 't', 'b',
                         'e', 'refuted', 0)"
            ),
        ];

        for sql in invalid {
            let result = store.write(|tx| Ok(tx.execute(&sql, [])?));
            assert_eq!(extended_code(result), ffi::SQLITE_CONSTRAINT_CHECK, "{sql}");
        }
    }

    #[test]
    fn a_model_call_for_a_missing_job_is_rejected() {
        let mut store = Store::open_in_memory().unwrap();

        let result = store.write(|tx| {
            Ok(tx.execute(
                "INSERT INTO model_calls (job_id, stage, chunk, seed, cached, outcome, at)
                 VALUES (42, 'correctness', 1, 0, 0, 'answered', 0)",
                [],
            )?)
        });

        assert_eq!(extended_code(result), ffi::SQLITE_CONSTRAINT_FOREIGNKEY);
    }

    fn fingerprint_v1(path: &str, category: &str, evidence: &str) -> String {
        let normalized = evidence.split_whitespace().collect::<Vec<_>>().join(" ");
        let input = format!("archer-finding-v1\0{path}\0{category}\0{normalized}");
        blake3::hash(input.as_bytes()).to_hex().to_string()
    }

    struct V1Finding {
        category: &'static str,
        evidence: &'static str,
        state: &'static str,
        created_at: i64,
        snoozed_until: Option<i64>,
    }

    fn insert_v1_finding(conn: &Connection, repo: i64, job: i64, finding: &V1Finding) -> i64 {
        conn.execute(
            "INSERT INTO findings (repo_id, fingerprint, job_id, path, line_start, line_end, pass,
                                   category, severity, confidence, title, body, evidence, model,
                                   prompt_version, state, snoozed_until, created_at, updated_at)
             VALUES (?1, ?2, ?3, 'a.py', 1, 1, 'correctness', ?4, 'high', 0.9, 't', 'b', ?5, 'm',
                     1, ?6, ?7, ?8, ?8)",
            params![
                repo,
                fingerprint_v1("a.py", finding.category, finding.evidence),
                job,
                finding.category,
                finding.evidence,
                finding.state,
                finding.snoozed_until,
                finding.created_at,
            ],
        )
        .unwrap();
        conn.last_insert_rowid()
    }

    fn version_2_database(path: &Path) -> Connection {
        let conn = Connection::open(path).unwrap();
        conn.execute_batch(MIGRATIONS[0].sql).unwrap();
        conn.execute_batch(MIGRATIONS[1].sql).unwrap();
        conn.pragma_update(None, "user_version", 2).unwrap();
        conn
    }

    type MigratedFinding = (String, String, Option<i64>, i64);

    fn migrated(store: &Store, id: i64) -> MigratedFinding {
        store
            .read(|conn| {
                Ok(conn.query_row(
                    "SELECT state, fingerprint, snoozed_until, updated_at FROM findings WHERE id = ?1",
                    [id],
                    |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
                )?)
            })
            .unwrap()
    }

    #[test]
    fn migration_3_keeps_one_live_finding_per_new_fingerprint() {
        let (_dir, path) = temp_db();
        let conn = version_2_database(&path);
        let repo = insert_repo(&conn, "/src/shop/.git");
        let other_repo = insert_repo(&conn, "/src/blog/.git");
        let job = insert_job(&conn, repo, "abc", "done").unwrap();
        let other_job = insert_job(&conn, other_repo, "abc", "done").unwrap();
        let v1 = |category, evidence, state, created_at| V1Finding {
            category,
            evidence,
            state,
            created_at,
            snoozed_until: None,
        };
        let fixed_earlier = insert_v1_finding(&conn, repo, job, &v1("logic", "a", "fixed", 1));
        let older_open = insert_v1_finding(&conn, repo, job, &v1("logic", "a", "open", 2));
        let newer_open = insert_v1_finding(&conn, repo, job, &v1("security", "a", "open", 3));
        let open = insert_v1_finding(&conn, repo, job, &v1("logic", "b", "open", 2));
        let rejected = insert_v1_finding(&conn, repo, job, &v1("security", "b", "rejected", 3));
        let snoozed = insert_v1_finding(
            &conn,
            repo,
            job,
            &V1Finding { snoozed_until: Some(99), ..v1("logic", "c", "snoozed", 2) },
        );
        let accepted = insert_v1_finding(&conn, repo, job, &v1("security", "c", "accepted", 3));
        let other_repos =
            insert_v1_finding(&conn, other_repo, other_job, &v1("rule", "a", "open", 4));
        drop(conn);
        let before = Timestamp::now().as_millis();

        let store = Store::open(&path).unwrap();

        let print = |evidence| finding::fingerprint("a.py", evidence).to_string();
        let kept = |state: &str, evidence, at| (state.to_owned(), print(evidence), None, at);
        assert_eq!(migrated(&store, fixed_earlier), kept("fixed", "a", 1), "history");
        assert_eq!(migrated(&store, older_open), kept("open", "a", 2), "the oldest");
        assert_eq!(migrated(&store, rejected), kept("rejected", "b", 3), "a rejection");
        assert_eq!(migrated(&store, accepted), kept("accepted", "c", 3), "an acceptance");
        assert_eq!(migrated(&store, other_repos), kept("open", "a", 4), "another repository");
        for (superseded, evidence) in [(newer_open, "a"), (open, "b"), (snoozed, "c")] {
            let (state, fingerprint, snoozed_until, updated_at) = migrated(&store, superseded);
            assert_eq!(state, "stale", "{superseded}");
            assert_eq!(fingerprint, print(evidence), "{superseded}");
            assert_eq!(snoozed_until, None, "{superseded}");
            assert!(updated_at >= before, "{superseded}");
        }
    }

    #[test]
    fn a_finding_rejected_before_migration_3_still_suppresses_every_category() {
        let (_dir, path) = temp_db();
        let conn = version_2_database(&path);
        let repo = insert_repo(&conn, "/src/shop/.git");
        let job = insert_job(&conn, repo, "abc", "done").unwrap();
        let rejected = insert_v1_finding(
            &conn,
            repo,
            job,
            &V1Finding {
                category: "logic",
                evidence: "if amount <= order.total:",
                state: "rejected",
                created_at: 1,
                snoozed_until: None,
            },
        );
        drop(conn);
        let mut store = Store::open(&path).unwrap();
        let origin =
            Origin { job: JobId(job), commit: None, model: "m".to_owned(), prompt_version: 1 };
        let reported_as_security = NewFinding {
            path: "a.py".to_owned(),
            line_start: 7,
            line_end: 7,
            pass: Pass::Security,
            category: Category::Security,
            severity: Severity::Critical,
            confidence: 0.9,
            title: "Refund can exceed the captured amount".to_owned(),
            body: "b".to_owned(),
            evidence: "if amount  <=  order.total:".to_owned(),
        };

        let stored = finding::store(
            &mut store,
            &origin,
            &reported_as_security,
            &[],
            Threshold {
                min_severity: Severity::Low,
                min_confidence: MinConfidence::try_from(0.5).unwrap(),
            },
            Timestamp::now(),
        );

        assert_eq!(stored.unwrap(), Stored::Suppressed(FindingId(rejected)));
    }
}
