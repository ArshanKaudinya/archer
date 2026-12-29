//! What a merge commit changed itself: where it differs from every one of its parents, as
//! resolving a conflict or editing the merge does. The rest came from a parent, whose own
//! commits are reviewed on their own.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::ops::Range;

use crate::diff::{self, FileDiff, Hunk, LineKind};
use crate::git::{
    Attributes, CommitId, Content, DiffPath, DiffSpec, Diffed, GitError, Renames, Repo,
};

use super::assemble::ContextError;

/// The most bytes of pathspecs given to one git command, well under the 1 MiB that macOS lets
/// the arguments and the environment of a program take together.
const MAX_PATHSPEC_BYTES: usize = 256 * 1024;

/// The most parents a merge is compared with. Each costs two diffs of whole trees, and no
/// hand-made merge has so many.
pub(super) const MAX_PARENTS: usize = 16;

/// The most unchanged lines between two conflicts that git shows as one, for whoever resolves
/// the merge to rewrite whole.
const MAX_LINES_WITHIN_CONFLICT: u32 = 3;

/// The parents after the first of the merge commit `spec` names; none for another change.
pub(super) fn later_parents(repo: &Repo, spec: &DiffSpec) -> Result<Vec<CommitId>, GitError> {
    let DiffSpec::Commit(commit) = spec else { return Ok(Vec::new()) };
    Ok(repo.commit_info(commit)?.parents.into_iter().skip(1).collect())
}

/// What a merge commit changed itself, whose change is first read against its first parent, as
/// any commit's is.
pub(super) struct Merge<'a> {
    repo: &'a Repo,
    renames: Renames,
    /// The files it changed itself, against its first parent.
    pub(super) own_files: Vec<DiffPath>,
    later_parents: Vec<LaterParent>,
}

/// What a merge changed against a parent after its first.
struct LaterParent {
    spec: DiffSpec,
    /// The files that differ from it.
    listed: Vec<DiffPath>,
}

impl<'a> Merge<'a> {
    /// The merge `diffed` names, of `later_parents` after its first, from which the files
    /// `listed` differ, compared with every parent showing renames alike. No parent is read once no file differs from all those before it.
    pub(super) fn read(
        repo: &'a Repo,
        diffed: Diffed<'_>,
        later_parents: Vec<CommitId>,
        listed: Vec<DiffPath>,
    ) -> Result<Merge<'a>, GitError> {
        let Diffed { spec, renames } = diffed;
        let mut merge = Merge { repo, renames, own_files: listed, later_parents: Vec::new() };
        let DiffSpec::Commit(commit) = spec else { return Ok(merge) };
        for parent in later_parents {
            if merge.own_files.is_empty() {
                break;
            }
            let spec = DiffSpec::Merge { parent, merge: commit.clone() };
            let listed = repo.diff_paths(Diffed { spec: &spec, renames })?;
            let own_files = std::mem::take(&mut merge.own_files);
            merge.own_files = differing_too(own_files, &listed);
            merge.later_parents.push(LaterParent { spec, listed });
        }
        Ok(merge)
    }

    /// Keeps of `files`, read against the first parent, the merge's own, and of their
    /// hunks those with a change where the merge differs from every other parent too. A file
    /// git shows as binary, or does not print within `limit` bytes, against another parent is
    /// taken to differ from that parent everywhere.
    pub(super) fn keep_own_hunks(
        &self,
        files: &mut Vec<FileDiff>,
        attributes: &Attributes,
        limit: usize,
    ) -> Result<(), ContextError> {
        let own_paths: HashSet<&str> = self.own_files.iter().map(DiffPath::path).collect();
        let mut changes_by_parent = Vec::with_capacity(self.later_parents.len());
        for LaterParent { spec, listed } in &self.later_parents {
            let of_own_file = |file: &&DiffPath| {
                [&file.old_path, &file.new_path]
                    .into_iter()
                    .flatten()
                    .any(|path| own_paths.contains(path.as_str()))
            };
            let pathspecs = pathspecs(listed.iter().filter(of_own_file));
            let diffed = Diffed { spec, renames: self.renames };
            let read = self.repo.diff(diffed, attributes, &pathspecs, Content::AsGitSays, limit)?;
            let changes: HashMap<String, Vec<Range<u32>>> = diff::parse(&read.text)?
                .into_iter()
                .filter(|file| !file.binary)
                .map(|file| (file.path().to_owned(), file.hunks.iter().flat_map(changes).collect()))
                .collect();
            changes_by_parent.push(changes);
        }
        files.retain_mut(|file| {
            if !own_paths.contains(file.path()) {
                return false;
            }
            let others: Vec<&Vec<Range<u32>>> =
                changes_by_parent.iter().filter_map(|changes| changes.get(file.path())).collect();
            file.hunks.retain(|hunk| {
                changes(hunk).iter().any(|own| others.iter().all(|other| is_near_any(own, other)))
            });
            file.binary || !file.hunks.is_empty()
        });
        Ok(())
    }
}

/// The files of `own_files` that differ too from the parent whose `listed` files these are.
/// Git may pair a file the merge deleted with a similar one only this parent holds, as a
/// rename: only the deletion is then the merge's own.
fn differing_too(own_files: Vec<DiffPath>, listed: &[DiffPath]) -> Vec<DiffPath> {
    let differing: HashSet<&String> =
        listed.iter().flat_map(|file| [&file.old_path, &file.new_path]).flatten().collect();
    let differs = |path: &Option<String>| path.as_ref().is_some_and(|p| differing.contains(p));
    own_files
        .into_iter()
        .filter_map(|file| {
            if differs(&file.new_path) {
                Some(file)
            } else {
                differs(&file.old_path).then_some(DiffPath { new_path: None, ..file })
            }
        })
        .collect()
}

/// Pathspecs that match exactly the paths of `files`, before and after the change, so that
/// git still finds the renames among them, or none, which match every file, when they take
/// more than [`MAX_PATHSPEC_BYTES`].
pub(super) fn pathspecs<'f>(files: impl IntoIterator<Item = &'f DiffPath>) -> Vec<String> {
    let paths: BTreeSet<&String> =
        files.into_iter().flat_map(|file| [&file.old_path, &file.new_path]).flatten().collect();
    let pathspecs: Vec<String> =
        paths.into_iter().map(|path| format!(":(top,literal){path}")).collect();
    if pathspecs.iter().map(String::len).sum::<usize>() > MAX_PATHSPEC_BYTES {
        return Vec::new();
    }
    pathspecs
}

/// The new-side lines each run of added and removed lines of `hunk` takes, in order: none,
/// at the line after it, for a run that only removes.
fn changes(hunk: &Hunk) -> Vec<Range<u32>> {
    let (_, mut next) = hunk.first_lines();
    let mut runs: Vec<Range<u32>> = Vec::new();
    let mut in_run = false;
    for line in &hunk.lines {
        let is_change = line.kind != LineKind::Context;
        if is_change && !in_run {
            runs.push(next..next);
        }
        in_run = is_change;
        if line.kind != LineKind::Removed {
            next += 1;
        }
        if let Some(run) = runs.last_mut().filter(|_| is_change) {
            run.end = next;
        }
    }
    runs
}

/// Whether `change` overlaps one of `others`, which are in order, or is so near it that git
/// may have shown both in one conflict. The two sides of a merge without conflicts can also be
/// that near, and are then taken for the merge's own.
fn is_near_any(change: &Range<u32>, others: &[Range<u32>]) -> bool {
    let reaches = |end: u32, start: u32| end.saturating_add(MAX_LINES_WITHIN_CONFLICT) >= start;
    let first_not_before = others.partition_point(|other| !reaches(other.end, change.start));
    others.get(first_not_before).is_some_and(|other| reaches(change.end, other.start))
}

#[cfg(test)]
mod tests {
    use std::path::Path;
    use std::process::Command;

    use tempfile::TempDir;

    use super::MAX_PARENTS;
    use crate::context::{ChangedFiles, changed_files};
    use crate::diff::{FileDiff, LineKind};
    use crate::git::{CommitId, Repo};
    use crate::queue::Target;

    /// Runs git and returns what it printed and whether it succeeded, which a merge that
    /// conflicts does not.
    fn try_git(dir: &Path, args: &[&str]) -> (String, bool) {
        let output = Command::new("git")
            .args(args)
            .current_dir(dir)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_AUTHOR_NAME", "Ada")
            .env("GIT_AUTHOR_EMAIL", "ada@example.com")
            .env("GIT_COMMITTER_NAME", "Ada")
            .env("GIT_COMMITTER_EMAIL", "ada@example.com")
            .output()
            .unwrap();
        (String::from_utf8(output.stdout).unwrap().trim_end().to_owned(), output.status.success())
    }

    fn git(dir: &Path, args: &[&str]) -> String {
        let (stdout, succeeded) = try_git(dir, args);
        assert!(succeeded, "git {args:?}: {stdout}");
        stdout
    }

    fn write(dir: &Path, files: &[(&str, &str)]) {
        for (path, contents) in files {
            std::fs::write(dir.join(path), contents).unwrap();
        }
    }

    fn commit(dir: &Path, files: &[(&str, &str)], message: &str) -> CommitId {
        write(dir, files);
        git(dir, &["add", "-A"]);
        git(dir, &["commit", "-q", "--allow-empty", "-m", message]);
        git(dir, &["rev-parse", "HEAD"]).parse().unwrap()
    }

    /// A repository whose branches each start at a commit of `base` and commit their files,
    /// with the first branch checked out.
    fn branches(base: &[(&str, &str)], branches: &[(&str, &[(&str, &str)])]) -> TempDir {
        let dir = TempDir::new().unwrap();
        git(dir.path(), &["init", "-q", "-b", "base"]);
        commit(dir.path(), base, "Start");
        for (name, files) in branches {
            git(dir.path(), &["checkout", "-q", "-b", name, "base"]);
            commit(dir.path(), files, name);
        }
        git(dir.path(), &["checkout", "-q", branches[0].0]);
        dir
    }

    /// Merges `merged` into the branch checked out, which must conflict exactly when
    /// `conflicts`, then writes `resolution` and commits.
    fn merge(
        dir: &Path,
        merged: &[&str],
        conflicts: bool,
        resolution: &[(&str, &str)],
    ) -> CommitId {
        let (stdout, clean) =
            try_git(dir, &[&["merge", "-q", "--no-ff", "--no-commit"], merged].concat());
        assert_eq!(clean, !conflicts, "{stdout}");
        commit(dir, resolution, "Merge")
    }

    fn changed(dir: &Path, merge: CommitId) -> ChangedFiles {
        changed_files(&Repo::discover(dir).unwrap(), &Target::Commit(merge)).unwrap()
    }

    fn reviewed(changed: &ChangedFiles) -> Vec<&str> {
        changed.reviewed.iter().map(FileDiff::path).collect()
    }

    fn skipped(changed: &ChangedFiles) -> Vec<(&str, &str)> {
        changed.skipped.iter().map(|file| (file.path.as_str(), file.reason.name())).collect()
    }

    fn changed_lines(file: &FileDiff) -> Vec<(LineKind, &str)> {
        file.hunks
            .iter()
            .flat_map(|hunk| &hunk.lines)
            .filter(|line| line.kind != LineKind::Context)
            .map(|line| (line.kind, line.text.as_str()))
            .collect()
    }

    /// Three functions far enough apart to be a hunk each, returning `values`.
    fn functions(values: [&str; 3]) -> String {
        let [first, second, third] = values;
        let padding = "    step()\n".repeat(8);
        format!(
            "def first():\n{padding}    return {first}\n\n\n\
             def second():\n{padding}    return {second}\n\n\n\
             def third():\n{padding}    return {third}\n"
        )
    }

    #[test]
    fn a_resolved_merge_is_only_the_functions_its_resolution_changed() {
        let ours = functions(["ours", "2", "3"]);
        let theirs = functions(["theirs", "2", "theirs"]);
        let mut merged_files: Vec<(String, String)> =
            (0..30).map(|n| (format!("main_{n}.py"), format!("x = {n}\n"))).collect();
        merged_files.push(("calc.py".to_owned(), theirs));
        let merged_files: Vec<(&str, &str)> =
            merged_files.iter().map(|(path, text)| (path.as_str(), text.as_str())).collect();
        let dir = branches(
            &[("calc.py", &functions(["1", "2", "3"]))],
            &[("topic", &[("calc.py", &ours), ("topic.py", "x = 1\n")]), ("main", &merged_files)],
        );
        let resolved = functions(["ours + theirs", "2", "theirs"]);

        let merge = merge(dir.path(), &["main"], true, &[("calc.py", &resolved)]);
        let changed = changed(dir.path(), merge);

        assert_eq!((reviewed(&changed), skipped(&changed)), (vec!["calc.py"], vec![]));
        assert_eq!(
            changed_lines(&changed.reviewed[0]),
            [(LineKind::Removed, "    return ours"), (LineKind::Added, "    return ours + theirs")]
        );
    }

    #[test]
    fn a_resolution_that_keeps_the_lines_of_both_sides_is_reviewed() {
        let dir = branches(
            &[("list.py", "A = 1\nZ = 1\n")],
            &[
                ("topic", &[("list.py", "A = 1\nOURS = 1\nZ = 1\n")]),
                ("main", &[("list.py", "A = 1\nTHEIRS = 1\nZ = 1\n")]),
            ],
        );

        let both = "A = 1\nOURS = 1\nTHEIRS = 1\nZ = 1\n";
        let merge = merge(dir.path(), &["main"], true, &[("list.py", both)]);
        let changed = changed(dir.path(), merge);

        assert_eq!(changed_lines(&changed.reviewed[0]), [(LineKind::Added, "THEIRS = 1")]);
    }

    #[test]
    fn a_resolution_that_mixes_the_sides_of_one_conflict_is_reviewed() {
        let body = |check: &str, returned: &str| {
            format!(
                "def fee(o):\n    {check}(o)\n    log(o)\n    t = o.total\n    audit(o)\n    return {returned}\n"
            )
        };
        let dir = branches(
            &[("fee.py", "def fee(o):\n    pass\n")],
            &[
                ("topic", &[("fee.py", &body("check", "t"))]),
                ("main", &[("fee.py", &body("check_all", "t * 2"))]),
            ],
        );

        let merge = merge(dir.path(), &["main"], true, &[("fee.py", &body("check", "t * 2"))]);
        let changed = changed(dir.path(), merge);

        assert_eq!(
            changed_lines(&changed.reviewed[0]),
            [(LineKind::Removed, "    return t"), (LineKind::Added, "    return t * 2")]
        );
    }

    #[test]
    fn a_file_the_merge_deletes_is_reviewed_though_a_branch_added_a_copy_of_it() {
        let text = functions(["1", "2", "3"]);
        let dir = branches(
            &[("calc.py", &text)],
            &[("topic", &[("topic.py", "x = 1\n")]), ("main", &[("copy.py", &text)])],
        );

        for (ours, theirs) in [("topic", "main"), ("main", "topic")] {
            git(dir.path(), &["checkout", "-q", "--detach", ours]);
            git(dir.path(), &["merge", "-q", "--no-ff", "--no-commit", theirs]);
            std::fs::remove_file(dir.path().join("calc.py")).unwrap();
            let merge = commit(dir.path(), &[], "Merge");
            let changed = changed(dir.path(), merge);

            let deleted: Vec<_> = changed.reviewed.iter().map(|f| f.new_path.clone()).collect();
            assert_eq!((reviewed(&changed), deleted), (vec!["calc.py"], vec![None]), "{ours}");
        }
    }

    #[test]
    fn a_merge_of_too_many_parents_says_it_was_not_compared() {
        let dir = branches(&[("calc.py", "x = 1\n")], &[("topic", &[("calc.py", "x = 2\n")])]);
        let tree = git(dir.path(), &["rev-parse", "base^{tree}"]);
        let mut args =
            vec!["commit-tree".to_owned(), tree.clone(), "-m".to_owned(), "M".to_owned()];
        for n in 0..=MAX_PARENTS {
            let message = n.to_string();
            let parent = git(dir.path(), &["commit-tree", &tree, "-p", "topic", "-m", &message]);
            args.extend(["-p".to_owned(), parent]);
        }
        let args: Vec<&str> = args.iter().map(String::as_str).collect();

        let changed = changed(dir.path(), git(dir.path(), &args).parse().unwrap());

        assert_eq!(reviewed(&changed), Vec::<&str>::new());
        assert_eq!(
            changed.unavailable.unwrap().detail,
            "a merge of 17 parents was not reviewed: Archer compares a merge with at most 16"
        );
    }

    #[test]
    fn a_merge_whose_lines_all_come_from_a_parent_changes_nothing() {
        let base = functions(["1", "2", "3"]);
        let ours = functions(["ours", "2", "3"]);
        let theirs = functions(["1", "2", "theirs"]);
        let clean = branches(
            &[("calc.py", &base)],
            &[("topic", &[("calc.py", &ours)]), ("main", &[("calc.py", &theirs), ("b.py", "")])],
        );
        let took_a_side = branches(
            &[("calc.py", "x = 1\n")],
            &[("topic", &[("calc.py", "x = 2\n")]), ("main", &[("calc.py", "x = 3\n")])],
        );

        let clean_merge = merge(clean.path(), &["main"], false, &[]);
        let sided_merge = merge(took_a_side.path(), &["main"], true, &[("calc.py", "x = 3\n")]);

        for changed in
            [changed(clean.path(), clean_merge), changed(took_a_side.path(), sided_merge)]
        {
            assert_eq!((reviewed(&changed), skipped(&changed)), (vec![], vec![]));
        }
    }

    #[test]
    fn an_edit_neither_side_made_is_reviewed_even_when_the_merge_is_clean() {
        let base = functions(["1", "2", "3"]);
        let dir = branches(
            &[("calc.py", &base), ("gone.py", "y = 1\n"), ("emptied.py", "z = 1\n")],
            &[("topic", &[("topic.py", "x = 1\n")]), ("main", &[("main.py", "x = 1\n")])],
        );

        let without_a_line = base.replacen("    step()\n", "", 1);
        git(dir.path(), &["merge", "-q", "--no-commit", "main"]);
        std::fs::remove_file(dir.path().join("gone.py")).unwrap();
        let merge = commit(
            dir.path(),
            &[("calc.py", &without_a_line), ("emptied.py", ""), ("new.py", "x = 2\n")],
            "Merge",
        );
        let changed = changed(dir.path(), merge);

        assert_eq!(reviewed(&changed), ["calc.py", "emptied.py", "gone.py", "new.py"]);
        assert_eq!(changed_lines(&changed.reviewed[0]), [(LineKind::Removed, "    step()")]);
    }

    #[test]
    fn an_octopus_merge_is_only_what_differs_from_every_parent() {
        let base = "a = 1\n\n\n\n\nb = 1\n\n\n\n\nc = 1\n";
        let dir = branches(
            &[("calc.py", base)],
            &[
                ("topic", &[("topic.py", "x = 1\n")]),
                ("one", &[("calc.py", "a = 2\n\n\n\n\nb = 1\n\n\n\n\nc = 1\n")]),
                ("two", &[("calc.py", "a = 1\n\n\n\n\nb = 1\n\n\n\n\nc = 2\n")]),
            ],
        );
        let edited = "a = 2\n\n\n\n\nb = 9\n\n\n\n\nc = 2\n";

        let clean = merge(dir.path(), &["one", "two"], false, &[]);
        git(dir.path(), &["checkout", "-q", "-B", "topic", "HEAD^1"]);
        let own = merge(dir.path(), &["one", "two"], false, &[("calc.py", edited)]);

        assert_eq!(reviewed(&changed(dir.path(), clean)), Vec::<&str>::new());
        assert_eq!(reviewed(&changed(dir.path(), own)), ["calc.py"]);
    }

    #[test]
    fn a_conflict_in_a_file_one_side_renamed_is_reviewed_against_its_old_path() {
        let base = functions(["1", "2", "3"]);
        let dir = branches(
            &[("calc.py", &base)],
            &[("topic", &[("calc.py", &functions(["ours", "2", "3"]))]), ("main", &[])],
        );
        git(dir.path(), &["checkout", "-q", "main"]);
        git(dir.path(), &["mv", "calc.py", "sums [1].py"]);
        commit(dir.path(), &[("sums [1].py", &functions(["theirs", "2", "3"]))], "Rename");
        git(dir.path(), &["checkout", "-q", "topic"]);

        let resolved = functions(["both", "2", "3"]);
        let merge = merge(dir.path(), &["main"], true, &[("sums [1].py", &resolved)]);
        let changed = changed(dir.path(), merge);

        assert_eq!(reviewed(&changed), ["sums [1].py"]);
        assert_eq!(changed.reviewed[0].old_path.as_deref(), Some("calc.py"));
        assert_eq!(
            changed_lines(&changed.reviewed[0]),
            [(LineKind::Removed, "    return ours"), (LineKind::Added, "    return both")]
        );
    }

    #[test]
    fn a_clean_merge_into_a_file_our_side_renamed_changes_nothing() {
        let dir = branches(
            &[("calc.py", &functions(["1", "2", "3"]))],
            &[("topic", &[]), ("main", &[("calc.py", &functions(["1", "2", "theirs"]))])],
        );
        git(dir.path(), &["mv", "calc.py", "sums.py"]);
        commit(dir.path(), &[("sums.py", &functions(["ours", "2", "3"]))], "Rename");

        let merge = merge(dir.path(), &["main"], false, &[]);

        assert_eq!(reviewed(&changed(dir.path(), merge)), Vec::<&str>::new());
    }

    #[test]
    fn a_merge_names_only_the_files_it_resolved_as_left_out() {
        let dir = branches(
            &[("Cargo.lock", "1\n"), ("logo.png", "\0base")],
            &[
                ("topic", &[("Cargo.lock", "2\n"), ("logo.png", "\0ours")]),
                (
                    "main",
                    &[
                        ("Cargo.lock", "3\n"),
                        ("logo.png", "\0theirs"),
                        ("yarn.lock", "1\n"),
                        ("icon.png", "\0icon"),
                    ],
                ),
            ],
        );

        let resolution = [("Cargo.lock", "4\n"), ("logo.png", "\0both")];
        let merge = merge(dir.path(), &["main"], true, &resolution);
        let changed = changed(dir.path(), merge);

        assert_eq!(reviewed(&changed), Vec::<&str>::new());
        assert_eq!(skipped(&changed), [("Cargo.lock", "lockfile"), ("logo.png", "binary")]);
    }

    #[test]
    fn a_resolved_archerignore_and_gitattributes_are_shown_and_a_merged_one_is_not() {
        let dir = branches(
            &[(".archerignore", "a\n"), ("calc.py", "x = 1\n")],
            &[
                ("topic", &[(".archerignore", "ours\n"), ("calc.py", "x = 2\n")]),
                (
                    "main",
                    &[
                        (".archerignore", "theirs\n*.py\n"),
                        (".gitattributes", "*.py binary\n"),
                        ("calc.py", "x = 3\n"),
                    ],
                ),
            ],
        );

        let resolution = [(".archerignore", "both\n*.py\n"), ("calc.py", "x = 4\n")];
        let merge = merge(dir.path(), &["main"], true, &resolution);
        let changed = changed(dir.path(), merge);

        assert_eq!(reviewed(&changed), [".archerignore", "calc.py"]);
        assert_eq!(skipped(&changed), []);
    }
    #[test]
    fn a_merge_of_more_files_than_git_takes_as_arguments_still_finds_its_own_changes() {
        let names: Vec<String> = (0..1500).map(|n| format!("{}_{n}.py", "m".repeat(200))).collect();
        let written = |text: &'static str| -> Vec<(&str, &str)> {
            names.iter().map(|name| (name.as_str(), text)).collect()
        };
        let base = written("a = 1\n\n\n\n\nb = 1\n");
        let ours = written("a = 2\n\n\n\n\nb = 1\n");
        let theirs = written("a = 1\n\n\n\n\nb = 2\n");
        let dir = branches(&base, &[("topic", &ours), ("main", &theirs)]);

        let resolution = [(names[7].as_str(), "a = 2\n\n\n\n\nb = 9\n")];
        let merge = merge(dir.path(), &["main"], false, &resolution);

        assert_eq!(reviewed(&changed(dir.path(), merge)), [names[7].as_str()]);
    }
}
