//! Running the suite against the real `archer` binary. Each case becomes a git repository in
//! the work folder, and Archer reviews it with a home, config, database and engine of its
//! own, so a run measures exactly what users get and never touches theirs.

use std::fs::{self, File};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Output, Stdio};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::thread;
use std::time::{Duration, Instant};

use archer_core::escape;
use archer_core::finding::Threshold;
use archer_core::git::CommitId;
use archer_core::model::Provider;
use archer_core::queue::{self, Job, JobId, JobState, QueueError, Target};
use archer_core::store::Store;
use archer_core::time::Timestamp;
use rustix::process::{Pid, Signal, kill_process};
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::json;

use crate::case::{Case, Set};
use crate::record::{Plan, Record, RecordError};
use crate::report::{CaseRef, Model, Report, Suite, seconds};
use crate::score::{Finding, Outcome, RunResult};

const CASE_TIMEOUT: Duration = Duration::from_secs(10 * 60);
const ENGINE_START_TIMEOUT: Duration = Duration::from_secs(30);
/// How long the engine may take to end once asked to stop, before it is killed.
const ENGINE_STOP_TIMEOUT: Duration = Duration::from_secs(10);
/// How long the engine may take to print its line about a job it has recorded as done.
const JOB_LINE_TIMEOUT: Duration = Duration::from_secs(30);
const POLL: Duration = Duration::from_millis(250);
/// `sun_path` holds 104 bytes on macOS, the terminating NUL included.
const SOCKET_PATH_MAX: usize = 103;
/// The bytes a new work folder's socket path leaves free, so that a suite that starts can also
/// be resumed, up to 99 times, in a folder inside it (see [`Record::unused_dir`]).
const RESUMED_ROOM: usize = "/r99".len();
/// Fixed commit dates, so every run of a case reviews the same commits.
const BEFORE_DATE: &str = "2026-01-05T09:00:00Z";
const AFTER_DATE: &str = "2026-01-05T09:30:00Z";
/// When the user sent a case's request to the agent: between the two commits, because Archer
/// reads only the requests sent before the reviewed commit.
const REQUEST_DATE: &str = "2026-01-05T09:15:00.000Z";
const SESSION_ID: &str = "4d1c9e2a-7b3f-4e8a-9c6d-0f5b2a8e1d37";
/// How long the agent's commit hook waits for the review, the least Archer allows. The
/// runner then waits for the review itself, as it does for every case, with its own time
/// limit and its check that the engine still runs.
const HOOK_WAIT_SECS: i64 = 10;

/// How to run the suite.
#[derive(Debug, Clone)]
pub(crate) struct Settings {
    pub(crate) runs: u32,
    pub(crate) model: ChosenModel,
    pub(crate) work: PathBuf,
    /// The stages of the review, off by default, turned on to measure what each adds.
    pub(crate) with: Vec<Stage>,
}

/// The model to review with.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ChosenModel {
    /// Archer's own default.
    Default,
    Local(String),
    Hosted(Provider),
}

archer_core::closed_set! {
    /// A stage of the review that Archer leaves off by default and the suite can turn on.
    Stage as "stage" {
        /// The second call that tries to refute each finding that could be delivered.
        Refutation = "refutation",
    }
}

/// Why the suite could not run. A review that fails or times out is a result, not an error.
#[derive(Debug, thiserror::Error)]
pub(crate) enum RunError {
    #[error(
        "there is no archer binary at {}; build it beside archer-evals with \
         `cargo build --release -p archer-cli -p archer-evals`",
        shown(path)
    )]
    NoArcher { path: PathBuf },
    #[error("could not find where archer-evals itself is: {0}")]
    OwnPath(io::Error),
    #[error("{} already holds files; give --work a new or empty folder", shown(path))]
    WorkNotEmpty { path: PathBuf },
    #[error("{} is not UTF-8; give --work a folder whose path is", shown(path))]
    WorkNotUtf8 { path: PathBuf },
    #[error(
        "the engine's socket would be {length} bytes long, more than the {SOCKET_PATH_MAX} the \
         system allows; give --work a shorter folder"
    )]
    WorkTooDeep { length: usize },
    #[error("could not {action} {}: {source}", shown(path))]
    Io { action: &'static str, path: PathBuf, source: io::Error },
    #[error("`{command}` failed: {detail}")]
    Failed { command: String, detail: String },
    #[error("`{command}` printed what Archer does not document: {detail}")]
    Unexpected { command: String, detail: String },
    #[error("the model is not ready: {detail}")]
    ModelNotReady { detail: String },
    #[error("the engine exited ({status}); what it printed is in {}", shown(log))]
    EngineExited { status: String, log: PathBuf },
    #[error(
        "the engine did not start listening within {}s; what it printed is in {}",
        ENGINE_START_TIMEOUT.as_secs(),
        shown(log)
    )]
    EngineNotListening { log: PathBuf },
    #[error("could not read the review of {commit} from {}: {source}", shown(path))]
    Database { commit: CommitId, path: PathBuf, source: Box<QueueError> },
    #[error(transparent)]
    Record(#[from] RecordError),
}

fn shown(path: &Path) -> String {
    escape::for_display(&path.display().to_string()).into_owned()
}

fn io_error(action: &'static str, path: &Path) -> impl FnOnce(io::Error) -> RunError {
    let path = path.to_owned();
    move |source| RunError::Io { action, path, source }
}

/// Reviews every case `settings.runs` times in a new work folder, which keeps each result as
/// soon as it has it.
pub(crate) fn run(set: Set, cases: &[Case], settings: &Settings) -> Result<Report, RunError> {
    let work = Work::create(&settings.work, archer_binary()?, RESUMED_ROOM)?;
    let plan = work.plan(set, &settings.model, settings.runs, &settings.with, cases)?;
    let mut record = Record::create(&work.root, plan)?;
    eprintln!(
        "archer-evals: if this is interrupted, finish it with --resume {}",
        shown(&work.root)
    );
    review_remaining(&work, cases, &mut record)?;
    Ok(record.into_report())
}

/// Finishes the suite of `record`, whose cases are `cases`, with a home for Archer of its own.
pub(crate) fn resume(mut record: Record, cases: &[Case]) -> Result<Report, RunError> {
    let work = Work::create(&record.unused_dir(), archer_binary()?, 0)?;
    let Suite { set, model, runs_per_case, with, .. } = record.suite();
    let chosen =
        model.provider.map_or_else(|| ChosenModel::Local(model.name.clone()), ChosenModel::Hosted);
    let unchanged = work
        .plan(*set, &chosen, *runs_per_case, with, cases)
        .and_then(|now| Ok(record.check_unchanged(&now)?));
    if let Err(error) = unchanged {
        // This call made the folder, and nothing ran in it.
        let _ = fs::remove_dir_all(&work.root);
        return Err(error);
    }
    eprintln!(
        "archer-evals: resuming after {} of {} reviews",
        record.done(),
        record.done() + record.remaining(cases).len()
    );
    review_remaining(&work, cases, &mut record)?;
    Ok(record.into_report())
}

fn review_remaining(work: &Work, cases: &[Case], record: &mut Record) -> Result<(), RunError> {
    let mut engine = Engine::start(work)?;
    for (case, run) in record.remaining(cases) {
        let result = work.review(&mut engine, case, run)?;
        eprintln!(
            "archer-evals: {}/{} run {run}/{}: {}",
            record.suite().set.as_str(),
            escape::for_display(&case.name),
            record.suite().runs_per_case,
            progress(&result)
        );
        record.push(result)?;
    }
    Ok(())
}

fn progress(result: &RunResult) -> String {
    let found = result.found.iter().filter(|found| **found).count();
    let ended = match &result.outcome {
        Outcome::Done { job_ms, out_of_time: Some(true), .. } => {
            format!("{}, out of time", seconds(*job_ms))
        }
        Outcome::Done { job_ms, out_of_time: None, .. } => {
            format!("{}, out of time unknown", seconds(*job_ms))
        }
        Outcome::Done { job_ms, .. } => seconds(*job_ms),
        Outcome::Failed { error, .. } => format!("failed: {}", escape::for_display(error)),
        Outcome::TimedOut => "timed out".to_owned(),
    };
    format!("found {found}/{}, {} false, {ended}", result.found.len(), result.false_delivered())
}

/// The `archer` binary built beside this one, so the suite measures the code it was built
/// from.
fn archer_binary() -> Result<PathBuf, RunError> {
    let own = std::env::current_exe().map_err(RunError::OwnPath)?;
    let path = own.with_file_name(format!("archer{}", std::env::consts::EXE_SUFFIX));
    if path.is_file() { Ok(path) } else { Err(RunError::NoArcher { path }) }
}

/// A home and XDG directories for Archer, and the case repositories: the work folder, or for a
/// resumed suite a folder in it.
struct Work {
    root: PathBuf,
    archer: PathBuf,
}

/// How a review job ended, as Archer recorded it.
enum JobEnd {
    Done { job: JobId, job_ms: u64, calls: u64 },
    Failed { job_ms: u64, error: String },
    TimedOut,
}

impl Work {
    /// Makes the folders in `path`, which must be new or empty and leave `spare` bytes of the
    /// longest socket path the system allows.
    fn create(path: &Path, archer: PathBuf, spare: usize) -> Result<Self, RunError> {
        match fs::read_dir(path) {
            Ok(mut entries) => {
                if entries.next().is_some() {
                    return Err(RunError::WorkNotEmpty { path: path.to_owned() });
                }
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                fs::create_dir_all(path).map_err(io_error("create", path))?;
            }
            Err(error) => return Err(io_error("read", path)(error)),
        }
        let root = fs::canonicalize(path).map_err(io_error("resolve", path))?;
        if root.to_str().is_none() {
            return Err(RunError::WorkNotUtf8 { path: root });
        }
        let work = Self { root, archer };
        let length = work.socket().as_os_str().len() + spare;
        if length > SOCKET_PATH_MAX {
            return Err(RunError::WorkTooDeep { length });
        }
        for dir in [work.home(), work.root.join("config/archer"), work.root.join("repos")] {
            fs::create_dir_all(&dir).map_err(io_error("create", &dir))?;
        }
        Ok(work)
    }

    fn home(&self) -> PathBuf {
        self.root.join("home")
    }

    fn socket(&self) -> PathBuf {
        self.root.join("state/archer/archer.sock")
    }

    fn database(&self) -> PathBuf {
        self.root.join("data/archer/archer.db")
    }

    fn engine_log(&self) -> PathBuf {
        self.root.join("engine.log")
    }

    /// Gives `command` this work folder's home and XDG directories, and a git that reads no
    /// config of the user's. Of Archer's own variables, only the model server is passed on.
    fn isolated<'a>(&self, command: &'a mut Command) -> &'a mut Command {
        for (name, _) in std::env::vars_os() {
            let Some(name) = name.to_str() else { continue };
            let archer = name.starts_with("ARCHER_") && name != "ARCHER_MODEL_URL";
            if archer || name.starts_with("XDG_") || name.starts_with("GIT_") {
                command.env_remove(name);
            }
        }
        command
            .env("HOME", self.home())
            .env("XDG_CONFIG_HOME", self.root.join("config"))
            .env("XDG_DATA_HOME", self.root.join("data"))
            .env("XDG_STATE_HOME", self.root.join("state"))
            .env("XDG_CACHE_HOME", self.root.join("cache"))
            .env("GIT_CEILING_DIRECTORIES", &self.root)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_AUTHOR_NAME", "Archer Evals")
            .env("GIT_AUTHOR_EMAIL", "evals@example.com")
            .env("GIT_COMMITTER_NAME", "Archer Evals")
            .env("GIT_COMMITTER_EMAIL", "evals@example.com")
            .stdin(Stdio::null())
    }

    /// Writes Archer's config and says what the suite runs with it, failing when the model is
    /// not ready.
    fn plan(
        &self,
        set: Set,
        model: &ChosenModel,
        runs_per_case: u32,
        with: &[Stage],
        cases: &[Case],
    ) -> Result<Plan, RunError> {
        self.write_config(model, with)?;
        let binary = fs::read(&self.archer).map_err(io_error("read", &self.archer))?;
        let archer = self.git_hash(&binary)?;
        let suite = Suite {
            set,
            model: self.model()?,
            runs_per_case,
            with: with.to_vec(),
            // The config this wrote sets neither minimum.
            gate: Some(Threshold::DEFAULT.into()),
            cases: cases.iter().map(|case| self.case_ref(case)).collect::<Result<_, _>>()?,
        };
        Ok(Plan { archer, suite })
    }

    /// Writes the global config: the model when one is named, the call cache off, so that
    /// every run asks the model rather than replaying the run before it, the stages `with`
    /// names turned on, the agent's commit hook waiting as little as it may, and desktop
    /// notifications pinned off, though it is the default, so that a critical finding never
    /// shows a real one if the default changes.
    fn write_config(&self, model: &ChosenModel, with: &[Stage]) -> Result<(), RunError> {
        let mut config = toml::Table::new();
        let chosen = match model {
            ChosenModel::Default => None,
            ChosenModel::Local(name) => Some(("name", toml::Value::String(name.clone()))),
            ChosenModel::Hosted(provider) => {
                Some(("provider", toml::Value::String(provider.to_string())))
            }
        };
        if let Some((key, value)) = chosen {
            let table = toml::Table::from_iter([(key.to_owned(), value)]);
            config.insert("model".to_owned(), toml::Value::Table(table));
        }
        let mut review = toml::Table::new();
        review.insert("cache".to_owned(), toml::Value::Boolean(false));
        if with.contains(&Stage::Refutation) {
            review.insert("refute".to_owned(), toml::Value::Boolean(true));
        }
        config.insert("review".to_owned(), toml::Value::Table(review));
        let mut delivery = toml::Table::new();
        delivery.insert("wait_secs".to_owned(), toml::Value::Integer(HOOK_WAIT_SECS));
        delivery.insert("desktop_notifications".to_owned(), toml::Value::Boolean(false));
        config.insert("delivery".to_owned(), toml::Value::Table(delivery));
        let path = self.root.join("config/archer/config.toml");
        fs::write(&path, config.to_string()).map_err(io_error("write", &path))
    }

    /// Runs `archer` with `args` in `dir` and returns what it printed on stdout.
    fn archer(&self, args: &[&str], dir: &Path) -> Result<Vec<u8>, RunError> {
        let output = self
            .isolated(&mut Command::new(&self.archer))
            .args(args)
            .current_dir(dir)
            .output()
            .map_err(io_error("run", &self.archer))?;
        checked(&format!("archer {}", args.join(" ")), output)
    }

    /// Runs `program` with `args` in `dir`, giving it `input` on stdin, and returns how it
    /// ended, whatever its exit status.
    fn run_given(
        &self,
        program: &Path,
        args: &[&str],
        dir: &Path,
        input: &[u8],
    ) -> Result<Output, RunError> {
        let mut child = self
            .isolated(&mut Command::new(program))
            .args(args)
            .current_dir(dir)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(io_error("run", program))?;
        if let Some(mut stdin) = child.stdin.take() {
            stdin.write_all(input).map_err(io_error("write the input of", program))?;
        }
        child.wait_with_output().map_err(io_error("run", program))
    }

    /// What `case` is in a report: its name, its kind and a hash of all of it.
    fn case_ref(&self, case: &Case) -> Result<CaseRef, RunError> {
        let id = self.git_hash(json!(case).to_string().as_bytes())?;
        Ok(CaseRef {
            name: case.name.clone(),
            kind: case.kind,
            id: Some(id),
            variant: case.variant.clone(),
        })
    }

    /// Git's hash of `bytes`.
    fn git_hash(&self, bytes: &[u8]) -> Result<String, RunError> {
        let args = ["hash-object", "--stdin"];
        let output = self.run_given(Path::new("git"), &args, &self.home(), bytes)?;
        let hash = checked("git hash-object --stdin", output)?;
        Ok(String::from_utf8_lossy(&hash).trim().to_owned())
    }

    fn git(&self, args: &[&str], dir: &Path, date: Option<&str>) -> Result<String, RunError> {
        let mut command = Command::new("git");
        self.isolated(&mut command).args(args).current_dir(dir);
        if let Some(date) = date {
            command.env("GIT_AUTHOR_DATE", date).env("GIT_COMMITTER_DATE", date);
        }
        let output = command.output().map_err(io_error("run git in", dir))?;
        let stdout = checked(&format!("git {}", args.join(" ")), output)?;
        Ok(String::from_utf8_lossy(&stdout).trim().to_owned())
    }

    /// The model the engine will review with, failing when it is not ready.
    fn model(&self) -> Result<Model, RunError> {
        #[derive(Deserialize)]
        struct Status {
            v: u32,
            model: StatusModel,
        }
        #[derive(Deserialize)]
        struct StatusModel {
            name: String,
            url: Option<String>,
            provider: Option<Provider>,
            ready: bool,
            detail: Option<String>,
        }
        let command = "archer status --json";
        let status: Status = parse(command, &self.archer(&["status", "--json"], &self.home())?)?;
        check_version(command, status.v, 2)?;
        let StatusModel { name, url, provider, ready, detail } = status.model;
        let model = Model { name, url, provider };
        if !ready {
            let detail = detail.unwrap_or_default();
            return Err(RunError::ModelNotReady {
                detail: format!("{model}: {}", escape::for_display(&detail)),
            });
        }
        Ok(model)
    }

    /// Builds `case` as a fresh repository, has Archer review its commit, and scores the
    /// findings.
    fn review(&self, engine: &mut Engine, case: &Case, run: u32) -> Result<RunResult, RunError> {
        let repo = self.root.join("repos").join(format!("{}-{run}", case.name));
        let commit = self.build(case, &repo)?;
        match &case.request {
            None => self.request_review(&repo, &commit)?,
            Some(request) => {
                let transcript = self.write_transcript(case, run, request)?;
                self.report_agent_commit(case, &repo, &commit, &transcript)?;
            }
        }
        Ok(match self.wait_for_job(engine, &repo, &commit)? {
            JobEnd::Done { job, job_ms, calls } => {
                let out_of_time = engine.ran_out_of_time(job)?;
                let findings = self.findings(&repo, &commit)?;
                RunResult::done(case, run, job_ms, calls, out_of_time, findings)
            }
            JobEnd::Failed { job_ms, error } => RunResult::failed(case, run, job_ms, error),
            JobEnd::TimedOut => RunResult::timed_out(case, run),
        })
    }

    /// Commits `case.before` on `main`, then `case.after` on the case's branch, and returns
    /// the second commit.
    fn build(&self, case: &Case, repo: &Path) -> Result<CommitId, RunError> {
        fs::create_dir_all(repo).map_err(io_error("create", repo))?;
        self.git(&["init", "-q", "-b", "main"], repo, None)?;
        write_tree(repo, &case.before)?;
        self.git(&["add", "-A"], repo, None)?;
        self.git(
            &["commit", "-q", "--allow-empty", "-m", "Initial version"],
            repo,
            Some(BEFORE_DATE),
        )?;
        if case.branch != "main" {
            self.git(&["checkout", "-q", "-b", &case.branch], repo, None)?;
        }
        for path in case.before.keys().filter(|path| !case.after.contains_key(*path)) {
            let file = repo.join(path);
            fs::remove_file(&file).map_err(io_error("remove", &file))?;
        }
        write_tree(repo, &case.after)?;
        self.git(&["add", "-A"], repo, None)?;
        self.git(&["commit", "-q", "-m", &case.message], repo, Some(AFTER_DATE))?;
        let head = self.git(&["rev-parse", "HEAD"], repo, None)?;
        head.parse().map_err(|_| RunError::Unexpected {
            command: "git rev-parse HEAD".to_owned(),
            detail: format!("`{}` is not a commit id", escape::for_display(&head)),
        })
    }

    fn request_review(&self, repo: &Path, commit: &CommitId) -> Result<(), RunError> {
        #[derive(Deserialize)]
        struct Requested {
            v: u32,
            #[serde(default)]
            already_reviewed: bool,
        }
        let command = "archer review --json";
        let requested: Requested =
            parse(command, &self.archer(&["review", "--json", commit.as_str()], repo)?)?;
        check_version(command, requested.v, 1)?;
        if requested.already_reviewed {
            return Err(RunError::Unexpected {
                command: command.to_owned(),
                detail: format!("{commit} of a new repository was already reviewed"),
            });
        }
        Ok(())
    }

    /// A Claude Code session's transcript in which the user sent `request`, in the shape
    /// Claude Code writes, as `transcripts/<case>-<run>.jsonl` in the work folder.
    fn write_transcript(&self, case: &Case, run: u32, request: &str) -> Result<PathBuf, RunError> {
        let dir = self.root.join("transcripts");
        fs::create_dir_all(&dir).map_err(io_error("create", &dir))?;
        let path = dir.join(format!("{}-{run}.jsonl", case.name));
        let line = json!({
            "parentUuid": null,
            "isSidechain": false,
            "userType": "external",
            "cwd": self.root.join("repos").join(format!("{}-{run}", case.name)),
            "sessionId": SESSION_ID,
            "version": "2.1.0",
            "gitBranch": case.branch,
            "type": "user",
            "message": { "role": "user", "content": request },
            "uuid": "8e2f4a6c-1d3b-4f5e-a7c9-b0d2e4f6a8c1",
            "timestamp": REQUEST_DATE,
        });
        fs::write(&path, format!("{line}\n")).map_err(io_error("write", &path))?;
        Ok(path)
    }

    /// Reports `commit` as Claude Code does after the Bash command that made it: Archer is
    /// installed in `repo`, and its `PostToolUse` hook gets the session, the command and the
    /// `transcript`. The commits were made before `archer init`, so no git hook reported
    /// `commit` first, and the hook's report is the one the review reads its transcript from.
    fn report_agent_commit(
        &self,
        case: &Case,
        repo: &Path,
        commit: &CommitId,
        transcript: &Path,
    ) -> Result<(), RunError> {
        self.archer(&["init", "--json", "--no-mcp", "--no-instructions"], repo)?;
        let committed_secs: i64 = self
            .git(&["log", "-1", "--format=%ct", commit.as_str()], repo, None)?
            .parse()
            .map_err(|_| RunError::Unexpected {
                command: "git log".to_owned(),
                detail: format!("no commit time for {commit}"),
            })?;
        // The hook tags only a commit made while the command ran, and the commit has a fixed
        // date, so the command ran from a minute before it until now.
        let duration_ms = Timestamp::now().as_millis() - committed_secs * 1000 + 60_000;
        let input = json!({
            "session_id": SESSION_ID,
            "transcript_path": transcript,
            "cwd": repo,
            "permission_mode": "default",
            "hook_event_name": "PostToolUse",
            "tool_name": "Bash",
            "tool_input": {
                "command": format!("git add -A && git commit -q -m {}", shell_quoted(&case.message)),
                "description": "Commit the change",
            },
            "tool_response": { "stdout": "", "stderr": "", "interrupted": false, "isImage": false },
            "tool_use_id": "toolu_01ArcherEvals",
            "duration_ms": duration_ms,
        });
        let command = "archer hook claude post-tool-use";
        let args = ["hook", "claude", "post-tool-use"];
        let output = self.run_given(&self.archer, &args, repo, input.to_string().as_bytes())?;
        // 2 is how the hook wakes Claude with findings.
        if !matches!(output.status.code(), Some(0 | 2)) {
            checked(command, output)?;
        }
        let store = self.open_store(commit)?;
        let job = job_of(&store, &git_dir(repo)?, commit)
            .map_err(|source| self.database_error(commit, source))?;
        if job.and_then(|job| job.transcript).as_deref() != Some(transcript) {
            return Err(RunError::Unexpected {
                command: command.to_owned(),
                detail: format!(
                    "it queued no review of {commit} with the case's transcript; what it \
                     logged is in {}",
                    shown(&self.root.join("state/archer/archer.log"))
                ),
            });
        }
        Ok(())
    }

    fn database_error(&self, commit: &CommitId, source: impl Into<QueueError>) -> RunError {
        RunError::Database {
            commit: commit.clone(),
            path: self.database(),
            source: Box::new(source.into()),
        }
    }

    /// Archer's database, through Archer's own reads of it: no command shows the state and
    /// times of one job. The engine opens it before it listens, so it exists by now.
    fn open_store(&self, commit: &CommitId) -> Result<Store, RunError> {
        Store::open(&self.database()).map_err(|source| self.database_error(commit, source))
    }

    /// Waits for the job of `commit` in `repo` to finish, reading Archer's database.
    fn wait_for_job(
        &self,
        engine: &mut Engine,
        repo: &Path,
        commit: &CommitId,
    ) -> Result<JobEnd, RunError> {
        let git_dir = git_dir(repo)?;
        let store = self.open_store(commit)?;
        let database_error = |source| self.database_error(commit, source);
        let deadline = Instant::now() + CASE_TIMEOUT;
        loop {
            engine.check()?;
            if let Some(end) = finished_job(&store, &git_dir, commit).map_err(database_error)? {
                return Ok(end);
            }
            if Instant::now() >= deadline {
                return Ok(JobEnd::TimedOut);
            }
            thread::sleep(POLL);
        }
    }

    fn findings(&self, repo: &Path, commit: &CommitId) -> Result<Vec<Finding>, RunError> {
        #[derive(Deserialize)]
        struct Listing {
            v: u32,
            findings: Vec<Listed>,
        }
        #[derive(Deserialize)]
        struct Listed {
            commit: Option<String>,
            #[serde(flatten)]
            finding: Finding,
        }
        let command = "archer findings --all --json";
        let listing: Listing =
            parse(command, &self.archer(&["findings", "--all", "--json"], repo)?)?;
        check_version(command, listing.v, 2)?;
        let findings: Vec<Finding> = listing
            .findings
            .into_iter()
            .filter(|listed| listed.commit.as_deref() == Some(commit.as_str()))
            .map(|listed| listed.finding)
            .collect();
        if findings.iter().any(|finding| finding.claim.is_none()) {
            return Err(RunError::Unexpected {
                command: command.to_owned(),
                detail: "a finding without its severity, confidence or `dictated`".to_owned(),
            });
        }
        Ok(findings)
    }
}

fn write_tree(repo: &Path, tree: &crate::case::Tree) -> Result<(), RunError> {
    for (path, text) in tree {
        let file = repo.join(path);
        if let Some(parent) = file.parent() {
            fs::create_dir_all(parent).map_err(io_error("create", parent))?;
        }
        fs::write(&file, text).map_err(io_error("write", &file))?;
    }
    Ok(())
}

/// `text` as one word for `sh`.
fn shell_quoted(text: &str) -> String {
    format!("'{}'", text.replace('\'', r"'\''"))
}

/// The git directory Archer registers `repo` by.
fn git_dir(repo: &Path) -> Result<PathBuf, RunError> {
    let git_dir = repo.join(".git");
    fs::canonicalize(&git_dir).map_err(io_error("resolve", &git_dir))
}

/// The job that reviews `commit` in the repository of `git_dir`, if Archer queued one.
fn job_of(store: &Store, git_dir: &Path, commit: &CommitId) -> Result<Option<Job>, QueueError> {
    let Some(repo) = queue::find_repo(store, git_dir)? else { return Ok(None) };
    queue::find_job(store, repo, &Target::Commit(commit.clone()))
}

/// How the job of `commit` ended, or `None` while it has not.
fn finished_job(
    store: &Store,
    git_dir: &Path,
    commit: &CommitId,
) -> Result<Option<JobEnd>, QueueError> {
    let Some(job) = job_of(store, git_dir, commit)? else { return Ok(None) };
    let done = match job.state {
        JobState::Queued | JobState::Running => return Ok(None),
        JobState::Done => true,
        JobState::Failed | JobState::Cancelled => false,
    };
    let Some(cost) = queue::cost(store, job.id)? else { return Ok(None) };
    let job_ms = u64::try_from(cost.took.as_millis()).unwrap_or(u64::MAX);
    Ok(Some(if done {
        JobEnd::Done { job: job.id, job_ms, calls: u64::from(cost.calls) }
    } else {
        let error = job.error.unwrap_or_else(|| format!("job {}", job.state));
        JobEnd::Failed { job_ms, error }
    }))
}

/// Whether the engine's `job_finished` line for the job numbered `job` in `log`, one with a
/// summary, says that the time budget cut anything, or `None` when `log` has no such line yet.
fn reported_out_of_time(log: &str, job: &str) -> Option<bool> {
    #[derive(Deserialize)]
    struct Line {
        kind: String,
        job: Option<serde_json::Number>,
        summary: Option<serde_json::Map<String, serde_json::Value>>,
    }
    log.lines()
        .filter_map(|line| serde_json::from_str::<Line>(line).ok())
        .filter(|line| {
            line.kind == "job_finished" && line.job.as_ref().is_some_and(|id| id.to_string() == job)
        })
        .find_map(|line| line.summary)
        .map(|summary| summary.contains_key("out_of_time"))
}

/// The stdout of `output`, or why `command` failed.
fn checked(command: &str, output: Output) -> Result<Vec<u8>, RunError> {
    if output.status.success() {
        return Ok(output.stdout);
    }
    let said = if output.stderr.is_empty() { &output.stdout } else { &output.stderr };
    let said = String::from_utf8_lossy(said);
    Err(RunError::Failed {
        command: escape::for_display(command).into_owned(),
        detail: format!("{}: {}", output.status, escape::for_display(said.trim())),
    })
}

fn parse<T: DeserializeOwned>(command: &str, stdout: &[u8]) -> Result<T, RunError> {
    serde_json::from_slice(stdout).map_err(|error| RunError::Unexpected {
        command: command.to_owned(),
        detail: escape::for_display(&error.to_string()).into_owned(),
    })
}

/// Refuses what `command` printed unless its `version` is the one read here, `known`.
fn check_version(command: &str, version: u32, known: u32) -> Result<(), RunError> {
    if version == known {
        Ok(())
    } else {
        Err(RunError::Unexpected {
            command: command.to_owned(),
            detail: format!("version {version}, where archer-evals reads version {known}"),
        })
    }
}

/// The running engine, under a guard that stops it once the runner ends: when this is
/// dropped, on every path out of [`run`], or when a signal ends the runner first.
struct Engine {
    guard: Child,
    log: PathBuf,
}

impl Engine {
    /// Starts `archer --json` under [`guard_engine`], writing what it prints to the work
    /// folder, and waits until it listens. The engine opens its database before it listens,
    /// so it exists from then.
    fn start(work: &Work) -> Result<Self, RunError> {
        let log = work.engine_log();
        let stdout = File::create(&log).map_err(io_error("create", &log))?;
        let stderr = stdout.try_clone().map_err(io_error("open", &log))?;
        let own = std::env::current_exe().map_err(RunError::OwnPath)?;
        let guard = work
            .isolated(&mut Command::new(&own))
            .arg(GUARD_ENGINE)
            .arg(&work.archer)
            .current_dir(work.home())
            .stdin(Stdio::piped())
            .stdout(stdout)
            .stderr(stderr)
            .spawn()
            .map_err(io_error("run", &own))?;
        let mut engine = Self { guard, log };
        let deadline = Instant::now() + ENGINE_START_TIMEOUT;
        while !work.socket().exists() {
            engine.check()?;
            if Instant::now() >= deadline {
                return Err(RunError::EngineNotListening { log: engine.log.clone() });
            }
            thread::sleep(POLL);
        }
        Ok(engine)
    }

    /// Whether the time budget of job `job`, which Archer recorded as done, cut some of its
    /// review, as the engine's `job_finished` line for it says. The engine prints that line
    /// just after it records the outcome, so this waits for it, and gives `None` when it
    /// does not come: one run's missing line is not worth the whole run's results.
    fn ran_out_of_time(&mut self, job: JobId) -> Result<Option<bool>, RunError> {
        let job = job.to_string();
        let deadline = Instant::now() + JOB_LINE_TIMEOUT;
        loop {
            self.check()?;
            let log = fs::read(&self.log).map_err(io_error("read", &self.log))?;
            if let Some(out_of_time) = reported_out_of_time(&String::from_utf8_lossy(&log), &job) {
                return Ok(Some(out_of_time));
            }
            if Instant::now() >= deadline {
                return Ok(None);
            }
            thread::sleep(POLL);
        }
    }

    /// Fails if the engine has exited.
    fn check(&mut self) -> Result<(), RunError> {
        match self.guard.try_wait() {
            Ok(None) => Ok(()),
            Ok(Some(status)) => {
                Err(RunError::EngineExited { status: status.to_string(), log: self.log.clone() })
            }
            Err(error) => Err(io_error("watch the engine, logging to", &self.log)(error)),
        }
    }
}

impl Drop for Engine {
    fn drop(&mut self) {
        // Closing the guard's stdin is what tells it to stop the engine.
        drop(self.guard.stdin.take());
        let _ = self.guard.wait();
    }
}

/// The hidden command of `archer-evals` that runs [`guard_engine`].
pub(crate) const GUARD_ENGINE: &str = "guard-engine";

/// Runs the engine, `archer --json`, until it exits or stdin closes, and then stops it.
/// The runner holds the other end of stdin, and the system closes it however the runner
/// ends, a signal included: the runner has no handler that could stop the engine itself.
/// Returns how the engine ended.
pub(crate) fn guard_engine(archer: &Path) -> Result<ExitStatus, RunError> {
    let mut engine = Command::new(archer)
        .arg("--json")
        .stdin(Stdio::null())
        .spawn()
        .map_err(io_error("run", archer))?;
    let (closed, stdin_closed) = mpsc::channel();
    thread::spawn(move || {
        let _ = io::copy(&mut io::stdin().lock(), &mut io::sink());
        let _ = closed.send(());
    });
    loop {
        if let Some(status) = engine.try_wait().map_err(io_error("watch the engine", archer))? {
            return Ok(status);
        }
        match stdin_closed.recv_timeout(POLL) {
            Err(RecvTimeoutError::Timeout) => {}
            Ok(()) | Err(RecvTimeoutError::Disconnected) => {
                return stop(&mut engine).map_err(io_error("stop the engine", archer));
            }
        }
    }
}

/// Stops `engine` as Archer's users do, and kills it if it has not ended within
/// [`ENGINE_STOP_TIMEOUT`]. `archer` has no handler for SIGINT or SIGTERM, so either ends it
/// at once; SIGTERM, because a shell starts a background job, so the runner and the engine
/// too, with SIGINT ignored. `engine` is not reaped yet, so its pid is still its own.
fn stop(engine: &mut Child) -> io::Result<ExitStatus> {
    let _ = kill_process(Pid::from_child(engine), Signal::TERM);
    let deadline = Instant::now() + ENGINE_STOP_TIMEOUT;
    loop {
        if let Some(status) = engine.try_wait()? {
            return Ok(status);
        }
        if Instant::now() >= deadline {
            engine.kill()?;
            return engine.wait();
        }
        thread::sleep(POLL);
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::process::Command;

    use tempfile::TempDir;

    use super::{ChosenModel, Provider, Stage, Work, fs, reported_out_of_time, shell_quoted};

    fn written_config(with: &[Stage]) -> toml::Table {
        config_of(&ChosenModel::Default, with)
    }

    fn config_of(model: &ChosenModel, with: &[Stage]) -> toml::Table {
        let dir = TempDir::new().unwrap();
        let work = Work::create(dir.path(), PathBuf::from("archer"), 0).unwrap();

        work.write_config(model, with).unwrap();

        let text = fs::read_to_string(work.root.join("config/archer/config.toml")).unwrap();
        text.parse().unwrap()
    }

    #[test]
    fn stages_are_spelled_as_the_reports_spell_them() {
        assert_eq!(Stage::ALL.map(Stage::as_str), ["refutation"]);
        assert_eq!(serde_json::to_string(&Stage::Refutation).unwrap(), "\"refutation\"");
    }

    #[test]
    fn with_refutation_turns_it_on_in_archers_config_and_otherwise_archers_default_holds() {
        let review = |config: &toml::Table| config["review"].as_table().unwrap().clone();

        assert_eq!(review(&written_config(&[Stage::Refutation])).get("refute"), Some(&true.into()));
        assert_eq!(review(&written_config(&[])).get("refute"), None);
        assert_eq!(review(&written_config(&[])).get("cache"), Some(&false.into()));
    }

    #[test]
    fn the_model_chosen_is_the_one_archer_reviews_with() {
        let chosen = |model: &ChosenModel| config_of(model, &[]).get("model").cloned();
        let table = |key: &str, value: toml::Value| {
            Some(toml::Value::Table(toml::Table::from_iter([(key.to_owned(), value)])))
        };

        assert_eq!(chosen(&ChosenModel::Default), None);
        assert_eq!(chosen(&ChosenModel::Local("m:7b".to_owned())), table("name", "m:7b".into()));
        assert_eq!(
            chosen(&ChosenModel::Hosted(Provider::Codex)),
            table("provider", "codex".into())
        );
    }

    #[test]
    fn archers_config_turns_desktop_notifications_off() {
        let config = written_config(&[]);

        assert_eq!(
            config["delivery"].as_table().unwrap().get("desktop_notifications"),
            Some(&false.into())
        );
    }

    #[test]
    fn a_quoted_message_is_one_word_for_the_shell() {
        let message = "Don't skip the 'header' row";

        let output = Command::new("sh")
            .args(["-c", &format!("printf %s {}", shell_quoted(message))])
            .output();

        assert_eq!(String::from_utf8(output.unwrap().stdout).unwrap(), message);
    }

    #[test]
    fn a_jobs_line_says_whether_its_time_budget_cut_anything() {
        let log = r#"{"v": 1, "kind": "listening", "socket": "/w/archer.sock", "at": 1}
warning: a config warning, as text
{"v": 2, "kind": "job_finished", "job": 3, "outcome": {"state": "retry", "retry_at": 9, "error": "timeout"}, "summary": null, "at": 2}
{"v": 2, "kind": "job_finished", "job": 3, "outcome": {"state": "done"}, "summary": {"calls": 2, "out_of_time": {"calls": 3, "whole_change": false}}, "at": 3}
{"v": 2, "kind": "job_finished", "job": 4, "outcome": {"state": "done"}, "summary": {"calls": 6}, "at": 4}
"#;

        assert_eq!(reported_out_of_time(log, "3"), Some(true));
        assert_eq!(reported_out_of_time(log, "4"), Some(false));
        assert_eq!(reported_out_of_time(log, "5"), None, "not printed yet");
    }
}
