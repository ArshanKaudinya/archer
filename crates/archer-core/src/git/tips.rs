//! The commits at the ends of a repository's branches and worktrees, and what differs between
//! an earlier commit and one of them. Every call takes at most the time it is given, and fails
//! with [`GitError::TimedOut`] past it.

use std::collections::BTreeSet;
use std::process::Command;
use std::str::FromStr;
use std::time::{Duration, Instant};

use super::history::BRANCH_REF_PREFIX;
use super::{
    BlobId, CommitId, GitError, InvalidObjectId, RENAME_LIMIT, Repo, TreeId, parse_id,
    stdout_fed_within, stdout_within, unexpected, utf8,
};

const ORIGIN_HEAD: &str = "refs/remotes/origin/HEAD";
const ORIGIN_PREFIX: &str = "refs/remotes/origin/";

/// A path that one of two trees does not have, or has with other content.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) struct ChangedEntry {
    /// The path it had in the earlier tree, as git stores it; `None` for an added one.
    pub(crate) old_path: Option<Vec<u8>>,
    pub(crate) now: EntryKind,
}

/// What a path is in the later of two trees.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) enum EntryKind {
    File(BlobId),
    Symlink,
    Submodule,
    Deleted,
}

impl Repo {
    /// The commit `HEAD` names in each of the repository's worktrees, leaving out one with no
    /// commit yet, and one whose folder is gone unless it is locked, as on a missing volume.
    pub(crate) fn worktree_heads(&self, time_limit: Duration) -> Result<Vec<CommitId>, GitError> {
        let mut command = self.git(&["worktree", "list", "--porcelain"])?;
        let (listing, _) = stdout_within(&mut command, &[], usize::MAX, time_limit)?;
        String::from_utf8_lossy(&listing)
            .split("\n\n")
            .filter(|worktree| {
                !worktree.lines().any(|line| line.split(' ').next() == Some("prunable"))
            })
            .filter_map(|worktree| worktree.lines().find_map(|line| line.strip_prefix("HEAD ")))
            .filter(|head| head.bytes().any(|digit| digit != b'0'))
            .map(|head| parse_id(&command, head))
            .collect()
    }

    /// The last commits of the branches that may be the default one: the branch `origin/HEAD`
    /// names, as last fetched or pushed, the local branch of the same name, and the local
    /// `main` and `master`.
    pub(crate) fn default_branch_tips(
        &self,
        time_limit: Duration,
    ) -> Result<Vec<CommitId>, GitError> {
        let mut command = self.git(&["symbolic-ref", "--quiet", ORIGIN_HEAD])?;
        let named = match stdout_within(&mut command, &[], usize::MAX, time_limit) {
            Ok((name, _)) => utf8(&command, name)?,
            Err(GitError::CommandFailed { .. }) => String::new(),
            Err(error) => return Err(error),
        };
        let same_name = named
            .trim_end()
            .strip_prefix(ORIGIN_PREFIX)
            .map(|branch| format!("{BRANCH_REF_PREFIX}{branch}"));
        let mut refs = vec![ORIGIN_HEAD, "refs/heads/main", "refs/heads/master"];
        refs.extend(same_name.as_deref());
        self.each_ref("%(objectname)", &[], &refs, time_limit)
    }

    /// The trees of the last commits of the local branches that have `commit` in their history,
    /// each tree once.
    ///
    /// # Errors
    ///
    /// [`GitError::UnknownRevision`] when `commit` does not exist, or another [`GitError`].
    pub(crate) fn branch_trees_containing(
        &self,
        commit: &CommitId,
        time_limit: Duration,
    ) -> Result<Vec<TreeId>, GitError> {
        let filter = ["--contains", commit.as_str()];
        self.each_ref("%(tree)", &filter, &[BRANCH_REF_PREFIX], time_limit)
    }

    /// The different ids that `field` names for the refs under `refs` that pass `filter`.
    fn each_ref<T: FromStr<Err = InvalidObjectId> + Ord>(
        &self,
        field: &str,
        filter: &[&str],
        refs: &[&str],
        time_limit: Duration,
    ) -> Result<Vec<T>, GitError> {
        let format = format!("--format={field}");
        let args = [&["for-each-ref", &format], filter, refs].concat();
        let mut command = self.git(&args)?;
        let named = filter.get(1..).unwrap_or_default();
        let (listing, _) = stdout_within(&mut command, named, usize::MAX, time_limit)?;
        let ids: BTreeSet<T> = utf8(&command, listing)?
            .lines()
            .map(|id| parse_id(&command, id))
            .collect::<Result<_, _>>()?;
        Ok(ids.into_iter().collect())
    }

    /// The tree of each of `commits`, in the same order.
    ///
    /// # Errors
    ///
    /// [`GitError::UnknownRevision`] when a commit does not exist, or another [`GitError`].
    pub(crate) fn trees_of(
        &self,
        commits: &[CommitId],
        time_limit: Duration,
    ) -> Result<Vec<TreeId>, GitError> {
        let ids: Vec<&str> = commits.iter().map(CommitId::as_str).collect();
        let trees: Vec<String> = ids.iter().map(|id| format!("{id}^{{tree}}")).collect();
        let mut args = vec!["rev-parse"];
        args.extend(trees.iter().map(String::as_str));
        let mut command = self.git(&args)?;
        let (listing, _) = stdout_within(&mut command, &ids, usize::MAX, time_limit)?;
        utf8(&command, listing)?.lines().map(|id| parse_id(&command, id)).collect()
    }

    /// Whether `commit` is one of `tips` or in the history of one.
    ///
    /// # Errors
    ///
    /// [`GitError::UnknownRevision`] when a commit does not exist, or another [`GitError`].
    pub(crate) fn is_in_history_of(
        &self,
        commit: &CommitId,
        tips: &[CommitId],
        time_limit: Duration,
    ) -> Result<bool, GitError> {
        let mut args = vec!["rev-list", "--max-count=1", commit.as_str(), "--not"];
        args.extend(tips.iter().map(CommitId::as_str));
        let mut command = self.git(&args)?;
        let (outside, _) = stdout_within(&mut command, &[commit.as_str()], usize::MAX, time_limit)?;
        Ok(outside.is_empty())
    }

    /// For each of `trees`, in the same order, every path that is not the same in it as in
    /// `commit`, finding renames as [`Repo::diff`] does.
    ///
    /// # Errors
    ///
    /// [`GitError::UnknownRevision`] when `commit` does not exist, or another [`GitError`].
    pub(crate) fn changes_since(
        &self,
        commit: &CommitId,
        trees: &[TreeId],
        time_limit: Duration,
    ) -> Result<Vec<Vec<ChangedEntry>>, GitError> {
        let ends_at = Instant::now() + time_limit;
        let mut command = self.git(&[
            "diff-tree",
            "--stdin",
            "-r",
            "--raw",
            "-z",
            "--no-abbrev",
            "-M",
            RENAME_LIMIT,
            // A submodule's settings can hide its changes otherwise.
            "--ignore-submodules=none",
        ])?;
        let earlier = self.trees_of(std::slice::from_ref(commit), time_limit)?;
        let earlier = earlier.first().ok_or_else(|| unexpected(&command, "no tree to compare"))?;
        let pairs: Vec<String> =
            trees.iter().map(|tree| format!("{} {}\n", earlier.as_str(), tree.as_str())).collect();
        let left = ends_at.saturating_duration_since(Instant::now());
        let listing = stdout_fed_within(&mut command, pairs.concat().as_bytes(), left)?;
        parse_raw(&command, &pairs, &listing)
    }
}

/// Reads what `git diff-tree --stdin --raw -z --no-abbrev` prints for `pairs`, lines of two
/// trees: each line, then its changes. A change is
/// `:<old mode> <new mode> <old id> <new id> <status>`, then its path, and the new path of a
/// rename or a copy, each ending with NUL.
fn parse_raw(
    command: &Command,
    pairs: &[String],
    listing: &[u8],
) -> Result<Vec<Vec<ChangedEntry>>, GitError> {
    let malformed = || unexpected(command, "a change is malformed");
    let next_field = |rest: &mut &[u8]| -> Result<Vec<u8>, GitError> {
        let end = rest.iter().position(|byte| *byte == 0).ok_or_else(malformed)?;
        let field = rest[..end].to_vec();
        *rest = &rest[end + 1..];
        Ok(field)
    };
    let mut rest = listing;
    let mut changes = Vec::with_capacity(pairs.len());
    for pair in pairs {
        rest = rest
            .strip_prefix(pair.as_bytes())
            .ok_or_else(|| unexpected(command, "a pair of trees is missing"))?;
        let mut entries = Vec::new();
        while rest.starts_with(b":") {
            let change = utf8(command, next_field(&mut rest)?)?;
            let mut parts = change.split(' ');
            let (Some(_), Some(mode), Some(_), Some(id), Some(status), None) = (
                parts.next(),
                parts.next(),
                parts.next(),
                parts.next(),
                parts.next(),
                parts.next(),
            ) else {
                return Err(malformed());
            };
            let path = next_field(&mut rest)?;
            if status.starts_with(['R', 'C']) {
                next_field(&mut rest)?;
            }
            let now = match mode {
                "000000" => EntryKind::Deleted,
                "120000" => EntryKind::Symlink,
                "160000" => EntryKind::Submodule,
                _ => EntryKind::File(parse_id(command, id)?),
            };
            // The file a copy was made from is still there, or has a change of its own.
            let old_path = (!status.starts_with(['A', 'C'])).then_some(path);
            entries.push(ChangedEntry { old_path, now });
        }
        changes.push(entries);
    }
    Ok(changes)
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::Path;

    use tempfile::TempDir;

    use super::*;

    const LONG: Duration = Duration::from_secs(60);

    fn run_git(dir: &Path, args: &[&str]) -> String {
        let output = Command::new("git")
            .args(["-c", "user.name=Ada Author", "-c", "user.email=ada@example.com"])
            .args(args)
            .current_dir(dir)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .output()
            .unwrap();
        assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
        String::from_utf8(output.stdout).unwrap().trim_end().to_owned()
    }

    fn new_repo() -> (TempDir, Repo) {
        let dir = TempDir::new().unwrap();
        run_git(dir.path(), &["init", "-q", "-b", "main"]);
        let repo = Repo::discover(dir.path()).unwrap();
        (dir, repo)
    }

    fn commit_file(dir: &Path, path: &str, content: &str) -> CommitId {
        fs::write(dir.join(path), content).unwrap();
        run_git(dir, &["add", "-A"]);
        run_git(dir, &["commit", "-q", "-m", "Change"]);
        run_git(dir, &["rev-parse", "HEAD"]).parse().unwrap()
    }

    fn sorted(mut commits: Vec<CommitId>) -> Vec<CommitId> {
        commits.sort_unstable_by(|a, b| a.as_str().cmp(b.as_str()));
        commits
    }

    #[test]
    fn worktree_heads_leave_out_a_removed_worktree_but_not_a_locked_one() {
        let (dir, repo) = new_repo();
        assert_eq!(repo.worktree_heads(LONG).unwrap(), [], "unborn");
        let mut expected = vec![commit_file(dir.path(), "a.txt", "a\n")];
        let parent = TempDir::new().unwrap();
        for name in ["kept", "locked", "removed"] {
            let worktree = parent.path().join(name);
            let path = worktree.to_str().unwrap();
            run_git(dir.path(), &["worktree", "add", "-q", "--detach", path]);
            let head = commit_file(&worktree, "a.txt", name);
            if name == "locked" {
                run_git(dir.path(), &["worktree", "lock", path]);
            }
            if name != "kept" {
                fs::remove_dir_all(&worktree).unwrap();
            }
            if name != "removed" {
                expected.push(head);
            }
        }

        assert_eq!(sorted(repo.worktree_heads(LONG).unwrap()), sorted(expected));
    }

    #[test]
    fn default_branch_tips_are_origins_its_local_branch_main_and_master() {
        let (dir, repo) = new_repo();
        assert_eq!(repo.default_branch_tips(LONG).unwrap(), []);
        let mut expected = Vec::new();
        for branch in ["main", "master", "trunk", "feature"] {
            run_git(dir.path(), &["checkout", "-q", "-B", branch]);
            let tip = commit_file(dir.path(), "a.txt", branch);
            if branch == "trunk" {
                run_git(dir.path(), &["update-ref", "refs/remotes/origin/trunk", "HEAD~1"]);
            } else if branch != "feature" {
                expected.push(tip);
            }
        }
        assert_eq!(repo.default_branch_tips(LONG).unwrap(), sorted(expected.clone()));

        run_git(dir.path(), &["symbolic-ref", ORIGIN_HEAD, "refs/remotes/origin/trunk"]);
        expected.push(run_git(dir.path(), &["rev-parse", "trunk"]).parse().unwrap());

        assert_eq!(repo.default_branch_tips(LONG).unwrap(), sorted(expected));
    }

    #[test]
    fn a_commit_is_in_the_history_of_the_branches_made_from_it() {
        let (dir, repo) = new_repo();
        let first = commit_file(dir.path(), "a.txt", "1\n");
        let main = commit_file(dir.path(), "a.txt", "2\n");
        run_git(dir.path(), &["checkout", "-q", "-b", "feature", "HEAD~1"]);
        let feature = commit_file(dir.path(), "a.txt", "3\n");
        let missing: CommitId = "1".repeat(40).parse().unwrap();

        let both = sorted(vec![main.clone(), feature.clone()]);
        let trees = repo.trees_of(&[main.clone(), feature.clone()], LONG).unwrap();
        run_git(dir.path(), &["commit", "-q", "--allow-empty", "-m", "The same tree"]);
        let mut distinct = trees.clone();
        distinct.sort_unstable();
        assert_eq!(repo.branch_trees_containing(&first, LONG).unwrap(), distinct);
        assert_eq!(repo.branch_trees_containing(&main, LONG).unwrap(), trees[..1]);
        assert!(repo.is_in_history_of(&main, &both, LONG).unwrap());
        assert!(repo.is_in_history_of(&first, std::slice::from_ref(&feature), LONG).unwrap());
        assert!(!repo.is_in_history_of(&main, &[feature], LONG).unwrap());
        for error in [
            repo.branch_trees_containing(&missing, LONG).unwrap_err(),
            repo.trees_of(std::slice::from_ref(&missing), LONG).unwrap_err(),
            repo.is_in_history_of(&missing, &both, LONG).unwrap_err(),
        ] {
            assert!(matches!(error, GitError::UnknownRevision { .. }), "{error:?}");
        }
    }

    #[test]
    fn changes_since_a_commit_name_the_old_path_and_what_each_path_is_now() {
        let (dir, repo) = new_repo();
        let long = "a line of some length\n".repeat(20);
        fs::write(dir.path().join("moved.txt"), &long).unwrap();
        fs::write(dir.path().join("link"), "a file\n").unwrap();
        fs::write(dir.path().join("deleted.txt"), "deleted\n").unwrap();
        let commit = commit_file(dir.path(), "same.txt", "same\n");
        run_git(dir.path(), &["mv", "moved.txt", "new name.txt"]);
        for path in ["link", "deleted.txt"] {
            fs::remove_file(dir.path().join(path)).unwrap();
        }
        std::os::unix::fs::symlink("same.txt", dir.path().join("link")).unwrap();
        run_git(dir.path(), &["add", "-A"]);
        let gitlink = format!("160000,{},vendor", "1".repeat(40));
        run_git(dir.path(), &["update-index", "--add", "--cacheinfo", &gitlink]);
        run_git(dir.path(), &["commit", "-q", "-m", "Change"]);
        let tip = run_git(dir.path(), &["rev-parse", "HEAD"]).parse().unwrap();
        let blob = run_git(dir.path(), &["rev-parse", "HEAD:new name.txt"]).parse().unwrap();

        let entry = |old_path: Option<&str>, now| ChangedEntry {
            old_path: old_path.map(|path| path.as_bytes().to_vec()),
            now,
        };
        let trees = repo.trees_of(&[commit.clone(), tip], LONG).unwrap();
        assert_eq!(
            repo.changes_since(&commit, &trees, LONG).unwrap(),
            [
                vec![],
                vec![
                    entry(Some("deleted.txt"), EntryKind::Deleted),
                    entry(Some("link"), EntryKind::Symlink),
                    entry(Some("moved.txt"), EntryKind::File(blob)),
                    entry(None, EntryKind::Submodule),
                ]
            ]
        );
        let missing: TreeId = "1".repeat(40).parse().unwrap();
        assert!(repo.changes_since(&commit, &[missing], LONG).is_err());
    }

    #[test]
    fn a_call_past_its_time_is_stopped() {
        let (dir, repo) = new_repo();
        commit_file(dir.path(), "a.txt", "1\n");

        let error = repo.worktree_heads(Duration::ZERO).unwrap_err();

        assert!(matches!(error, GitError::TimedOut { .. }), "{error:?}");
    }
}
