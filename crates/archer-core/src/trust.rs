//! Whether the user lets Archer run a repository's own tools, which run code from it.
//!
//! The choice lives only in Archer's database, so cloning a repository can never make
//! Archer run its code. It is kept for the path of the repository's git directory, with what
//! made the repository there the one trusted: that directory's device and inode, and the
//! root commits `HEAD` descended from. A repository made later at the same path is not
//! trusted, and neither is a folder whose `.git` file borrows a trusted git directory.

use std::fs;
use std::io;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

use rusqlite::{Connection, OptionalExtension, params};

use crate::git::{CommitId, GitError, Repo};
use crate::queue::RepoId;
use crate::store::{Store, StoreError};
use crate::time::Timestamp;

/// The most root commits kept to recognise a repository by. Most have one.
const MAX_ROOT_COMMITS: usize = 16;

/// Whether one worktree may run its repository's own tools.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Trust {
    /// Trusted, since this time.
    Trusted(Timestamp),
    /// Never trusted, or trust was taken back.
    NotTrusted,
    /// Trusted before, but the repository at the same path is a different one now.
    DifferentRepository,
    /// The repository is trusted, but this folder is not one of its worktrees: its `.git`
    /// file names the repository's git directory from elsewhere.
    NotItsWorktree,
}

impl Trust {
    /// Since when the worktree has been trusted, or `None` if it is not.
    #[must_use]
    pub fn since(self) -> Option<Timestamp> {
        match self {
            Trust::Trusted(since) => Some(since),
            Trust::NotTrusted | Trust::DifferentRepository | Trust::NotItsWorktree => None,
        }
    }
}

/// Why trust could not be read or given.
#[derive(Debug, thiserror::Error)]
pub enum TrustError {
    /// The database failed.
    #[error(transparent)]
    Store(#[from] StoreError),
    /// git could not tell which repository or worktree this is.
    #[error(transparent)]
    Git(#[from] GitError),
    /// The repository's git directory could not be examined.
    #[error("could not read {}: {source}", path.display())]
    Io {
        /// The git directory.
        path: PathBuf,
        /// The underlying error.
        #[source]
        source: io::Error,
    },
    /// `archer trust` was run in a folder that is not one of its repository's worktrees.
    #[error(
        "{} is not a worktree of the repository whose git directory, {}, its `.git` file \
         names, so Archer cannot trust it; run `archer trust` in a worktree that \
         `git worktree list` shows",
        worktree.display(),
        common_dir.display()
    )]
    NotItsWorktree {
        /// The folder `archer trust` was run in.
        worktree: PathBuf,
        /// The git directory its `.git` file names.
        common_dir: PathBuf,
    },
}

/// Whether `repo`'s worktree may run the repository's own tools. `repo_id` is Archer's id
/// for `repo`'s repository.
///
/// # Errors
///
/// Fails if the database fails, or git or the git directory cannot be read.
pub fn check(store: &Store, repo_id: RepoId, repo: &Repo) -> Result<Trust, TrustError> {
    let Some(granted) = store.read(|conn| read_granted(conn, repo_id))? else {
        return Ok(Trust::NotTrusted);
    };
    if !granted.is_for(repo)? {
        return Ok(Trust::DifferentRepository);
    }
    if !repo.is_own_worktree()? {
        return Ok(Trust::NotItsWorktree);
    }
    Ok(Trust::Trusted(granted.at))
}

/// Trusts `repo`'s repository from `now`, unless it is trusted already. Returns since when
/// it was trusted before this call, or `None` if this call trusted it. `repo_id` is Archer's
/// id for `repo`'s repository.
///
/// # Errors
///
/// [`TrustError::NotItsWorktree`] when `repo`'s worktree is not one of its repository's, or
/// another [`TrustError`] when the database, git or the git directory fails.
pub fn grant(
    store: &mut Store,
    repo_id: RepoId,
    repo: &Repo,
    now: Timestamp,
) -> Result<Option<Timestamp>, TrustError> {
    if !repo.is_own_worktree()? {
        return Err(TrustError::NotItsWorktree {
            worktree: repo.worktree().to_owned(),
            common_dir: repo.common_dir().to_owned(),
        });
    }
    if let Some(granted) = store.read(|conn| read_granted(conn, repo_id))?
        && granted.is_for(repo)?
    {
        return Ok(Some(granted.at));
    }
    let identity = Identity::of(repo)?;
    store.write(|tx| {
        tx.execute(
            "UPDATE repos SET trusted_at = ?2, trusted_device = ?3, trusted_inode = ?4,
                              trusted_roots = ?5
             WHERE id = ?1",
            params![
                repo_id.0,
                now.as_millis(),
                identity.device.cast_signed(),
                identity.inode.cast_signed(),
                identity.roots_text(),
            ],
        )?;
        Ok(())
    })?;
    Ok(None)
}

/// Stops trusting the repository Archer knows as `repo`. Returns since when it was trusted
/// before this call, or `None` if it was not.
///
/// # Errors
///
/// Fails if the database fails.
pub fn revoke(store: &mut Store, repo: RepoId) -> Result<Option<Timestamp>, StoreError> {
    store.write(|tx| {
        let before: Option<i64> =
            tx.query_row("SELECT trusted_at FROM repos WHERE id = ?1", [repo.0], |row| row.get(0))?;
        if before.is_some() {
            tx.execute(
                "UPDATE repos SET trusted_at = NULL, trusted_device = NULL, trusted_inode = NULL,
                                  trusted_roots = NULL
                 WHERE id = ?1",
                [repo.0],
            )?;
        }
        Ok(before.map(Timestamp::from_millis))
    })
}

/// A trust the user gave, and the repository it was given to: `None` when that cannot be
/// read, so it is for no repository.
struct Granted {
    at: Timestamp,
    identity: Option<Identity>,
}

impl Granted {
    fn is_for(&self, repo: &Repo) -> Result<bool, TrustError> {
        self.identity.as_ref().map_or(Ok(false), |identity| identity.matches(repo))
    }
}

/// What makes a repository the one at its path when it was trusted.
struct Identity {
    /// The device and inode of its git directory: a directory made later at the same path
    /// has other ones, unless the file system reused the inode.
    device: u64,
    inode: u64,
    /// The commits with no parent that `HEAD` descended from, which a repository made later
    /// at the same path would not have, unless it is a clone of the same history. Empty
    /// while `HEAD` was unborn.
    roots: Vec<CommitId>,
}

impl Identity {
    fn of(repo: &Repo) -> Result<Self, TrustError> {
        let (device, inode) = file_id(repo.common_dir())?;
        Ok(Self { device, inode, roots: repo.root_commits(MAX_ROOT_COMMITS)? })
    }

    /// Whether `repo`'s repository is the one this identifies. Its root commits must still
    /// be there rather than be the same, so that checking out an unrelated branch keeps it.
    fn matches(&self, repo: &Repo) -> Result<bool, TrustError> {
        if file_id(repo.common_dir())? != (self.device, self.inode) {
            return Ok(false);
        }
        Ok(self.roots.is_empty() || repo.has_commits(&self.roots)?)
    }

    fn roots_text(&self) -> String {
        self.roots.iter().map(CommitId::as_str).collect::<Vec<_>>().join(" ")
    }
}

fn file_id(path: &Path) -> Result<(u64, u64), TrustError> {
    let metadata =
        fs::metadata(path).map_err(|source| TrustError::Io { path: path.to_owned(), source })?;
    Ok((metadata.dev(), metadata.ino()))
}

/// The trust given to `repo`, if any.
fn read_granted(conn: &Connection, repo: RepoId) -> Result<Option<Granted>, StoreError> {
    let granted = conn
        .query_row(
            "SELECT trusted_at, trusted_device, trusted_inode, trusted_roots
             FROM repos WHERE id = ?1",
            [repo.0],
            |row| {
                let at: Option<i64> = row.get(0)?;
                let identity = stored_identity(row.get(1)?, row.get(2)?, row.get(3)?);
                Ok(at.map(|at| Granted { at: Timestamp::from_millis(at), identity }))
            },
        )
        .optional()?;
    Ok(granted.flatten())
}

fn stored_identity(
    device: Option<i64>,
    inode: Option<i64>,
    roots: Option<String>,
) -> Option<Identity> {
    let roots = roots?.split_whitespace().map(|root| root.parse().ok()).collect::<Option<_>>()?;
    Some(Identity { device: device?.cast_unsigned(), inode: inode?.cast_unsigned(), roots })
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::Path;
    use std::process::Command;

    use tempfile::TempDir;

    use super::{Trust, TrustError, check, grant, revoke};
    use crate::git::Repo;
    use crate::queue::{self, RepoId};
    use crate::store::Store;
    use crate::time::Timestamp;

    const MONDAY: Timestamp = Timestamp::from_millis(1_765_532_400_000);
    const TUESDAY: Timestamp = Timestamp::from_millis(1_765_618_800_000);

    fn git(dir: &Path, args: &[&str]) {
        let output = Command::new("git")
            .args(args)
            .current_dir(dir)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_AUTHOR_NAME", "Ada Author")
            .env("GIT_AUTHOR_EMAIL", "ada@example.com")
            .env("GIT_COMMITTER_NAME", "Ada Author")
            .env("GIT_COMMITTER_EMAIL", "ada@example.com")
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }

    /// A repository with one commit, whose message tells it apart from others.
    fn new_repo(at: &Path, message: &str) -> Repo {
        fs::create_dir_all(at).unwrap();
        git(at, &["init", "-q", "-b", "main"]);
        git(at, &["commit", "-q", "--allow-empty", "-m", message]);
        Repo::discover(at).unwrap()
    }

    fn registered(store: &mut Store, repo: &Repo) -> RepoId {
        queue::register_repo(store, repo.common_dir(), MONDAY).unwrap()
    }

    #[test]
    fn a_new_repository_is_not_trusted() {
        let dir = TempDir::new().unwrap();
        let repo = new_repo(dir.path(), "First");
        let mut store = Store::open_in_memory().unwrap();
        let id = registered(&mut store, &repo);

        assert_eq!(check(&store, id, &repo).unwrap(), Trust::NotTrusted);
    }

    #[test]
    fn granting_trusts_from_now_and_granting_again_keeps_the_first_time() {
        let dir = TempDir::new().unwrap();
        let repo = new_repo(dir.path(), "First");
        let mut store = Store::open_in_memory().unwrap();
        let id = registered(&mut store, &repo);

        let first = grant(&mut store, id, &repo, MONDAY).unwrap();
        let second = grant(&mut store, id, &repo, TUESDAY).unwrap();

        assert_eq!(first, None);
        assert_eq!(second, Some(MONDAY));
        assert_eq!(check(&store, id, &repo).unwrap(), Trust::Trusted(MONDAY));
    }

    #[test]
    fn revoking_says_since_when_it_was_trusted_and_revoking_again_changes_nothing() {
        let dir = TempDir::new().unwrap();
        let repo = new_repo(dir.path(), "First");
        let mut store = Store::open_in_memory().unwrap();
        let id = registered(&mut store, &repo);
        grant(&mut store, id, &repo, MONDAY).unwrap();

        let first = revoke(&mut store, id).unwrap();
        let second = revoke(&mut store, id).unwrap();

        assert_eq!(first, Some(MONDAY));
        assert_eq!(second, None);
        assert_eq!(check(&store, id, &repo).unwrap(), Trust::NotTrusted);
    }

    #[test]
    fn trust_belongs_to_one_repository() {
        let dir = TempDir::new().unwrap();
        let shop = new_repo(&dir.path().join("shop"), "Shop");
        let blog = new_repo(&dir.path().join("blog"), "Blog");
        let mut store = Store::open_in_memory().unwrap();
        let (shop_id, blog_id) = (registered(&mut store, &shop), registered(&mut store, &blog));

        grant(&mut store, shop_id, &shop, MONDAY).unwrap();

        assert_eq!(check(&store, blog_id, &blog).unwrap(), Trust::NotTrusted);
    }

    #[test]
    fn a_repository_made_again_at_a_trusted_path_is_not_trusted_until_trusted_again() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("proj");
        let trusted = new_repo(&path, "Trusted");
        let mut store = Store::open_in_memory().unwrap();
        let id = registered(&mut store, &trusted);
        grant(&mut store, id, &trusted, MONDAY).unwrap();

        fs::remove_dir_all(&path).unwrap();
        let other = new_repo(&path, "Someone else's");

        assert_eq!(other.common_dir(), trusted.common_dir());
        assert_eq!(check(&store, id, &other).unwrap(), Trust::DifferentRepository);
        assert_eq!(grant(&mut store, id, &other, TUESDAY).unwrap(), None);
        assert_eq!(check(&store, id, &other).unwrap(), Trust::Trusted(TUESDAY));
    }

    #[test]
    fn checking_out_an_unrelated_branch_keeps_the_trust() {
        let dir = TempDir::new().unwrap();
        let repo = new_repo(dir.path(), "First");
        let mut store = Store::open_in_memory().unwrap();
        let id = registered(&mut store, &repo);
        grant(&mut store, id, &repo, MONDAY).unwrap();

        git(dir.path(), &["checkout", "-q", "--orphan", "pages"]);
        git(dir.path(), &["commit", "-q", "--allow-empty", "-m", "Pages"]);

        assert_eq!(check(&store, id, &repo).unwrap(), Trust::Trusted(MONDAY));
    }

    #[test]
    fn a_folder_whose_git_file_borrows_a_trusted_git_directory_is_not_trusted() {
        let dir = TempDir::new().unwrap();
        let trusted = new_repo(&dir.path().join("trusted"), "Trusted");
        let mut store = Store::open_in_memory().unwrap();
        let id = registered(&mut store, &trusted);
        grant(&mut store, id, &trusted, MONDAY).unwrap();
        let borrower = dir.path().join("borrower");
        fs::create_dir(&borrower).unwrap();
        let gitdir = format!("gitdir: {}\n", trusted.common_dir().display());
        fs::write(borrower.join(".git"), gitdir).unwrap();

        let borrowing = Repo::discover(&borrower).unwrap();

        assert_eq!(borrowing.common_dir(), trusted.common_dir());
        assert_eq!(check(&store, id, &borrowing).unwrap(), Trust::NotItsWorktree);
        let refused = grant(&mut store, id, &borrowing, TUESDAY).unwrap_err();
        assert!(matches!(refused, TrustError::NotItsWorktree { .. }), "{refused:?}");
        assert_eq!(check(&store, id, &trusted).unwrap(), Trust::Trusted(MONDAY));
    }

    #[test]
    fn a_linked_worktree_shares_its_repositorys_trust() {
        let dir = TempDir::new().unwrap();
        let main = new_repo(&dir.path().join("main"), "First");
        let mut store = Store::open_in_memory().unwrap();
        let id = registered(&mut store, &main);
        grant(&mut store, id, &main, MONDAY).unwrap();
        let linked = dir.path().join("linked");
        git(main.worktree(), &["worktree", "add", "-q", linked.to_str().unwrap()]);

        let linked = Repo::discover(&linked).unwrap();

        assert_eq!(check(&store, id, &linked).unwrap(), Trust::Trusted(MONDAY));
    }

    #[test]
    fn a_repository_trusted_before_its_first_commit_stays_trusted_after_it() {
        let dir = TempDir::new().unwrap();
        git(dir.path(), &["init", "-q", "-b", "main"]);
        let repo = Repo::discover(dir.path()).unwrap();
        let mut store = Store::open_in_memory().unwrap();
        let id = registered(&mut store, &repo);
        grant(&mut store, id, &repo, MONDAY).unwrap();

        git(dir.path(), &["commit", "-q", "--allow-empty", "-m", "First"]);

        assert_eq!(check(&store, id, &repo).unwrap(), Trust::Trusted(MONDAY));
    }
}
