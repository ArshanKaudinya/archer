//! The SQLite database: connections, transactions and schema migrations.

use std::fs::File;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::time::Duration;

use rusqlite::{Connection, ErrorCode, OpenFlags, Transaction, TransactionBehavior};

/// Migration *n* (counting from 1) moves the schema from version *n − 1* to *n*.
/// Released migrations are never edited.
const MIGRATIONS: &[&str] = &[include_str!("store/migrations/0001_initial.sql")];

#[expect(
    clippy::cast_possible_truncation,
    reason = "the number of migrations will never approach u32::MAX"
)]
const SCHEMA_VERSION: u32 = MIGRATIONS.len() as u32;

const BUSY_TIMEOUT: Duration = Duration::from_millis(5000);

const SQLITE_HEADER: &[u8; 16] = b"SQLite format 3\0";

/// A connection to Archer's database, configured and migrated to the current schema.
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

    /// Runs the queries in `f` outside any transaction.
    pub(crate) fn read<T>(
        &self,
        f: impl FnOnce(&Connection) -> Result<T, StoreError>,
    ) -> Result<T, StoreError> {
        f(&self.conn).map_err(|e| locate(&self.path, e))
    }

    /// The schema version the database is at.
    ///
    /// # Errors
    ///
    /// Fails if the version cannot be read from the database.
    pub fn schema_version(&self) -> Result<u32, StoreError> {
        user_version(&self.conn).map_err(|e| query_error(&self.path, e))
    }
}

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
        tx.execute_batch(migration).map_err(failed)?;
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

    use rusqlite::{ffi, params};
    use tempfile::TempDir;

    use super::*;

    fn temp_db() -> (TempDir, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("archer.db");
        (dir, path)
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

    #[test]
    fn the_first_migration_is_the_schema_in_the_data_model_doc() {
        let doc = include_str!("../../../docs/data-model.md");
        let schema = doc
            .split_once("### Schema version 1")
            .and_then(|(_, rest)| rest.split_once("```sql\n"))
            .and_then(|(_, rest)| rest.split_once("```"))
            .map(|(block, _)| block)
            .expect("docs/data-model.md has a ```sql block under \"Schema version 1\"");

        assert_eq!(
            schema, MIGRATIONS[0],
            "update docs/data-model.md and 0001_initial.sql together"
        );
    }
    #[test]
    fn a_fresh_database_reaches_the_current_schema() {
        let (_dir, path) = temp_db();
        let store = Store::open(&path).unwrap();

        assert_eq!(store.schema_version().unwrap(), 1);
        assert_eq!(
            names(&store, "table"),
            BTreeSet::from(
                ["deliveries", "findings", "jobs", "repos", "verdicts"].map(String::from)
            )
        );
        assert_eq!(
            names(&store, "index"),
            BTreeSet::from(
                ["findings_by_state", "findings_live_fingerprint", "jobs_ready"].map(String::from)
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

        assert_eq!(store.schema_version().unwrap(), 1);
        assert_eq!(count_repos(&store), 1);
    }

    #[test]
    fn an_opener_that_waited_for_a_concurrent_migration_does_not_repeat_it() {
        let (_dir, path) = temp_db();
        let mut other = Connection::open(&path).unwrap();
        other.pragma_update_and_check(None, "journal_mode", "WAL", |_| Ok(())).unwrap();
        let migration = other.transaction_with_behavior(TransactionBehavior::Immediate).unwrap();
        migration.execute_batch(MIGRATIONS[0]).unwrap();
        migration.pragma_update(None, "user_version", 1).unwrap();

        let opener = std::thread::spawn({
            let path = path.clone();
            move || Store::open(&path).and_then(|store| store.schema_version())
        });
        std::thread::sleep(Duration::from_millis(100));
        migration.commit().unwrap();

        assert_eq!(opener.join().unwrap().unwrap(), 1);
    }

    #[test]
    fn a_database_from_a_newer_archer_is_refused() {
        let (_dir, path) = temp_db();
        Connection::open(&path).unwrap().pragma_update(None, "user_version", 99).unwrap();

        let error = Store::open(&path).err().unwrap();

        assert!(
            matches!(
                &error,
                StoreError::SchemaTooNew { path: p, found: 99, supported: 1 } if *p == path
            ),
            "{error:?}"
        );
        assert!(error.to_string().contains("upgrade Archer"), "{error}");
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
}
