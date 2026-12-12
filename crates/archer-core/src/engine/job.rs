//! Running one claimed job: diff, review, store, and record the outcome in the queue.

use std::cell::OnceCell;
use std::error::Error;

use rusqlite::ErrorCode;

use crate::context::token_ratio::{self, Measurement};
use crate::diff::{self, DiffError, FileDiff, SkipReason};
use crate::escape;
use crate::finding::{self, FindingError, Origin, Stored};
use crate::git::{Blob, BlobError, DiffSpec, GitError, Repo};
use crate::glob::GlobList;
use crate::model::{Backend, ModelError};
use crate::queue::{self, Job, JobId, QueueError, Target};
use crate::review::{self, Budget, ReviewError, Subject};
use crate::store::{Store, StoreError};
use crate::time::Timestamp;

const ARCHERIGNORE: &str = ".archerignore";
const MAX_ARCHERIGNORE_BYTES: u64 = 64 * 1024;

/// What running one job did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Ran {
    /// The job that ran.
    pub job: JobId,
    /// The outcome recorded in the queue.
    pub outcome: Outcome,
    /// What the review found and stored; present only when the outcome is [`Outcome::Done`].
    pub review: Option<ReviewSummary>,
    /// The job is to be retried because the model server could not be reached.
    pub model_unreachable: bool,
}

/// The outcome of a job, as recorded in the queue.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case", tag = "state", content = "retry_at")]
pub enum Outcome {
    /// Reviewed, and every finding stored.
    Done,
    /// Failed in a way that may pass; queued again for this time.
    #[serde(rename = "retry")]
    RetryAt(Timestamp),
    /// Failed in a way a retry would repeat.
    Failed,
}

/// What a completed review covered, cost and stored.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize)]
pub struct ReviewSummary {
    /// Changed files that were reviewed.
    pub files: usize,
    /// Changed files left out as lockfiles, vendored, binary or generated, or because
    /// `.archerignore` matched them.
    pub skipped: usize,
    /// Model calls made, including retries.
    pub calls: u32,
    /// Findings stored as new.
    pub inserted: usize,
    /// Findings that were already stored and moved to this review.
    pub updated: usize,
    /// Findings not stored because they were rejected before.
    pub suppressed: usize,
    /// Findings and code the review left out.
    pub dropped: usize,
    /// Why the reviewed tree's `.archerignore` could not be used, so that it ignored nothing.
    pub archerignore_problem: Option<String>,
}

/// The queue could not record a job's outcome. It carries the outcome, so recording can be
/// tried again without reviewing again.
#[derive(Debug, thiserror::Error)]
#[error(
    "could not record the outcome of job {job}, which stays running until the engine restarts: \
     {source}"
)]
pub struct JobError {
    pub(super) job: JobId,
    pub(super) conclusion: Box<Conclusion>,
    #[source]
    pub(super) source: QueueError,
}

/// What running a job concluded, before the queue records it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Conclusion {
    Reviewed(ReviewSummary),
    MayPass { error: String, model_unreachable: bool },
    WillRepeat { error: String },
}

/// Reviews what `job` targets, stores the findings and records exactly one outcome for it
/// in the queue. `clock` is read once, after the model has answered, so a long review
/// records the time it finished.
///
/// # Errors
///
/// [`JobError`] only if the queue cannot record the outcome. Every other failure is
/// recorded as the job's outcome.
pub(crate) fn run(
    store: &mut Store,
    backend: &dyn Backend,
    budget: &Budget,
    job: &Job,
    clock: &dyn Fn() -> Timestamp,
) -> Result<Ran, JobError> {
    let finished_at = OnceCell::new();
    let now = || *finished_at.get_or_init(clock);
    let conclusion = match review_and_store(store, backend, budget, job, &now) {
        Ok(summary) => Conclusion::Reviewed(summary),
        Err(failure) => {
            let error = one_line(&failure);
            match kind(&failure) {
                Kind::Transient => {
                    Conclusion::MayPass { error, model_unreachable: is_unreachable(&failure) }
                }
                Kind::Permanent => Conclusion::WillRepeat { error },
            }
        }
    };
    record(store, job.id, conclusion, now())
}

/// Records `conclusion` as the outcome of the running job `job`.
///
/// # Errors
///
/// [`JobError`], carrying `conclusion` back, if the queue cannot record it.
pub(super) fn record(
    store: &mut Store,
    job: JobId,
    conclusion: Conclusion,
    now: Timestamp,
) -> Result<Ran, JobError> {
    let recorded = match &conclusion {
        Conclusion::Reviewed(_) => queue::complete(store, job, now).map(|()| Outcome::Done),
        Conclusion::MayPass { error, .. } => {
            queue::retry_later(store, job, error, now).map(Outcome::RetryAt)
        }
        Conclusion::WillRepeat { error } => {
            queue::fail(store, job, error, now).map(|()| Outcome::Failed)
        }
    };
    match recorded {
        Ok(outcome) => {
            let model_unreachable =
                matches!(conclusion, Conclusion::MayPass { model_unreachable: true, .. });
            let review = match conclusion {
                Conclusion::Reviewed(summary) => Some(summary),
                Conclusion::MayPass { .. } | Conclusion::WillRepeat { .. } => None,
            };
            Ok(Ran { job, outcome, review, model_unreachable })
        }
        Err(source) => Err(JobError { job, conclusion: Box::new(conclusion), source }),
    }
}

fn review_and_store(
    store: &mut Store,
    backend: &dyn Backend,
    budget: &Budget,
    job: &Job,
    now: &dyn Fn() -> Timestamp,
) -> Result<ReviewSummary, Failure> {
    let repo = Repo::discover(&job.worktree)?;
    let (spec, intent, commit, reviewed_tree) = match &job.target {
        Target::Commit(id) => {
            let info = repo.commit_info(id)?;
            let intent = format!("{}\n\n{}", info.subject, info.body);
            (DiffSpec::Commit(id.clone()), Some(intent), Some(id.clone()), id.as_str())
        }
        Target::Range { base, head } => {
            let mut intent = String::from("Commits in this range:");
            for id in repo.commits_in_range(base, head)? {
                // The review cuts the intent at this length, so further subjects are unused.
                if intent.len() > review::MAX_INTENT_BYTES {
                    break;
                }
                intent.push('\n');
                intent.push_str(&repo.commit_info(&id)?.subject);
            }
            let spec = DiffSpec::Range { base: base.clone(), head: head.clone() };
            (spec, Some(intent), Some(head.clone()), head.as_str())
        }
        Target::Snapshot(snapshot) => {
            (DiffSpec::Snapshot(snapshot.clone()), None, None, snapshot.tree.as_str())
        }
    };

    let mut files = diff::parse(&repo.diff(&spec)?)?;
    let paths: Vec<&str> = files.iter().map(FileDiff::path).collect();
    let generated = repo.generated_paths(reviewed_tree, &paths)?;
    let (ignored, archerignore_problem) = match read_archerignore(&repo, reviewed_tree)? {
        Ok(ignored) => (ignored, None),
        Err(problem) => (GlobList::default(), Some(problem)),
    };
    let changed = files.len();
    files.retain(|file| skip_reason(file, |path| generated.contains(path), &ignored).is_none());
    let mut summary = ReviewSummary {
        files: files.len(),
        skipped: changed - files.len(),
        archerignore_problem,
        ..ReviewSummary::default()
    };
    if files.is_empty() {
        return Ok(summary);
    }

    let review =
        review::review(backend, &Subject { files: &files, intent: intent.as_deref() }, budget)?;
    summary.calls = review.calls;
    summary.dropped = review.dropped.len();
    let now = now();
    if let Some(measurement) = Measurement::new(review.prompt_bytes, review.prompt_tokens) {
        // A lost measurement barely moves an average over a million tokens, while failing the
        // job for it would review the change again.
        let _ = token_ratio::record(store, backend.model_id(), measurement, now);
    }
    let origin = Origin {
        job: job.id,
        commit,
        model: backend.model_id().to_owned(),
        prompt_version: review::PROMPT_VERSION,
    };
    for found in &review.findings {
        match finding::store(store, &origin, found, now)? {
            Stored::Inserted(_) => summary.inserted += 1,
            Stored::Updated(_) => summary.updated += 1,
            Stored::Suppressed(_) => summary.suppressed += 1,
        }
    }
    Ok(summary)
}

/// The patterns in the `.archerignore` at the root of `tree`, none when there is no such
/// file, or why it cannot be used. It is read from `tree` rather than the worktree, so a
/// commit is reviewed by its own rules.
pub(crate) fn read_archerignore(
    repo: &Repo,
    tree: &str,
) -> Result<Result<GlobList, String>, GitError> {
    let Some(oid) = repo.blob_at(tree, ARCHERIGNORE)? else {
        return Ok(Ok(GlobList::default()));
    };
    let text = match repo.blobs()?.read(&oid, MAX_ARCHERIGNORE_BYTES) {
        Ok(Blob::Content(bytes)) => String::from_utf8(bytes)
            .map_err(|_| "it is not UTF-8 text; save it as UTF-8".to_owned()),
        Ok(Blob::TooLarge { size }) => Err(format!(
            "it is {size} bytes, over the {MAX_ARCHERIGNORE_BYTES}-byte limit; shorten it"
        )),
        Err(BlobError::NotFound { .. }) => {
            Err("its content is missing from the repository; fetch it".to_owned())
        }
        Err(BlobError::Git(error)) => return Err(error),
    };
    Ok(text
        .and_then(|text| GlobList::parse(&text).map_err(|error| error.to_string()))
        .map_err(|reason| format!("`{ARCHERIGNORE}` ignores nothing, because {reason}")))
}

/// Why `file` is left out of review, or `None` if it is reviewed. A rename is ignored only
/// when its new path matches `ignored`, and a deletion when its old path does.
pub(crate) fn skip_reason(
    file: &FileDiff,
    is_generated: impl Fn(&str) -> bool,
    ignored: &GlobList,
) -> Option<SkipReason> {
    diff::skip_reason(file, is_generated)
        .or_else(|| ignored.matches(file.path()).then_some(SkipReason::Ignored))
}

/// Why a job did not complete. Each failure is recorded in the queue as its outcome.
#[derive(Debug, thiserror::Error)]
enum Failure {
    #[error(transparent)]
    Git(#[from] GitError),
    #[error(transparent)]
    Diff(#[from] DiffError),
    #[error(transparent)]
    Review(#[from] ReviewError),
    #[error(transparent)]
    Finding(#[from] FindingError),
}

/// Whether a retry of the job may succeed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Transient,
    Permanent,
}

/// Findings stored before a failure stay stored. That is safe because storing is idempotent:
/// a retry that stores them again only updates them, and a rejected one stays suppressed.
///
/// No arm is a catch-all, so a new error variant does not compile until it is classified.
fn kind(failure: &Failure) -> Kind {
    match failure {
        Failure::Git(
            GitError::Io { .. }
            // Installing git fixes it, without any change to the repository.
            | GitError::GitNotFound,
        )
        | Failure::Review(ReviewError::Model(
            ModelError::Unreachable { .. }
            | ModelError::Transport { .. }
            | ModelError::Timeout { .. }
            // The user may still pull the model.
            | ModelError::ModelNotFound { .. },
        ))
        | Failure::Finding(FindingError::Store(
            StoreError::Busy { .. } | StoreError::Unreadable { .. },
        )) => Kind::Transient,

        // A server error or rate limit may pass; any other status repeats for the same request.
        Failure::Review(ReviewError::Model(ModelError::Http { status, .. }))
            if *status == 429 || *status >= 500 =>
        {
            Kind::Transient
        }
        Failure::Finding(FindingError::Store(
            StoreError::Open { source, .. }
            | StoreError::Query { source, .. }
            | StoreError::Sqlite(source),
        )) if is_io(source) => Kind::Transient,

        Failure::Git(
            // Git ran and refused; it answers the same way until the user acts.
            GitError::CommandFailed { .. }
            // The commit or the worktree is gone.
            | GitError::UnknownRevision { .. }
            | GitError::NotARepository { .. }
            // A range between unrelated histories stays unrelated.
            | GitError::NoMergeBase { .. }
            // Git answers the same way about the same objects.
            | GitError::UnexpectedOutput { .. }
            // Only renaming the repository fixes it.
            | GitError::NonUtf8Path { .. },
        )
        | Failure::Diff(DiffError::UnexpectedLine { .. } | DiffError::UnexpectedEnd { .. })
        | Failure::Review(
            // Both seeds gave invalid output, and a retry would repeat them.
            ReviewError::InvalidOutput { .. }
            | ReviewError::Model(
                ModelError::Truncated { .. }
                | ModelError::InvalidResponse { .. }
                | ModelError::Http { .. }
                // The replay backend answers the same request the same way.
                | ModelError::NoRecording { .. }
                // A backend's URL and fixtures do not change while it runs.
                | ModelError::InvalidUrl { .. }
                | ModelError::FixtureIo { .. }
                | ModelError::InvalidFixture { .. },
            ),
        )
        | Failure::Finding(
            FindingError::InvalidFinding { .. }
            // A retry would read the same job and finding rows.
            | FindingError::UnknownJob(_)
            | FindingError::InvalidRow { .. }
            // Storing never changes a finding's state, so these would be a bug a retry repeats.
            | FindingError::NotFound(_)
            | FindingError::IllegalTransition { .. }
            | FindingError::OnlyUserMayOverride { .. }
            | FindingError::Store(
                // The database file is damaged or belongs to another version of Archer, and
                // only the user can fix that.
                StoreError::NotADatabase { .. }
                | StoreError::Corrupt { .. }
                | StoreError::WalUnavailable { .. }
                | StoreError::SchemaTooNew { .. }
                | StoreError::Migrate { .. }
                // Not I/O, so a constraint or type error that a retry would repeat.
                | StoreError::Open { .. }
                | StoreError::Query { .. }
                | StoreError::Sqlite(_),
            ),
        ) => Kind::Permanent,
    }
}

fn is_unreachable(failure: &Failure) -> bool {
    matches!(failure, Failure::Review(ReviewError::Model(ModelError::Unreachable { .. })))
}

fn is_io(error: &rusqlite::Error) -> bool {
    matches!(
        error.sqlite_error_code(),
        Some(
            ErrorCode::DatabaseBusy
                | ErrorCode::DatabaseLocked
                | ErrorCode::SystemIoFailure
                | ErrorCode::DiskFull
                | ErrorCode::CannotOpen
        )
    )
}

/// The error and its causes on one line, with control characters escaped, because it is
/// stored for `archer status` and may quote git, the model or the repository.
pub(super) fn one_line(error: &dyn Error) -> String {
    let mut text = error.to_string();
    let mut cause = error.source();
    while let Some(source) = cause {
        let detail = source.to_string();
        if !text.contains(&detail) {
            text.push_str(": ");
            text.push_str(&detail);
        }
        cause = source.source();
    }
    escape::for_display(&text).into_owned()
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::Path;
    use std::process::Command;
    use std::sync::atomic::{AtomicBool, Ordering};

    use serde_json::json;
    use tempfile::TempDir;

    use super::*;
    use crate::diff::FileDiff;
    use crate::finding::{Actor, Filter, Finding, Verdict};
    use crate::git::CommitId;
    use crate::model::{ChatRequest, ChatResponse, Replay, request_key};
    use crate::queue::{JobState, NewJob, Priority, RepoId, Request};

    const MODEL: &str = "qwen2.5-coder:14b@sha256:test";
    const T0: Timestamp = Timestamp::from_millis(1_765_532_400_000);
    const FINISHED: Timestamp = Timestamp::from_millis(1_765_532_460_000);
    const EVIDENCE: &str = "return sum(items) - 1";

    fn budget() -> Budget {
        Budget { context_tokens: 8192 }
    }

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

    fn commit_file(dir: &Path, name: &str, contents: &str, message: &str) -> CommitId {
        let path = dir.join(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, contents).unwrap();
        run_git(dir, &["add", "-A"]);
        run_git(dir, &["commit", "-q", "-m", message]);
        run_git(dir, &["rev-parse", "HEAD"]).parse().unwrap()
    }

    /// A repository whose first commit adds `calc.py` and whose second makes it off by one.
    fn repo_with_bug() -> (TempDir, CommitId, CommitId) {
        let dir = TempDir::new().unwrap();
        run_git(dir.path(), &["init", "-q", "-b", "main"]);
        let first = commit_file(
            dir.path(),
            "calc.py",
            "def total(items):\n    return sum(items)\n",
            "Add total",
        );
        let second = commit_file(
            dir.path(),
            "calc.py",
            &format!("def total(items):\n    {EVIDENCE}\n"),
            "Leave out the last item\n\nThe last item is a header.",
        );
        (dir, first, second)
    }

    fn open_store(dir: &Path) -> (Store, RepoId) {
        let mut store = Store::open_in_memory().unwrap();
        let common_dir = Repo::discover(dir).unwrap().common_dir().to_owned();
        let repo = queue::register_repo(&mut store, &common_dir, T0).unwrap();
        (store, repo)
    }

    /// Enqueues `target`, or queues it again if it already ran, and claims it.
    fn claim(store: &mut Store, repo: RepoId, dir: &Path, target: Target) -> Job {
        let job = NewJob {
            repo,
            worktree: dir.to_owned(),
            target,
            priority: Priority::UserCommit,
            agent: None,
            session: None,
            transcript: None,
            requested: Request::Review { force: true },
        };
        queue::enqueue(store, &job, T0).unwrap();
        queue::claim_next(store, T0).unwrap().unwrap()
    }

    fn files_of(dir: &Path, spec: &DiffSpec) -> Vec<FileDiff> {
        diff::parse(&Repo::discover(dir).unwrap().diff(spec).unwrap()).unwrap()
    }

    fn key(files: &[FileDiff], intent: Option<&str>, seed: u64) -> String {
        let user = review::user_message(files, intent);
        let request: ChatRequest<'_> = review::request(&user, seed, &budget());
        request_key(&request)
    }

    fn response(content: &str) -> ChatResponse {
        ChatResponse { content: content.to_owned(), prompt_tokens: 500, output_tokens: 40 }
    }

    fn answer_with_finding() -> String {
        json!({"findings": [{
            "path": "calc.py",
            "evidence": EVIDENCE,
            "line_start": 2,
            "line_end": 2,
            "title": "The total leaves out the last item",
            "body": "Subtracting one changes the sum, not the number of items.",
            "category": "logic",
            "severity": "high",
            "confidence": 0.9,
        }]})
        .to_string()
    }

    fn findings(store: &Store) -> Vec<Finding> {
        finding::list(
            store,
            &Filter {
                states: vec![finding::State::Open, finding::State::Rejected],
                ..Filter::default()
            },
        )
        .unwrap()
    }

    fn job_row(store: &Store, id: JobId) -> Job {
        queue::get(store, id).unwrap().unwrap()
    }

    /// Replay that remembers whether it has answered, to check when the clock is read.
    struct Watched {
        replay: Replay,
        answered: AtomicBool,
    }

    /// A model server that is not running.
    struct Unreachable;

    impl Backend for Unreachable {
        fn chat(&self, _: &ChatRequest<'_>) -> Result<ChatResponse, ModelError> {
            Err(ModelError::Unreachable { url: "http://127.0.0.1:11434".to_owned() })
        }

        fn model_id(&self) -> &str {
            MODEL
        }
    }

    impl Backend for Watched {
        fn chat(&self, request: &ChatRequest<'_>) -> Result<ChatResponse, ModelError> {
            let answer = self.replay.chat(request);
            self.answered.store(true, Ordering::SeqCst);
            answer
        }

        fn model_id(&self) -> &str {
            self.replay.model_id()
        }
    }

    #[test]
    fn a_commit_with_a_real_finding_is_done_and_stores_it_with_its_commit_and_model() {
        let (dir, _, second) = repo_with_bug();
        let (mut store, repo) = open_store(dir.path());
        let files = files_of(dir.path(), &DiffSpec::Commit(second.clone()));
        let intent = "Leave out the last item\n\nThe last item is a header.";
        let backend = Watched {
            replay: Replay::new(
                MODEL,
                [(key(&files, Some(intent), 0), response(&answer_with_finding()))],
            ),
            answered: AtomicBool::new(false),
        };
        let job = claim(&mut store, repo, dir.path(), Target::Commit(second.clone()));
        let clock = || {
            assert!(
                backend.answered.load(Ordering::SeqCst),
                "clock read before the model answered"
            );
            FINISHED
        };

        let ran = run(&mut store, &backend, &budget(), &job, &clock).unwrap();

        assert_eq!(
            ran,
            Ran {
                job: job.id,
                outcome: Outcome::Done,
                review: Some(ReviewSummary {
                    files: 1,
                    calls: 1,
                    inserted: 1,
                    ..ReviewSummary::default()
                }),
                model_unreachable: false,
            }
        );
        assert_eq!(job_row(&store, job.id).state, JobState::Done);
        let [stored] = findings(&store).try_into().unwrap();
        assert_eq!(stored.commit, Some(second));
        assert_eq!(stored.model, MODEL);
        assert_eq!(stored.job, job.id);
        assert_eq!(stored.prompt_version, review::PROMPT_VERSION);
        assert_eq!(stored.created_at, FINISHED);
    }

    #[test]
    fn each_review_adds_its_prompt_bytes_and_tokens_to_the_models_token_ratio() {
        let (dir, _, second) = repo_with_bug();
        let (mut store, repo) = open_store(dir.path());
        let files = files_of(dir.path(), &DiffSpec::Commit(second.clone()));
        let intent = "Leave out the last item\n\nThe last item is a header.";
        let user = review::user_message(&files, Some(intent));
        let request = review::request(&user, 0, &budget());
        let bytes = request.system.len() + request.user.len();
        let tokens = u32::try_from(bytes / 4).unwrap();
        let measured = ChatResponse {
            content: answer_with_finding(),
            prompt_tokens: tokens,
            output_tokens: 40,
        };
        let backend = Replay::new(MODEL, [(request_key(&request), measured)]);
        assert!(!token_ratio::read(&store, MODEL).unwrap().is_measured());
        assert!(2 * u64::from(tokens) >= 2000, "two reviews measure enough tokens to use");

        for _ in 0..2 {
            let job = claim(&mut store, repo, dir.path(), Target::Commit(second.clone()));
            run(&mut store, &backend, &budget(), &job, &|| FINISHED).unwrap();
        }

        let ratio = token_ratio::read(&store, MODEL).unwrap();
        assert!(ratio.is_measured());
        assert_eq!(ratio.tokens(2 * bytes), 2 * u64::from(tokens));
    }

    #[test]
    fn running_a_requeued_job_again_updates_its_finding_instead_of_adding_one() {
        let (dir, _, second) = repo_with_bug();
        let (mut store, repo) = open_store(dir.path());
        let files = files_of(dir.path(), &DiffSpec::Commit(second.clone()));
        let intent = "Leave out the last item\n\nThe last item is a header.";
        let backend =
            Replay::new(MODEL, [(key(&files, Some(intent), 0), response(&answer_with_finding()))]);
        let first = claim(&mut store, repo, dir.path(), Target::Commit(second.clone()));
        run(&mut store, &backend, &budget(), &first, &|| FINISHED).unwrap();

        let again = claim(&mut store, repo, dir.path(), Target::Commit(second));
        let ran = run(&mut store, &backend, &budget(), &again, &|| FINISHED).unwrap();

        assert_eq!(
            ran.review,
            Some(ReviewSummary { files: 1, calls: 1, updated: 1, ..ReviewSummary::default() })
        );
        assert_eq!(findings(&store).len(), 1);
    }

    #[test]
    fn a_rejected_finding_found_again_is_suppressed() {
        let (dir, _, second) = repo_with_bug();
        let (mut store, repo) = open_store(dir.path());
        let files = files_of(dir.path(), &DiffSpec::Commit(second.clone()));
        let intent = "Leave out the last item\n\nThe last item is a header.";
        let backend =
            Replay::new(MODEL, [(key(&files, Some(intent), 0), response(&answer_with_finding()))]);
        let first = claim(&mut store, repo, dir.path(), Target::Commit(second.clone()));
        run(&mut store, &backend, &budget(), &first, &|| FINISHED).unwrap();
        let [found] = findings(&store).try_into().unwrap();
        finding::resolve(
            &mut store,
            found.id,
            Verdict::Rejected,
            "intended",
            Actor::User,
            None,
            FINISHED,
        )
        .unwrap();

        let again = claim(&mut store, repo, dir.path(), Target::Commit(second));
        let ran = run(&mut store, &backend, &budget(), &again, &|| FINISHED).unwrap();

        assert_eq!(ran.outcome, Outcome::Done);
        assert_eq!(
            ran.review,
            Some(ReviewSummary { files: 1, calls: 1, suppressed: 1, ..ReviewSummary::default() })
        );
        let [still] = findings(&store).try_into().unwrap();
        assert_eq!(still.state, finding::State::Rejected);
    }

    #[test]
    fn a_commit_touching_only_skipped_files_is_done_without_calling_the_model() {
        let dir = TempDir::new().unwrap();
        run_git(dir.path(), &["init", "-q", "-b", "main"]);
        commit_file(
            dir.path(),
            ".gitattributes",
            "api.pb.go linguist-generated\n",
            "Mark generated code",
        );
        fs::write(dir.path().join("api.pb.go"), "package api\n").unwrap();
        let commit = commit_file(dir.path(), "Cargo.lock", "version = 4\n", "Update dependencies");
        let (mut store, repo) = open_store(dir.path());
        let job = claim(&mut store, repo, dir.path(), Target::Commit(commit));

        let ran = run(&mut store, &Replay::new(MODEL, []), &budget(), &job, &|| FINISHED).unwrap();

        assert_eq!(ran.outcome, Outcome::Done);
        assert_eq!(ran.review, Some(ReviewSummary { skipped: 2, ..ReviewSummary::default() }));
    }

    #[test]
    fn a_range_lists_its_commits_as_the_intent_and_stores_its_head() {
        let dir = TempDir::new().unwrap();
        run_git(dir.path(), &["init", "-q", "-b", "main"]);
        let base = commit_file(dir.path(), "README", "calc\n", "Start");
        commit_file(
            dir.path(),
            "calc.py",
            "def total(items):\n    return sum(items)\n",
            "Add total",
        );
        let head = commit_file(
            dir.path(),
            "calc.py",
            &format!("def total(items):\n    {EVIDENCE}\n"),
            "Leave out the last item\n\nThe last item is a header.",
        );
        let files =
            files_of(dir.path(), &DiffSpec::Range { base: base.clone(), head: head.clone() });
        let intent = "Commits in this range:\nAdd total\nLeave out the last item";
        let backend =
            Replay::new(MODEL, [(key(&files, Some(intent), 0), response(&answer_with_finding()))]);
        let (mut store, repo) = open_store(dir.path());
        let job = claim(&mut store, repo, dir.path(), Target::Range { base, head: head.clone() });

        let ran = run(&mut store, &backend, &budget(), &job, &|| FINISHED).unwrap();

        assert_eq!(ran.outcome, Outcome::Done);
        let [stored] = findings(&store).try_into().unwrap();
        assert_eq!(stored.commit, Some(head));
    }

    #[test]
    fn a_snapshot_stores_its_findings_without_a_commit() {
        let (dir, _, _) = repo_with_bug();
        fs::write(dir.path().join("calc.py"), format!("def total(items):\n    {EVIDENCE} - 1\n"))
            .unwrap();
        let snapshot = Repo::discover(dir.path()).unwrap().snapshot_worktree().unwrap();
        let files = files_of(dir.path(), &DiffSpec::Snapshot(snapshot.clone()));
        let backend =
            Replay::new(MODEL, [(key(&files, None, 0), response(&answer_with_finding()))]);
        let (mut store, repo) = open_store(dir.path());
        let job = claim(&mut store, repo, dir.path(), Target::Snapshot(snapshot));

        let ran = run(&mut store, &backend, &budget(), &job, &|| FINISHED).unwrap();

        assert_eq!(ran.outcome, Outcome::Done);
        let [stored] = findings(&store).try_into().unwrap();
        assert_eq!(stored.commit, None);
    }

    #[test]
    fn an_unreachable_model_is_retried_later_and_later_and_says_so() {
        let (dir, _, second) = repo_with_bug();
        let (mut store, repo) = open_store(dir.path());
        let job = claim(&mut store, repo, dir.path(), Target::Commit(second));

        let first = run(&mut store, &Unreachable, &budget(), &job, &|| FINISHED).unwrap();
        let Outcome::RetryAt(first_retry) = first.outcome else { panic!("{first:?}") };
        let job = queue::claim_next(&mut store, first_retry).unwrap().unwrap();
        let second = run(&mut store, &Unreachable, &budget(), &job, &|| first_retry).unwrap();

        let Outcome::RetryAt(second_retry) = second.outcome else { panic!("{second:?}") };
        assert_eq!(first_retry.as_millis() - FINISHED.as_millis(), 5_000);
        assert_eq!(second_retry.as_millis() - first_retry.as_millis(), 10_000);
        assert_eq!((first.review, second.review), (None, None));
        assert!(first.model_unreachable && second.model_unreachable);
        let error = job_row(&store, job.id).error.unwrap();
        assert!(error.starts_with("cannot connect to the model server"), "{error}");
    }

    #[test]
    fn model_http_errors_are_retried_only_for_server_errors_and_rate_limits() {
        let http = |status| {
            kind(&Failure::Review(ReviewError::Model(ModelError::Http {
                status,
                body: String::new(),
            })))
        };

        assert_eq!([500, 503, 429].map(http), [Kind::Transient; 3]);
        assert_eq!([400, 401, 404, 413, 302].map(http), [Kind::Permanent; 5]);
    }

    #[test]
    fn a_git_command_that_ran_and_failed_is_not_retried() {
        use std::os::unix::process::ExitStatusExt;

        let failed = Failure::Git(GitError::CommandFailed {
            command: "git diff-tree".to_owned(),
            status: std::process::ExitStatus::from_raw(128 << 8),
            stderr: "fatal: this operation must be run in a work tree".to_owned(),
        });

        assert_eq!(kind(&failed), Kind::Permanent);
    }

    #[test]
    fn a_missing_recording_fails_because_replay_would_repeat_it() {
        let (dir, _, second) = repo_with_bug();
        let (mut store, repo) = open_store(dir.path());
        let job = claim(&mut store, repo, dir.path(), Target::Commit(second));

        let ran = run(&mut store, &Replay::new(MODEL, []), &budget(), &job, &|| FINISHED).unwrap();

        assert_eq!(ran.outcome, Outcome::Failed);
    }

    #[test]
    fn uncommitted_attributes_do_not_skip_the_files_of_the_reviewed_commit() {
        let (dir, _, second) = repo_with_bug();
        fs::write(dir.path().join(".gitattributes"), "* linguist-generated\n").unwrap();
        let (mut store, repo) = open_store(dir.path());
        let files = files_of(dir.path(), &DiffSpec::Commit(second.clone()));
        let intent = "Leave out the last item\n\nThe last item is a header.";
        let backend =
            Replay::new(MODEL, [(key(&files, Some(intent), 0), response(&answer_with_finding()))]);
        let job = claim(&mut store, repo, dir.path(), Target::Commit(second));

        let ran = run(&mut store, &backend, &budget(), &job, &|| FINISHED).unwrap();

        assert_eq!(
            ran.review,
            Some(ReviewSummary { files: 1, calls: 1, inserted: 1, ..ReviewSummary::default() })
        );
    }

    const INTENT: &str = "Change the total\n\nThe last item is a header.";

    fn new_repo() -> TempDir {
        let dir = TempDir::new().unwrap();
        run_git(dir.path(), &["init", "-q", "-b", "main"]);
        dir
    }

    /// Writes each `(path, contents)` and commits everything with `message`.
    fn commit_files(dir: &Path, files: &[(&str, &str)], message: &str) -> CommitId {
        for (name, contents) in files {
            let path = dir.join(name);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, contents).unwrap();
        }
        run_git(dir, &["add", "-A"]);
        run_git(dir, &["commit", "-q", "-m", message]);
        run_git(dir, &["rev-parse", "HEAD"]).parse().unwrap()
    }

    /// Replays a review that finds nothing in exactly the files at `reviewed`.
    fn reviewing_only(dir: &Path, commit: &CommitId, reviewed: &[&str]) -> Replay {
        let mut files = files_of(dir, &DiffSpec::Commit(commit.clone()));
        files.retain(|file| reviewed.contains(&file.path()));
        let answer = json!({"findings": []}).to_string();
        Replay::new(MODEL, [(key(&files, Some(INTENT), 0), response(&answer))])
    }

    fn review_of(dir: &Path, commit: CommitId, backend: &Replay) -> ReviewSummary {
        let (mut store, repo) = open_store(dir);
        let job = claim(&mut store, repo, dir, Target::Commit(commit));
        let ran = run(&mut store, backend, &budget(), &job, &|| FINISHED).unwrap();
        assert_eq!(ran.outcome, Outcome::Done, "{:?}", job_row(&store, job.id).error);
        ran.review.unwrap()
    }

    #[test]
    fn a_file_matched_by_archerignore_is_skipped_and_the_rest_reviewed() {
        let dir = new_repo();
        commit_files(dir.path(), &[(".archerignore", "generated/\n")], "Ignore generated code");
        let commit = commit_files(
            dir.path(),
            &[
                ("calc.py", "def total(items):\n    return sum(items)\n"),
                ("generated/api.py", "x = 1\n"),
            ],
            INTENT,
        );
        let backend = reviewing_only(dir.path(), &commit, &["calc.py"]);

        let summary = review_of(dir.path(), commit, &backend);

        assert_eq!(
            summary,
            ReviewSummary { files: 1, skipped: 1, calls: 1, ..ReviewSummary::default() }
        );
    }

    #[test]
    fn a_negated_pattern_in_archerignore_brings_a_file_back() {
        let dir = new_repo();
        commit_files(dir.path(), &[(".archerignore", "*.py\n!calc.py\n")], "Ignore Python");
        let commit = commit_files(
            dir.path(),
            &[("calc.py", "def total(items):\n    return sum(items)\n"), ("other.py", "x = 1\n")],
            INTENT,
        );
        let backend = reviewing_only(dir.path(), &commit, &["calc.py"]);

        let summary = review_of(dir.path(), commit, &backend);

        assert_eq!(
            summary,
            ReviewSummary { files: 1, skipped: 1, calls: 1, ..ReviewSummary::default() }
        );
    }

    #[test]
    fn a_rename_is_ignored_only_when_its_new_path_matches() {
        let lines = (1..=12).map(|n| format!("step_{n} = {n}\n")).collect::<Vec<_>>().concat();
        let edited = lines.replace("step_6 = 6", "step_6 = 60");
        let dir = new_repo();
        commit_files(
            dir.path(),
            &[(".archerignore", "attic/\n"), ("calc.py", &lines), ("attic/old.py", &lines)],
            "Start",
        );
        run_git(dir.path(), &["mv", "calc.py", "attic/calc.py"]);
        run_git(dir.path(), &["mv", "attic/old.py", "revived.py"]);
        let commit = commit_files(
            dir.path(),
            &[("attic/calc.py", &edited), ("revived.py", &edited)],
            INTENT,
        );
        let changes: Vec<_> = files_of(dir.path(), &DiffSpec::Commit(commit.clone()))
            .iter()
            .map(|file| matches!(file.change, diff::Change::Renamed { .. }))
            .collect();
        assert_eq!(changes, [true, true], "both files are renames");
        let backend = reviewing_only(dir.path(), &commit, &["revived.py"]);

        let summary = review_of(dir.path(), commit, &backend);

        assert_eq!(
            summary,
            ReviewSummary { files: 1, skipped: 1, calls: 1, ..ReviewSummary::default() }
        );
    }

    #[test]
    fn a_deletion_is_ignored_when_its_old_path_matches() {
        let dir = new_repo();
        commit_files(
            dir.path(),
            &[(".archerignore", "legacy.py\n"), ("legacy.py", "x = 1\n")],
            "Start",
        );
        run_git(dir.path(), &["rm", "-q", "legacy.py"]);
        run_git(dir.path(), &["commit", "-q", "-m", INTENT]);
        let commit: CommitId = run_git(dir.path(), &["rev-parse", "HEAD"]).parse().unwrap();

        let summary = review_of(dir.path(), commit, &Replay::new(MODEL, []));

        assert_eq!(summary, ReviewSummary { skipped: 1, ..ReviewSummary::default() });
    }

    #[test]
    fn a_broken_archerignore_ignores_nothing_and_says_why() {
        let dir = new_repo();
        commit_files(dir.path(), &[(".archerignore", "# Generated\ngen[\n")], "Ignore");
        let commit = commit_files(
            dir.path(),
            &[("gen[", "x = 1\n"), ("calc.py", "def total(items):\n    return sum(items)\n")],
            INTENT,
        );
        let backend = reviewing_only(dir.path(), &commit, &["calc.py", "gen["]);

        let summary = review_of(dir.path(), commit, &backend);

        assert_eq!((summary.files, summary.skipped, summary.calls), (2, 0, 1));
        let problem = summary.archerignore_problem.unwrap();
        assert!(
            problem.starts_with("`.archerignore` ignores nothing, because line 2: "),
            "{problem}"
        );
    }

    #[test]
    fn an_uncommitted_archerignore_does_not_skip_the_files_of_the_reviewed_commit() {
        let dir = new_repo();
        let commit = commit_files(
            dir.path(),
            &[("calc.py", "def total(items):\n    return sum(items)\n")],
            INTENT,
        );
        fs::write(dir.path().join(".archerignore"), "calc.py\n").unwrap();
        let backend = reviewing_only(dir.path(), &commit, &["calc.py"]);

        let summary = review_of(dir.path(), commit, &backend);

        assert_eq!(summary, ReviewSummary { files: 1, calls: 1, ..ReviewSummary::default() });
    }

    #[test]
    fn a_long_range_gives_the_model_the_same_intent_as_listing_every_commit() {
        let dir = TempDir::new().unwrap();
        run_git(dir.path(), &["init", "-q", "-b", "main"]);
        let base = commit_file(dir.path(), "README", "calc\n", "Start");
        commit_file(
            dir.path(),
            "calc.py",
            &format!("def total(items):\n    {EVIDENCE}\n"),
            "Add total",
        );
        let mut subjects = vec!["Add total".to_owned()];
        for i in 0..30 {
            let subject = format!("Tidy step {i:02} {}", "x".repeat(200));
            run_git(dir.path(), &["commit", "-q", "--allow-empty", "-m", &subject]);
            subjects.push(subject);
        }
        let head: CommitId = run_git(dir.path(), &["rev-parse", "HEAD"]).parse().unwrap();
        let every_commit = format!("Commits in this range:\n{}", subjects.join("\n"));
        assert!(every_commit.len() > review::MAX_INTENT_BYTES + 1000);
        let files =
            files_of(dir.path(), &DiffSpec::Range { base: base.clone(), head: head.clone() });
        let backend = Replay::new(
            MODEL,
            [(key(&files, Some(&every_commit), 0), response(&answer_with_finding()))],
        );
        let (mut store, repo) = open_store(dir.path());
        let job = claim(&mut store, repo, dir.path(), Target::Range { base, head });

        let ran = run(&mut store, &backend, &budget(), &job, &|| FINISHED).unwrap();

        assert_eq!(ran.outcome, Outcome::Done);
    }

    #[test]
    fn a_commit_that_no_longer_exists_fails_with_its_error_recorded() {
        let (dir, _, _) = repo_with_bug();
        let (mut store, repo) = open_store(dir.path());
        let gone: CommitId = "0123456789abcdef0123456789abcdef01234567".parse().unwrap();
        let job = claim(&mut store, repo, dir.path(), Target::Commit(gone));

        let ran = run(&mut store, &Replay::new(MODEL, []), &budget(), &job, &|| FINISHED).unwrap();

        assert_eq!(
            ran,
            Ran { job: job.id, outcome: Outcome::Failed, review: None, model_unreachable: false }
        );
        let row = job_row(&store, job.id);
        assert_eq!(row.state, JobState::Failed);
        assert_eq!(
            row.error.as_deref(),
            Some(
                "`0123456789abcdef0123456789abcdef01234567` does not name a commit or tree in \
                 this repository; check the name, or fetch it first"
            )
        );
    }

    #[test]
    fn a_worktree_that_no_longer_exists_fails() {
        let (dir, _, second) = repo_with_bug();
        let (mut store, repo) = open_store(dir.path());
        let job = claim(&mut store, repo, dir.path(), Target::Commit(second));
        drop(dir);

        let ran = run(&mut store, &Replay::new(MODEL, []), &budget(), &job, &|| FINISHED).unwrap();

        assert_eq!(ran.outcome, Outcome::Failed);
    }

    #[test]
    fn invalid_output_on_both_seeds_fails() {
        let (dir, _, second) = repo_with_bug();
        let (mut store, repo) = open_store(dir.path());
        let files = files_of(dir.path(), &DiffSpec::Commit(second.clone()));
        let intent = "Leave out the last item\n\nThe last item is a header.";
        let backend = Replay::new(
            MODEL,
            [0, 1].map(|seed| (key(&files, Some(intent), seed), response("not json"))),
        );
        let job = claim(&mut store, repo, dir.path(), Target::Commit(second));

        let ran = run(&mut store, &backend, &budget(), &job, &|| FINISHED).unwrap();

        assert_eq!(ran.outcome, Outcome::Failed);
        let error = job_row(&store, job.id).error.unwrap();
        assert!(error.contains("did not follow the output schema"), "{error}");
        assert!(findings(&store).is_empty());
    }

    #[test]
    fn a_job_that_is_no_longer_running_is_a_queue_error() {
        let (dir, _, second) = repo_with_bug();
        let (mut store, repo) = open_store(dir.path());
        let job = claim(&mut store, repo, dir.path(), Target::Commit(second));
        queue::fail(&mut store, job.id, "stopped by hand", T0).unwrap();

        let error =
            run(&mut store, &Replay::new(MODEL, []), &budget(), &job, &|| FINISHED).unwrap_err();

        assert!(matches!(error.source, QueueError::NotRunning { .. }), "{error:?}");
    }

    #[test]
    fn the_recorded_error_is_one_line_with_its_causes_and_no_control_characters() {
        let failure = Failure::Git(GitError::Io {
            action: "read",
            path: "/repo/\x1b[2Jindex".into(),
            source: std::io::Error::other("disk\nfull"),
        });

        assert_eq!(one_line(&failure), "could not read /repo/\\u{001B}[2Jindex: disk\\nfull");
    }
}
