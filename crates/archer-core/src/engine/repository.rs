//! Finding the repository of a worktree that may be gone: an agent's linked worktree is often
//! removed before its commits are reviewed, and they stay in the repository it shared.

use std::path::Path;

use crate::git::{CommitId, GitError, NotARepositoryReason, Repo};
use crate::queue::{self, Job, JobId, Target};
use crate::store::{Store, StoreError};

/// Why the repository of a job could not be opened.
#[derive(Debug, thiserror::Error)]
pub(super) enum OpenError {
    #[error(transparent)]
    Git(#[from] GitError),
    #[error(transparent)]
    Store(#[from] StoreError),
    /// The job reviews uncommitted changes, and the worktree they were in is gone.
    #[error("the worktree that held these uncommitted changes is gone")]
    ChangesGone,
}

/// The repository `job` is reviewed in: its own worktree, or another worktree of the same
/// repository when its own is gone and it reviews commits.
///
/// # Errors
///
/// [`OpenError::ChangesGone`] for uncommitted changes whose worktree is gone, and another
/// [`OpenError`] when the repository has no worktree left, or git or the database fails.
pub(super) fn open(store: &Store, job: &Job) -> Result<Repo, OpenError> {
    let git_dir = queue::git_dir(store, job.repo)?;
    if let Some(repo) = worktree_of(&git_dir, &job.worktree)? {
        return Ok(repo);
    }
    if matches!(job.target, Target::Snapshot(_)) {
        return Err(OpenError::ChangesGone);
    }
    let no_worktree_left = GitError::NotARepository {
        path: job.worktree.clone(),
        reason: NotARepositoryReason::Outside,
    };
    Ok(Repo::any_worktree_of(&git_dir)?.ok_or(no_worktree_left)?)
}

/// The repository to read the commits that review job `job` is about from, to show them: the
/// job's worktree, or another of the same repository when that is gone. `None` when there is no
/// such job, or its repository cannot be opened.
#[must_use]
pub fn repository_of_job(store: &Store, job: JobId) -> Option<Repo> {
    let job = queue::get(store, job).ok()??;
    let git_dir = queue::git_dir(store, job.repo).ok()?;
    match worktree_of(&git_dir, &job.worktree).ok()? {
        Some(repo) => Some(repo),
        None => Repo::any_worktree_of(&git_dir).ok()?,
    }
}

/// The worktree at `path` of the repository at `git_dir`. `None` when it is gone, also when
/// what is there now belongs to another repository, as a folder left behind inside one does.
fn worktree_of(git_dir: &Path, path: &Path) -> Result<Option<Repo>, GitError> {
    match Repo::discover(path) {
        Ok(repo) => Ok((repo.common_dir() == git_dir).then_some(repo)),
        Err(error) if is_gone(&error) => Ok(None),
        Err(error) => Err(error),
    }
}

/// The one repository in the database that has all of `commits`. `None` when none has, or
/// several do, because then nothing says which of them the commits were made in.
///
/// # Errors
///
/// Fails if the database fails. A repository git fails on is taken not to have them.
pub(super) fn holding(store: &Store, commits: &[CommitId]) -> Result<Option<Repo>, StoreError> {
    let mut holders = queue::git_dirs(store)?.into_iter().filter_map(|git_dir| {
        let repo = Repo::any_worktree_of(&git_dir).ok()??;
        repo.has_commits(commits).unwrap_or(false).then_some(repo)
    });
    let first = holders.next();
    Ok(if holders.next().is_some() { None } else { first })
}

/// Whether `error`, from [`Repo::discover`], says that no worktree is there.
pub(super) fn is_gone(error: &GitError) -> bool {
    matches!(error, GitError::NotARepository { reason: NotARepositoryReason::Outside, .. })
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::{Path, PathBuf};
    use std::process::Command;

    use tempfile::TempDir;

    use super::{OpenError, holding, open, repository_of_job};
    use crate::git::{CommitId, Repo};
    use crate::queue::{self, Job, NewJob, Priority, Request, Target};
    use crate::store::Store;
    use crate::time::Timestamp;

    const T0: Timestamp = Timestamp::from_millis(1_765_532_400_000);

    fn git(dir: &Path, args: &[&str]) -> String {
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
        assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
        String::from_utf8(output.stdout).unwrap().trim_end().to_owned()
    }

    fn commit(dir: &Path, message: &str) -> CommitId {
        git(dir, &["commit", "-q", "--allow-empty", "-m", message]);
        git(dir, &["rev-parse", "HEAD"]).parse().unwrap()
    }

    fn new_repo(dir: &Path) {
        fs::create_dir_all(dir).unwrap();
        git(dir, &["init", "-q", "-b", "main"]);
        commit(dir, "Base");
    }

    fn add_worktree(repo: &Path, path: &Path) -> PathBuf {
        git(repo, &["worktree", "add", "-q", path.to_str().unwrap()]);
        fs::canonicalize(path).unwrap()
    }

    fn remove_worktree(repo: &Path, path: &Path) {
        git(repo, &["worktree", "remove", "--force", path.to_str().unwrap()]);
    }

    fn claimed(store: &mut Store, worktree: &Path, target: Target) -> Job {
        let common_dir = Repo::discover(worktree).unwrap().common_dir().to_owned();
        let job = NewJob {
            repo: queue::register_repo(store, &common_dir, T0).unwrap(),
            worktree: worktree.to_owned(),
            target,
            priority: Priority::UserCommit,
            agent: None,
            session: None,
            transcript: None,
            requested: Request::Event,
        };
        queue::enqueue(store, &job, T0).unwrap();
        queue::claim_next(store, T0).unwrap().unwrap()
    }

    #[test]
    fn a_commit_of_a_removed_worktree_is_opened_in_the_main_worktree() {
        let dir = TempDir::new().unwrap();
        let main = dir.path().join("shop");
        new_repo(&main);
        let linked = add_worktree(&main, &dir.path().join("linked"));
        let mut store = Store::open_in_memory().unwrap();
        let target = Target::Commit(commit(&linked, "Work"));
        let job = claimed(&mut store, &linked, target);

        let before = open(&store, &job).unwrap();
        remove_worktree(&main, &linked);
        let after = open(&store, &job).unwrap();

        assert_eq!(before.worktree(), linked);
        assert_eq!(after.worktree(), fs::canonicalize(&main).unwrap());
        assert_eq!(after.common_dir(), before.common_dir());
    }

    #[test]
    fn a_commit_of_a_removed_worktree_of_a_bare_repository_is_opened_in_another_worktree() {
        let dir = TempDir::new().unwrap();
        new_repo(&dir.path().join("origin"));
        let bare = dir.path().join("shop.git");
        git(dir.path(), &["clone", "-q", "--bare", "origin", bare.to_str().unwrap()]);
        let removed = add_worktree(&bare, &dir.path().join("removed"));
        let kept = add_worktree(&bare, &dir.path().join("kept"));
        let mut store = Store::open_in_memory().unwrap();
        let target = Target::Commit(commit(&removed, "Work"));
        let job = claimed(&mut store, &removed, target);
        remove_worktree(&bare, &removed);

        let opened = open(&store, &job).unwrap();

        assert_eq!(opened.worktree(), kept);
        remove_worktree(&bare, &kept);
        let nowhere = open(&store, &job).unwrap_err().to_string();
        assert!(nowhere.contains("is not a directory inside a git worktree"), "{nowhere}");
    }

    #[test]
    fn uncommitted_changes_of_a_removed_worktree_are_gone() {
        let dir = TempDir::new().unwrap();
        let main = dir.path().join("shop");
        new_repo(&main);
        let linked = add_worktree(&main, &dir.path().join("linked"));
        fs::write(linked.join("calc.py"), "total = 1\n").unwrap();
        let mut store = Store::open_in_memory().unwrap();
        let snapshot = Repo::discover(&linked).unwrap().snapshot_worktree().unwrap();
        let job = claimed(&mut store, &linked, Target::Snapshot(snapshot));
        remove_worktree(&main, &linked);

        assert!(matches!(open(&store, &job), Err(OpenError::ChangesGone)));
        let shown = repository_of_job(&store, job.id).unwrap();
        assert_eq!(shown.worktree(), fs::canonicalize(&main).unwrap(), "to show earlier commits");
    }

    #[test]
    fn a_leftover_folder_inside_another_repository_is_not_the_removed_worktree() {
        let dir = TempDir::new().unwrap();
        let (main, other) = (dir.path().join("shop"), dir.path().join("work"));
        new_repo(&main);
        new_repo(&other);
        let [committed, edited] =
            ["committed", "edited"].map(|name| add_worktree(&main, &other.join(name)));
        fs::write(edited.join("calc.py"), "total = 1\n").unwrap();
        let mut store = Store::open_in_memory().unwrap();
        let target = Target::Commit(commit(&committed, "Work"));
        let commit_job = claimed(&mut store, &committed, target);
        let snapshot = Repo::discover(&edited).unwrap().snapshot_worktree().unwrap();
        let snapshot_job = claimed(&mut store, &edited, Target::Snapshot(snapshot));
        for worktree in [&committed, &edited] {
            remove_worktree(&main, worktree);
            fs::create_dir(worktree).unwrap();
        }

        let opened = open(&store, &commit_job).unwrap();

        assert_eq!(opened.worktree(), fs::canonicalize(&main).unwrap());
        let gone = open(&store, &snapshot_job);
        assert!(matches!(gone, Err(OpenError::ChangesGone)), "{gone:?}");
    }

    #[test]
    fn commits_are_found_in_the_one_repository_that_has_them_all() {
        let dir = TempDir::new().unwrap();
        let (shop, blog) = (dir.path().join("shop"), dir.path().join("blog"));
        let mut store = Store::open_in_memory().unwrap();
        for repo in [&shop, &blog] {
            new_repo(repo);
            commit(repo, &format!("Start {}", repo.display()));
            let common_dir = Repo::discover(repo).unwrap().common_dir().to_owned();
            queue::register_repo(&mut store, &common_dir, T0).unwrap();
        }
        queue::register_repo(&mut store, &dir.path().join("deleted/.git"), T0).unwrap();
        let (in_shop, in_blog) = (commit(&shop, "Sell"), commit(&blog, "Write"));

        let found = |commits: &[CommitId]| {
            holding(&store, commits).unwrap().map(|repo| repo.worktree().to_owned())
        };

        assert_eq!(found(std::slice::from_ref(&in_shop)), Some(fs::canonicalize(&shop).unwrap()));
        assert_eq!(found(&[in_shop.clone(), in_blog]), None);
        git(&blog, &["fetch", "-q", shop.to_str().unwrap(), "main"]);
        assert_eq!(found(&[in_shop]), None, "both repositories have it now");
    }
}
