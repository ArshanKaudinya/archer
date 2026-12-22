//! Git notes of reviewed commits in `refs/notes/archer`, so that `git log --notes=archer`
//! shows each commit's review. `git log` prints a note to the terminal as it is, so every
//! piece of text from the model or the repository is escaped before it is written.

use std::fmt::Write as _;
use std::path::PathBuf;
use std::time::Duration;

use super::repository::{self, OpenError};
use crate::VERSION;
use crate::escape::for_display_truncated;
use crate::finding::{self, Finding, FindingError, Gate, State};
use crate::git::{CommitId, GitError};
use crate::queue::{self, Job, QueueError, Target};
use crate::store::Store;

/// How long one `git notes` may take before it is stopped and the engine goes on.
const TIME_LIMIT: Duration = Duration::from_secs(5);

/// A note longer than this lists fewer findings and counts the rest.
const MAX_NOTE_BYTES: usize = 16 * 1024;
/// Room kept for the line that counts the findings left out.
const MORE_LINE_BYTES: usize = 100;
const MAX_MODEL_CHARS: usize = 200;
const MAX_PATH_CHARS: usize = 200;
const MAX_TITLE_CHARS: usize = 200;
const MAX_BODY_CHARS: usize = 600;

/// Why the notes of a review were not all written. The review is stored all the same.
#[derive(Debug, thiserror::Error)]
pub(super) enum NoteError {
    /// Git failed, ran too long, or could not be found.
    #[error(transparent)]
    Git(#[from] GitError),
    /// The job's repository could not be opened.
    #[error(transparent)]
    Open(#[from] OpenError),
    /// The review's findings could not be read.
    #[error(transparent)]
    Finding(#[from] FindingError),
    /// The repository could not be looked up in the database.
    #[error(transparent)]
    Queue(#[from] QueueError),
    /// The job's worktree now belongs to another repository than the one reviewed.
    #[error(
        "{} is no longer a worktree of the repository Archer reviewed, so Archer wrote no note \
         there",
        worktree.display()
    )]
    NotTheReviewedRepository {
        /// The job's worktree.
        worktree: PathBuf,
    },
}

/// Writes the note of each commit `job` reviewed, `job` being done and its findings stored,
/// saying that `model` reviewed it. Uncommitted changes get no note. The first note that
/// cannot be written ends the writing.
pub(super) fn write(store: &Store, job: &Job, model: &str) -> Result<(), NoteError> {
    write_within(store, job, model, TIME_LIMIT)
}

fn write_within(
    store: &Store,
    job: &Job,
    model: &str,
    time_limit: Duration,
) -> Result<(), NoteError> {
    if matches!(job.target, Target::Snapshot(_)) {
        return Ok(());
    }
    let repo = repository::open(store, job)?;
    if queue::find_repo(store, repo.common_dir())? != Some(job.repo) {
        return Err(NoteError::NotTheReviewedRepository { worktree: job.worktree.clone() });
    }
    let findings = finding::of_job(store, job.id)?;
    let notes: Vec<(CommitId, String)> = match &job.target {
        Target::Snapshot(_) => Vec::new(),
        Target::Commit(commit) => {
            vec![(commit.clone(), note(model, None, &findings.iter().collect::<Vec<_>>()))]
        }
        Target::Range { base, head } => {
            let range = job.target.short();
            let mut notes = Vec::new();
            for commit in repo.commits_in_range(base, head)? {
                let paths = repo.changed_paths(&commit)?;
                let in_commit: Vec<&Finding> =
                    findings.iter().filter(|found| paths.contains(&found.path)).collect();
                notes.push((commit, note(model, Some(&range), &in_commit)));
            }
            notes
        }
    };
    for (commit, text) in notes {
        repo.set_archer_note(&commit, &text, time_limit)?;
    }
    Ok(())
}

/// The note of one commit: who reviewed it, the range it was reviewed in, if any, and each
/// of `findings` with its explanation, until the note is as long as it may be.
fn note(model: &str, range: Option<&str>, findings: &[&Finding]) -> String {
    let mut note = format!(
        "Reviewed by Archer {VERSION} with {}.\n",
        for_display_truncated(model, MAX_MODEL_CHARS)
    );
    if let Some(range) = range {
        let _ = writeln!(
            note,
            "Reviewed as part of the range {range}; these are its findings in this commit's files."
        );
    }
    if findings.is_empty() {
        note.push_str(match range {
            Some(_) => "No findings in this commit's files.\n",
            None => "No findings.\n",
        });
        return note;
    }
    for (shown, found) in findings.iter().enumerate() {
        let entry = entry(found);
        if note.len() + entry.len() + MORE_LINE_BYTES > MAX_NOTE_BYTES {
            let left = findings.len() - shown;
            let noun = if left == 1 { "finding" } else { "findings" };
            let _ = writeln!(note, "And {left} more {noun}, left out to keep this note short.");
            break;
        }
        note.push_str(&entry);
    }
    note
}

/// `#43 high payments/refund.py:88  Refund can exceed the captured amount (report only)`,
/// then the explanation, indented.
fn entry(found: &Finding) -> String {
    let mut entry = format!(
        "#{} {} {}:{}  {}",
        found.id,
        found.severity,
        for_display_truncated(&found.path, MAX_PATH_CHARS),
        found.line_start,
        for_display_truncated(&found.title, MAX_TITLE_CHARS)
    );
    let mut marks = Vec::new();
    if found.state != State::Open {
        marks.push(found.state.as_str());
    }
    if found.gate == Gate::Report {
        marks.push("report only");
    }
    if !marks.is_empty() {
        let _ = write!(entry, " ({})", marks.join(", "));
    }
    entry.push('\n');
    if !found.body.is_empty() {
        let _ = writeln!(entry, "    {}", for_display_truncated(&found.body, MAX_BODY_CHARS));
    }
    entry
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::{Path, PathBuf};
    use std::process::Command;

    use tempfile::TempDir;

    use super::*;
    use crate::finding::{Category, FindingId, Pass, Severity, fingerprint};
    use crate::git::Repo;
    use crate::queue::{Enqueued, JobId, NewJob, Priority, RepoId, Request};
    use crate::time::Timestamp;

    fn run_git(dir: &Path, args: &[&str]) -> String {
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
        String::from_utf8(output.stdout).unwrap().trim_end().to_owned()
    }

    fn commit_file(dir: &Path, contents: &str) -> CommitId {
        fs::write(dir.join("calc.py"), contents).unwrap();
        run_git(dir, &["add", "-A"]);
        run_git(dir, &["commit", "-q", "-m", "Change calc.py"]);
        run_git(dir, &["rev-parse", "HEAD"]).parse().unwrap()
    }

    #[test]
    fn a_worktree_made_into_another_repository_since_its_review_gets_no_note() {
        let dir = TempDir::new().unwrap();
        let main = dir.path().join("shop");
        fs::create_dir(&main).unwrap();
        run_git(&main, &["init", "-q", "-b", "main"]);
        commit_file(&main, "total = 1\n");
        let linked = dir.path().join("shop-feature");
        run_git(&main, &["worktree", "add", "-q", "-b", "feature", linked.to_str().unwrap()]);
        let reviewed = commit_file(&linked, "total = 2\n");
        let mut store = Store::open_in_memory().unwrap();
        let common_dir = Repo::discover(&linked).unwrap().common_dir().to_owned();
        let repo =
            queue::register_repo(&mut store, &common_dir, Timestamp::from_millis(0)).unwrap();
        let new_job = NewJob {
            repo,
            worktree: fs::canonicalize(&linked).unwrap(),
            target: Target::Commit(reviewed),
            priority: Priority::UserCommit,
            agent: None,
            session: None,
            transcript: None,
            requested: Request::Event,
        };
        let Enqueued::New(id) =
            queue::enqueue(&mut store, &new_job, Timestamp::from_millis(0)).unwrap()
        else {
            panic!("expected a new job");
        };
        let job = queue::get(&store, id).unwrap().unwrap();
        fs::remove_dir_all(&linked).unwrap();
        run_git(&main, &["worktree", "prune"]);
        fs::create_dir(&linked).unwrap();
        run_git(&linked, &["init", "-q", "-b", "main"]);
        commit_file(&linked, "unrelated = 1\n");

        let written = write_within(&store, &job, "m", Duration::from_secs(60));

        let Err(NoteError::NotTheReviewedRepository { worktree }) = written else {
            panic!("expected NotTheReviewedRepository, got {written:?}");
        };
        assert_eq!(worktree, job.worktree);
        for repository in [&linked, &main] {
            assert_eq!(run_git(repository, &["for-each-ref", "refs/notes/"]), "");
        }
    }

    fn finding(id: i64, title: &str, body: &str) -> Finding {
        Finding {
            id: FindingId(id),
            fingerprint: fingerprint("calc.py", "return sum(items) - 1"),
            worktree: PathBuf::from("/src/shop"),
            commit: None,
            path: "calc.py".to_owned(),
            line_start: 2,
            line_end: 2,
            pass: Pass::Correctness,
            category: Category::Logic,
            severity: Severity::High,
            confidence: 0.9,
            state: State::Open,
            snoozed_until: None,
            gate: Gate::Deliver,
            dictated: false,
            title: title.to_owned(),
            body: body.to_owned(),
            evidence: "return sum(items) - 1".to_owned(),
            model: "qwen2.5-coder:14b".to_owned(),
            created_at: Timestamp::from_millis(0),
            repo: RepoId(1),
            job: JobId(1),
            prompt_version: 1,
            updated_at: Timestamp::from_millis(0),
        }
    }

    #[test]
    fn a_finding_is_one_line_and_its_explanation_indented_below() {
        let found = finding(43, "The total leaves out the last item", "Subtracting one is wrong.");

        let note = note("qwen2.5-coder:14b", None, &[&found]);

        assert_eq!(
            note,
            format!(
                "Reviewed by Archer {VERSION} with qwen2.5-coder:14b.\n\
                 #43 high calc.py:2  The total leaves out the last item\n    \
                 Subtracting one is wrong.\n"
            )
        );
    }

    #[test]
    fn delivered_and_report_only_findings_are_marked() {
        let delivered = Finding { state: State::Delivered, ..finding(1, "Sent", "") };
        let report_only = Finding { gate: Gate::Report, ..finding(2, "Listed", "") };
        let both = Finding { state: State::Snoozed, gate: Gate::Report, ..finding(3, "Both", "") };

        let note = note("m", None, &[&delivered, &report_only, &both]);

        let lines: Vec<&str> = note.lines().skip(1).collect();
        assert_eq!(
            lines,
            [
                "#1 high calc.py:2  Sent (delivered)",
                "#2 high calc.py:2  Listed (report only)",
                "#3 high calc.py:2  Both (snoozed, report only)",
            ]
        );
    }

    #[test]
    fn a_note_past_its_cap_counts_the_findings_it_leaves_out() {
        let body = "x".repeat(MAX_BODY_CHARS);
        let findings: Vec<Finding> = (1..=40).map(|id| finding(id, "Title", &body)).collect();
        let all: Vec<&Finding> = findings.iter().collect();

        let note = note("m", None, &all);

        assert!(note.len() <= MAX_NOTE_BYTES, "{}", note.len());
        let shown = note.lines().filter(|line| line.starts_with('#')).count();
        assert!(shown > 0, "{note}");
        assert_eq!(
            note.lines().last().unwrap(),
            format!("And {} more findings, left out to keep this note short.", 40 - shown)
        );
    }
}
