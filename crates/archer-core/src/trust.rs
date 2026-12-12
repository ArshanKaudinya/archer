//! Whether the user lets Archer run a repository's own tools, which run code from it.
//!
//! The choice lives only in Archer's database, so cloning a repository can never make
//! Archer run its code.

use rusqlite::{Connection, params};

use crate::queue::RepoId;
use crate::store::{Store, StoreError};
use crate::time::Timestamp;

/// Since when `repo` has been trusted, or `None` if it is not.
///
/// # Errors
///
/// Fails if the database fails.
pub fn trusted_since(store: &Store, repo: RepoId) -> Result<Option<Timestamp>, StoreError> {
    store.read(|conn| read_trusted_at(conn, repo))
}

/// Trusts `repo` from `now`, unless it is trusted already. Returns since when it was
/// trusted before this call, or `None` if this call trusted it.
///
/// # Errors
///
/// Fails if the database fails.
pub fn grant(
    store: &mut Store,
    repo: RepoId,
    now: Timestamp,
) -> Result<Option<Timestamp>, StoreError> {
    store.write(|tx| {
        let before = read_trusted_at(tx, repo)?;
        if before.is_none() {
            tx.execute(
                "UPDATE repos SET trusted_at = ?2 WHERE id = ?1",
                params![repo.0, now.as_millis()],
            )?;
        }
        Ok(before)
    })
}

/// Stops trusting `repo`. Returns since when it was trusted before this call, or `None` if
/// it was not.
///
/// # Errors
///
/// Fails if the database fails.
pub fn revoke(store: &mut Store, repo: RepoId) -> Result<Option<Timestamp>, StoreError> {
    store.write(|tx| {
        let before = read_trusted_at(tx, repo)?;
        if before.is_some() {
            tx.execute("UPDATE repos SET trusted_at = NULL WHERE id = ?1", [repo.0])?;
        }
        Ok(before)
    })
}

fn read_trusted_at(conn: &Connection, repo: RepoId) -> Result<Option<Timestamp>, StoreError> {
    let millis: Option<i64> =
        conn.query_row("SELECT trusted_at FROM repos WHERE id = ?1", [repo.0], |row| row.get(0))?;
    Ok(millis.map(Timestamp::from_millis))
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::{grant, revoke, trusted_since};
    use crate::queue::{self, RepoId};
    use crate::store::Store;
    use crate::time::Timestamp;

    const MONDAY: Timestamp = Timestamp::from_millis(1_765_532_400_000);
    const TUESDAY: Timestamp = Timestamp::from_millis(1_765_618_800_000);

    fn store_with(git_dirs: &[&str]) -> (Store, Vec<RepoId>) {
        let mut store = Store::open_in_memory().unwrap();
        let repos = git_dirs
            .iter()
            .map(|dir| queue::register_repo(&mut store, Path::new(dir), MONDAY).unwrap())
            .collect();
        (store, repos)
    }

    #[test]
    fn a_new_repository_is_not_trusted() {
        let (store, repos) = store_with(&["/src/shop/.git"]);

        assert_eq!(trusted_since(&store, repos[0]).unwrap(), None);
    }

    #[test]
    fn granting_trusts_from_now_and_granting_again_keeps_the_first_time() {
        let (mut store, repos) = store_with(&["/src/shop/.git"]);

        let first = grant(&mut store, repos[0], MONDAY).unwrap();
        let second = grant(&mut store, repos[0], TUESDAY).unwrap();

        assert_eq!(first, None);
        assert_eq!(second, Some(MONDAY));
        assert_eq!(trusted_since(&store, repos[0]).unwrap(), Some(MONDAY));
    }

    #[test]
    fn revoking_says_since_when_it_was_trusted_and_revoking_again_changes_nothing() {
        let (mut store, repos) = store_with(&["/src/shop/.git"]);
        grant(&mut store, repos[0], MONDAY).unwrap();

        let first = revoke(&mut store, repos[0]).unwrap();
        let second = revoke(&mut store, repos[0]).unwrap();

        assert_eq!(first, Some(MONDAY));
        assert_eq!(second, None);
        assert_eq!(trusted_since(&store, repos[0]).unwrap(), None);
    }

    #[test]
    fn trust_belongs_to_one_repository() {
        let (mut store, repos) = store_with(&["/src/shop/.git", "/src/blog/.git"]);

        grant(&mut store, repos[0], MONDAY).unwrap();

        assert_eq!(trusted_since(&store, repos[1]).unwrap(), None);
    }
}
