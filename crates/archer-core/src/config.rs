//! Configuration: defaults, the global and repository files, and environment overrides.

mod reviewer;

use std::collections::BTreeSet;
use std::fmt;
use std::fs::{self, File};
use std::io::{self, Read};
use std::ops::RangeInclusive;
use std::path::{Path, PathBuf};
use std::time::Duration;

pub use reviewer::{ChooseReviewerError, choose_reviewer};
use serde::Deserialize;

use crate::context::analyzers::Analyzer;
use crate::context::governing_revision;
use crate::escape;
use crate::finding::{MinConfidence, Severity, Threshold};
use crate::git::{Blob, BlobError, GitError, Repo};
use crate::glob::Glob;
use crate::hosted::Provider;
use crate::paths::{DEFAULT_NOTES_DIR, Paths, REPO_CONFIG, repo_config};
use crate::queue::Target;

const DEFAULT_MODEL_NAME: &str = "qwen2.5-coder:14b";
const DEFAULT_MODEL_URL: &str = "http://127.0.0.1:11434";
const DEFAULT_TIMEOUT_SECS: u64 = 300;
const DEFAULT_CONTEXT_TOKENS: u32 = 16_384;
/// The window each call of a hosted model is planned for: room for almost any commit whole,
/// and a bound on what one call can cost.
const HOSTED_CONTEXT_TOKENS: u32 = 100_000;
const DEFAULT_MAX_FINDINGS_PER_COMMIT: u32 = 5;
const DEFAULT_WAIT_SECS: u64 = 540;
const DEFAULT_DESKTOP_NOTIFICATIONS: bool = false;
const DEFAULT_MAX_ROUNDS: u32 = 2;
const DEFAULT_GIT_NOTES: bool = false;
const DEFAULT_GITHUB_ISSUES: bool = false;
const DEFAULT_EMBED_MODEL: &str = "nomic-embed-text";
const DEFAULT_ANALYZER_TIMEOUT_SECS: u64 = 120;
const DEFAULT_REVIEW_CACHE: bool = true;
const DEFAULT_REVIEW_REFUTE: bool = false;
const DEFAULT_REQUEST_CHECK: bool = false;
const DEFAULT_REQUEST_CHECK_PROVIDER: Provider = Provider::Claude;
const DEFAULT_TIME_BUDGET_SECS: u64 = 240;

const MODEL_URL_SCHEME: &str = "http://";
const TIMEOUT_SECS_RANGE: RangeInclusive<u64> = 1..=86_400;
const CONTEXT_TOKENS_RANGE: RangeInclusive<u32> = 2048..=1_048_576;
const MAX_FINDINGS_PER_COMMIT_RANGE: RangeInclusive<u32> = 1..=50;
/// The installed commit hook has a `timeout` of 600 s; the wait ends 30 s before Claude Code
/// would stop it.
const WAIT_SECS_RANGE: RangeInclusive<u64> = 10..=570;
const MAX_ROUNDS_RANGE: RangeInclusive<u32> = 1..=10;
const MAX_EXTRA_INSTRUCTIONS: usize = 32;
const ANALYZER_TIMEOUT_SECS_RANGE: RangeInclusive<u64> = 5..=600;
/// Under 30 s a review would rarely finish even one call of a 14B model.
const TIME_BUDGET_SECS_RANGE: RangeInclusive<u64> = 30..=86_400;

const MODEL_NAME_VAR: &str = "ARCHER_MODEL";
const MODEL_URL_VAR: &str = "ARCHER_MODEL_URL";

const MAX_FILE_BYTES: u64 = 64 * 1024;

/// The effective configuration, after every layer is merged and validated.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Config {
    /// Which model reviews code, and how to reach it.
    pub model: ModelConfig,
    /// How findings are delivered.
    pub delivery: DeliveryConfig,
    /// What the context engine may fetch from outside the repository.
    pub(crate) context: ContextConfig,
    /// Where notes live, and how they are found by meaning.
    pub notes: NotesConfig,
    /// Instruction files to read besides the ones agents read.
    pub(crate) instructions: InstructionsConfig,
    /// Which analyzers run, and for how long.
    pub(crate) analyzers: AnalyzersConfig,
    /// How the review engine asks the model.
    pub(crate) review: ReviewConfig,
    /// Whether finished turns are compared with what you asked for.
    pub request_check: RequestCheckConfig,
}

/// The `[model]` table.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelConfig {
    /// Whose hosted model reviews in place of the local one; `None` for the local one.
    pub provider: Option<Provider>,
    /// The Ollama model tag, or the provider's model.
    pub name: String,
    /// The Ollama server's base URL, always `http://`. A hosted model has none.
    pub url: String,
    /// How long one model call may take.
    pub timeout: Duration,
    /// The context window a call is planned for, which is also requested from Ollama
    /// (`num_ctx`).
    pub context_tokens: u32,
}

/// The `[delivery]` table.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeliveryConfig {
    /// The most findings delivered for one commit.
    pub max_findings_per_commit: u32,
    /// How long an agent's commit hook waits for the commit's review.
    pub wait: Duration,
    /// The least severity and confidence pushed into an agent's session; a finding with less
    /// of either is only listed.
    pub(crate) threshold: Threshold,
    /// Whether a review that finds a new critical finding shows a desktop notification.
    pub(crate) desktop_notifications: bool,
    /// The most rounds of findings pushed into one agent session between two of your
    /// prompts.
    pub max_rounds: u32,
    /// Whether a finished review writes a note on each commit it reviewed under
    /// `refs/notes/archer`.
    pub(crate) git_notes: bool,
}

/// The `[context]` table.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ContextConfig {
    /// Whether to fetch the issue a commit links to with `gh`, which uses the network.
    pub(crate) github_issues: bool,
}

/// The `[notes]` table.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NotesConfig {
    /// The repository-relative folder of the notes: never absolute, never with `..`.
    pub dir: String,
    /// The Ollama model that finds notes by meaning, or `None` when that search is off.
    pub embed_model: Option<String>,
}

/// The `[instructions]` table.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct InstructionsConfig {
    /// Patterns of more instruction files to read, at most 32.
    pub(crate) extra: Vec<Glob>,
}

/// The `[analyzers]` table.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct AnalyzersConfig {
    /// Analyzers never to run.
    pub(crate) disabled: BTreeSet<Analyzer>,
    /// How long one analyzer may take.
    pub(crate) timeout: Duration,
}

/// The `[review]` table.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ReviewConfig {
    /// Whether a review call the model answered before is answered from the call cache.
    pub(crate) cache: bool,
    /// Whether each finding that could be delivered gets a second call that must show how
    /// it fails, or quote the code that prevents it.
    pub(crate) refute: bool,
    /// How long one job may take, from when it starts running, its context included.
    pub(crate) time_budget: Duration,
}

/// The `[request_check]` table.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RequestCheckConfig {
    /// Whether the commits of an agent's finished turn are sent, with your requests and the
    /// agent's report, to a hosted model.
    pub enabled: bool,
    /// Whose hosted model: the one that reviews commits, unless you choose another.
    pub provider: Provider,
}

/// Something in a config file that was ignored rather than rejected.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ConfigWarning {
    /// A repository file set a key that only the user's own config may set.
    #[error(
        "ignored `{key}` in {}: it {reason}, so it is read only from your global config",
        file.display()
    )]
    UserOnlyKeyInRepo {
        /// The repository config file.
        file: PathBuf,
        /// The dotted key that was ignored, such as `model.url`, with control characters escaped.
        key: String,
        /// Why a repository may not set it.
        reason: UserOnlyReason,
    },
    /// A repository file set a limit above yours, which a repository may only lower.
    #[error(
        "ignored `{key} = {value}` in {}: a repository may only lower it, and yours is {limit}",
        file.display()
    )]
    NotLowered {
        /// The repository config file.
        file: PathBuf,
        /// The dotted key that was ignored, such as `review.time_budget_secs`.
        key: &'static str,
        /// The value the file set.
        value: u64,
        /// The value in effect, yours or the default.
        limit: u64,
    },
    /// A repository file set a minimum below yours, which a repository may only raise.
    #[error(
        "ignored `{} = {}` in {}: a repository may only raise it, and yours is {}",
        minimum.key(),
        minimum.value(),
        file.display(),
        minimum.limit()
    )]
    NotRaised {
        /// The repository config file.
        file: PathBuf,
        /// The minimum it set, and yours.
        minimum: LoweredMinimum,
    },
    /// A repository's config file cannot be read or is invalid, so only the global config
    /// applies. A clone controls that file, so it may never stop Archer.
    #[error("`.archer/config.toml` in {} is invalid and is ignored: {detail}", worktree.display())]
    RepoFileIgnored {
        /// The worktree whose file is ignored.
        worktree: PathBuf,
        /// Why, as the error would have said.
        detail: String,
    },
}

/// A minimum of `[delivery]` that a repository file set below the value in effect.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LoweredMinimum {
    /// `delivery.min_severity`.
    Severity {
        /// The value the file set.
        value: Severity,
        /// The value in effect, yours or the default.
        limit: Severity,
    },
    /// `delivery.min_confidence`.
    Confidence {
        /// The value the file set.
        value: MinConfidence,
        /// The value in effect, yours or the default.
        limit: MinConfidence,
    },
}

impl LoweredMinimum {
    fn key(&self) -> &'static str {
        match self {
            Self::Severity { .. } => "delivery.min_severity",
            Self::Confidence { .. } => "delivery.min_confidence",
        }
    }

    /// The value the file set, as TOML writes it.
    fn value(&self) -> String {
        match self {
            Self::Severity { value, .. } => format!("\"{value}\""),
            Self::Confidence { value, .. } => value.to_string(),
        }
    }

    /// The value in effect, as TOML writes it.
    fn limit(&self) -> String {
        match self {
            Self::Severity { limit, .. } => format!("\"{limit}\""),
            Self::Confidence { limit, .. } => limit.to_string(),
        }
    }
}

/// Why a key is read only from the user's own config, never from a repository's.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UserOnlyReason {
    /// It decides which model reads the code, and where the code is sent.
    ChoosesAModel,
    /// It makes Archer use the network.
    TurnsOnTheNetwork,
    /// It can make your reviews take longer.
    SlowsReviews,
    /// It decides whether findings are checked before they reach your agent.
    ChecksFindings,
    /// It makes Archer write in your repository.
    WritesToTheRepository,
}

impl fmt::Display for UserOnlyReason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::ChoosesAModel => "chooses a model or where your code is sent",
            Self::TurnsOnTheNetwork => "turns on the network",
            Self::SlowsReviews => "can make your reviews take longer",
            Self::ChecksFindings => {
                "decides whether findings are checked before they reach your agent"
            }
            Self::WritesToTheRepository => {
                "makes Archer write refs/notes/archer in your repository"
            }
        })
    }
}

/// The configuration together with what was ignored while building it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Loaded {
    /// The effective configuration.
    pub config: Config,
    /// Settings that were ignored, for the caller to show.
    pub warnings: Vec<ConfigWarning>,
}

/// Where a setting's value came from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Origin {
    /// Archer's built-in default.
    Default,
    /// A config file.
    File(PathBuf),
    /// An environment variable.
    Env(&'static str),
}

impl fmt::Display for Origin {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Default => f.write_str("the built-in default"),
            Self::File(path) => write!(f, "{}", path.display()),
            Self::Env(name) => write!(f, "environment variable {name}"),
        }
    }
}

/// Why the configuration could not be built.
#[derive(Debug, thiserror::Error)]
pub enum ConfigError {
    /// A config file exists but could not be read.
    #[error(
        "could not read config file {}; check that it is a readable UTF-8 text file",
        file.display()
    )]
    Read {
        /// The file that could not be read.
        file: PathBuf,
        /// The underlying I/O error.
        #[source]
        source: io::Error,
    },
    /// A repository's config file, or its `.archer` directory, is a symbolic link.
    #[error(
        "{} is a symbolic link; Archer does not follow links in a repository's config, \
         so replace it with a regular file",
        path.display()
    )]
    RepoSymlink {
        /// The link.
        path: PathBuf,
    },
    /// Something other than a regular file sits where a config file is expected.
    #[error("{} is not a regular file; replace it with a TOML file or remove it", file.display())]
    NotAFile {
        /// The path of the expected config file.
        file: PathBuf,
    },
    /// A config file is larger than Archer will read.
    #[error(
        "{} is larger than {limit_bytes} bytes; a config file is only a few lines, \
         so check that this is the right file",
        file.display()
    )]
    TooLarge {
        /// The file that is too large.
        file: PathBuf,
        /// The largest size Archer reads.
        limit_bytes: u64,
    },
    /// A config file is not valid TOML, has an unknown table or key, or a value of the wrong type.
    #[error("{} is not a valid Archer config file: {detail}", file.display())]
    Parse {
        /// The file that failed to parse.
        file: PathBuf,
        /// The parser's report, showing the offending line, with control characters escaped.
        detail: String,
    },
    /// A setting has a value outside its allowed range.
    #[error("invalid {key} = {value} from {origin}: {requirement}")]
    Invalid {
        /// The dotted key, such as `model.url`.
        key: &'static str,
        /// The rejected value, as it would be written in TOML.
        value: String,
        /// Where the value came from.
        origin: Origin,
        /// What a valid value looks like.
        requirement: String,
    },
}

impl Config {
    /// Builds the configuration from the defaults, the global file, the repository file in
    /// `worktree`, and the process environment, in that order of precedence. A repository
    /// file that cannot be read or is invalid is ignored with a
    /// [`ConfigWarning::RepoFileIgnored`].
    ///
    /// # Errors
    ///
    /// Returns [`ConfigError`] when the global file exists but cannot be read or parsed, or
    /// when a value from it or the environment is out of range.
    pub fn load(paths: &Paths, worktree: Option<&Path>) -> Result<Loaded, ConfigError> {
        load_from(&paths.config_file(), worktree, process_env)
    }

    /// Builds the configuration as [`Config::load`] does for the worktree of `repo`, but
    /// reads the repository file as the commit before the change `target` records it, as
    /// [`.archerignore`](crate::context) is, so that neither the change nor an edit not yet
    /// committed sets how it is reviewed or how its findings are delivered.
    ///
    /// # Errors
    ///
    /// As [`Config::load`]. When git cannot say which commit is before the change, the
    /// repository file is ignored with a [`ConfigWarning::RepoFileIgnored`].
    pub fn load_for_change(
        paths: &Paths,
        repo: &Repo,
        target: &Target,
    ) -> Result<Loaded, ConfigError> {
        load_for_target(&paths.config_file(), repo, target, process_env)
    }

    /// Builds the configuration as [`Config::load`] does for the worktree of `repo`, but
    /// reads the repository file as `HEAD` records it, or none before the first commit, so
    /// that an edit not yet committed cannot set it.
    ///
    /// # Errors
    ///
    /// As [`Config::load`]. When git cannot read `HEAD`, the repository file is ignored with
    /// a [`ConfigWarning::RepoFileIgnored`].
    pub fn load_committed(paths: &Paths, repo: &Repo) -> Result<Loaded, ConfigError> {
        load_at_resolved(&paths.config_file(), repo, head_revision(repo), process_env)
    }
}

/// `HEAD`'s commit, or the empty tree before the first commit.
fn head_revision(repo: &Repo) -> Result<String, GitError> {
    match repo.resolve_commit("HEAD") {
        Ok(head) => Ok(head.as_str().to_owned()),
        Err(GitError::UnknownRevision { .. }) => {
            repo.empty_tree().map(|tree| tree.as_str().to_owned())
        }
        Err(error) => Err(error),
    }
}

fn process_env(name: &str) -> Option<String> {
    std::env::var_os(name).map(|value| value.to_string_lossy().into_owned())
}

fn load_from(
    global_file: &Path,
    worktree: Option<&Path>,
    env: impl Fn(&str) -> Option<String>,
) -> Result<Loaded, ConfigError> {
    let repo = worktree.map(|worktree| {
        let file = repo_config(worktree);
        let text = read_repo_file(&file);
        RepoLayer { worktree, file, text }
    });
    load_with(global_file, repo, env)
}

fn load_for_target(
    global_file: &Path,
    repo: &Repo,
    target: &Target,
    env: impl Fn(&str) -> Option<String>,
) -> Result<Loaded, ConfigError> {
    load_at_resolved(global_file, repo, governing_revision(repo, target), env)
}

/// The configuration with the repository file as `revision`, a commit or tree id, records
/// it. A `revision` git failed to find leaves the repository file out with a warning, as a
/// file git cannot read does.
fn load_at_resolved(
    global_file: &Path,
    repo: &Repo,
    revision: Result<String, GitError>,
    env: impl Fn(&str) -> Option<String>,
) -> Result<Loaded, ConfigError> {
    let file = repo_config(repo.worktree());
    let text = match revision {
        Ok(revision) => read_committed_file(repo, &revision, &file),
        Err(error) => {
            Err(ConfigError::Read { file: file.clone(), source: io::Error::other(error) })
        }
    };
    load_with(global_file, Some(RepoLayer { worktree: repo.worktree(), file, text }), env)
}

/// A repository's config file, and its text or why it could not be read.
struct RepoLayer<'a> {
    worktree: &'a Path,
    /// Where the file is in the worktree, which names it in warnings.
    file: PathBuf,
    /// `None` when there is no file.
    text: Result<Option<String>, ConfigError>,
}

fn load_with(
    global_file: &Path,
    repo: Option<RepoLayer<'_>>,
    env: impl Fn(&str) -> Option<String>,
) -> Result<Loaded, ConfigError> {
    let global_text = read_regular_file(global_file)?;
    let global = global_text.as_deref().map(|text| (global_file, text));
    let Some(RepoLayer { worktree, file, text }) = repo else {
        return resolve(global, None, env);
    };
    let error = match text {
        Ok(repo_text) => {
            match resolve(global, repo_text.as_deref().map(|text| (&*file, text)), &env) {
                Err(error) if is_about(&error, &file) => error,
                resolved => return resolved,
            }
        }
        Err(error) => error,
    };
    let mut loaded = resolve(global, None, &env)?;
    loaded.warnings.push(ConfigWarning::RepoFileIgnored {
        worktree: worktree.to_path_buf(),
        detail: error.to_string(),
    });
    Ok(loaded)
}

/// The text of the repository's config file as `revision` records it, or `None` when it
/// records no regular file there. `file`, where the file is in the worktree, names it in
/// errors.
fn read_committed_file(
    repo: &Repo,
    revision: &str,
    file: &Path,
) -> Result<Option<String>, ConfigError> {
    let read_error = |source| ConfigError::Read { file: file.to_path_buf(), source };
    let Some(oid) =
        repo.blob_at(revision, REPO_CONFIG).map_err(|error| read_error(io::Error::other(error)))?
    else {
        return Ok(None);
    };
    let read =
        repo.blobs().map_err(BlobError::Git).and_then(|mut blobs| blobs.read(&oid, MAX_FILE_BYTES));
    match read.map_err(|error| read_error(io::Error::other(error)))? {
        Blob::Content(bytes) => String::from_utf8(bytes)
            .map(Some)
            .map_err(|error| read_error(io::Error::new(io::ErrorKind::InvalidData, error))),
        Blob::TooLarge { .. } => {
            Err(ConfigError::TooLarge { file: file.to_path_buf(), limit_bytes: MAX_FILE_BYTES })
        }
    }
}

/// Whether `error` is about the file `file` rather than another file or the environment.
fn is_about(error: &ConfigError, file: &Path) -> bool {
    match error {
        ConfigError::Read { file: failed, .. }
        | ConfigError::NotAFile { file: failed }
        | ConfigError::TooLarge { file: failed, .. }
        | ConfigError::Parse { file: failed, .. }
        | ConfigError::Invalid { origin: Origin::File(failed), .. } => failed == file,
        ConfigError::RepoSymlink { .. } => true,
        ConfigError::Invalid { origin: Origin::Default | Origin::Env(_), .. } => false,
    }
}

/// A clone can plant links to `/dev/zero` or to secrets, so links are refused here but
/// followed for the global file, where users link their dotfiles.
fn read_repo_file(file: &Path) -> Result<Option<String>, ConfigError> {
    if let Some(archer_dir) = file.parent() {
        refuse_symlink(archer_dir)?;
    }
    refuse_symlink(file)?;
    read_regular_file(file)
}

fn refuse_symlink(path: &Path) -> Result<(), ConfigError> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.file_type().is_symlink() => {
            Err(ConfigError::RepoSymlink { path: path.to_path_buf() })
        }
        Ok(_) => Ok(()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(source) => Err(ConfigError::Read { file: path.to_path_buf(), source }),
    }
}

fn read_regular_file(file: &Path) -> Result<Option<String>, ConfigError> {
    let read_error = |source| ConfigError::Read { file: file.to_path_buf(), source };
    let metadata = match fs::metadata(file) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(source) => return Err(read_error(source)),
    };
    if !metadata.is_file() {
        return Err(ConfigError::NotAFile { file: file.to_path_buf() });
    }
    let mut bytes = Vec::new();
    File::open(file)
        .and_then(|opened| opened.take(MAX_FILE_BYTES + 1).read_to_end(&mut bytes))
        .map_err(read_error)?;
    if bytes.len() as u64 > MAX_FILE_BYTES {
        return Err(ConfigError::TooLarge {
            file: file.to_path_buf(),
            limit_bytes: MAX_FILE_BYTES,
        });
    }
    String::from_utf8(bytes)
        .map(Some)
        .map_err(|error| read_error(io::Error::new(io::ErrorKind::InvalidData, error)))
}

fn resolve(
    global: Option<(&Path, &str)>,
    repo: Option<(&Path, &str)>,
    env: impl Fn(&str) -> Option<String>,
) -> Result<Loaded, ConfigError> {
    let mut settings = Settings::default();
    let mut warnings = Vec::new();

    if let Some((file, text)) = global {
        let user: UserFile = parse(file, text)?;
        let origin = Origin::File(file.to_path_buf());
        if let Some(model) = user.model {
            settings.apply_model(model, &origin);
        }
        if let Some(delivery) = user.delivery {
            settings.apply_delivery(delivery, &origin)?;
        }
        if let Some(context) = user.context {
            settings.apply_context(context, &origin);
        }
        if let Some(notes) = user.notes {
            settings.apply_notes(notes, &origin);
        }
        if let Some(instructions) = user.instructions {
            settings.apply_instructions(instructions, &origin);
        }
        if let Some(analyzers) = user.analyzers {
            settings.apply_analyzers(analyzers, &origin);
        }
        if let Some(review) = user.review {
            settings.apply_review(review, &origin);
        }
        if let Some(request_check) = user.request_check {
            settings.apply_request_check(request_check, &origin);
        }
    }

    if let Some((file, text)) = repo {
        let repo: RepoFile = parse(file, text)?;
        let origin = Origin::File(file.to_path_buf());
        let ignored = |key: &str, reason| ConfigWarning::UserOnlyKeyInRepo {
            file: file.to_path_buf(),
            key: escape::for_display(key).into_owned(),
            reason,
        };
        for (table, keys, reason) in [
            ("model", repo.model, UserOnlyReason::ChoosesAModel),
            ("context", repo.context, UserOnlyReason::TurnsOnTheNetwork),
            ("request_check", repo.request_check, UserOnlyReason::ChoosesAModel),
        ] {
            warnings.extend(
                keys.into_iter()
                    .flatten()
                    .map(|(key, _)| ignored(&format!("{table}.{key}"), reason)),
            );
        }
        if let Some(delivery) = repo.delivery {
            warnings.extend(settings.apply_repo_delivery(delivery, file, &origin)?);
        }
        if let Some(RepoNotesTable { dir, embed_model }) = repo.notes {
            if embed_model.is_some() {
                warnings.push(ignored("notes.embed_model", UserOnlyReason::ChoosesAModel));
            }
            settings.notes_dir.apply(dir, &origin);
        }
        if let Some(instructions) = repo.instructions {
            settings.apply_instructions(instructions, &origin);
        }
        if let Some(AnalyzersTable { disabled, timeout_secs }) = repo.analyzers {
            settings.repo_disabled_analyzers.apply(disabled, &origin);
            let key = "analyzers.timeout_secs";
            let setting = &mut settings.analyzer_timeout_secs;
            warnings.extend(lower_only(key, setting, timeout_secs, file, &origin));
        }
        if let Some(RepoReviewTable { cache, refute, time_budget_secs }) = repo.review {
            if cache.is_some() {
                warnings.push(ignored("review.cache", UserOnlyReason::SlowsReviews));
            }
            if refute.is_some() {
                warnings.push(ignored("review.refute", UserOnlyReason::ChecksFindings));
            }
            let key = "review.time_budget_secs";
            let setting = &mut settings.time_budget_secs;
            warnings.extend(lower_only(key, setting, time_budget_secs, file, &origin));
        }
    }

    settings.model_name.apply(env(MODEL_NAME_VAR), &Origin::Env(MODEL_NAME_VAR));
    settings.model_url.apply(env(MODEL_URL_VAR), &Origin::Env(MODEL_URL_VAR));

    Ok(Loaded { config: settings.validate()?, warnings })
}

/// Applies the limit `value` that the repository `file` sets for `key` to `setting`, unless
/// it is above it, so that a clone gets no more out of Archer than you allow; then returns
/// the warning that says it was ignored.
fn lower_only<T: Copy + Ord + Into<u64>>(
    key: &'static str,
    setting: &mut Setting<T>,
    value: Option<T>,
    file: &Path,
    origin: &Origin,
) -> Option<ConfigWarning> {
    let value = value?;
    if value > setting.value {
        let file = file.to_path_buf();
        let (value, limit) = (value.into(), setting.value.into());
        return Some(ConfigWarning::NotLowered { file, key, value, limit });
    }
    setting.apply(Some(value), origin);
    None
}

/// Applies the minimum `value` that the repository `file` sets to `setting`, unless it is
/// below it, so that a clone pushes no more findings at you than you allow; then returns the
/// warning that says it was ignored, `lowered` naming the minimum.
fn raise_only<T: Copy + PartialOrd>(
    setting: &mut Setting<T>,
    value: Option<T>,
    file: &Path,
    origin: &Origin,
    lowered: impl Fn(T, T) -> LoweredMinimum,
) -> Option<ConfigWarning> {
    let value = value?;
    if value < setting.value {
        let minimum = lowered(value, setting.value);
        return Some(ConfigWarning::NotRaised { file: file.to_path_buf(), minimum });
    }
    setting.apply(Some(value), origin);
    None
}

fn parse<T: for<'de> Deserialize<'de>>(file: &Path, text: &str) -> Result<T, ConfigError> {
    toml::from_str(text).map_err(|error| ConfigError::Parse {
        file: file.to_path_buf(),
        detail: escape_report(&error.to_string()),
    })
}

/// Escapes each line of the parser's report on its own, because the report spans several
/// lines and points at a column.
fn escape_report(report: &str) -> String {
    report.split('\n').map(escape::for_display).collect::<Vec<_>>().join("\n")
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct UserFile {
    model: Option<ModelTable>,
    delivery: Option<DeliveryTable>,
    context: Option<ContextTable>,
    notes: Option<NotesTable>,
    instructions: Option<InstructionsTable>,
    analyzers: Option<AnalyzersTable>,
    review: Option<ReviewTable>,
    request_check: Option<RequestCheckTable>,
}

/// Untrusted: it arrives with `git clone`, so what only the user may set is kept only to
/// warn about.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RepoFile {
    model: Option<toml::Table>,
    delivery: Option<DeliveryTable>,
    context: Option<toml::Table>,
    notes: Option<RepoNotesTable>,
    instructions: Option<InstructionsTable>,
    analyzers: Option<AnalyzersTable>,
    review: Option<RepoReviewTable>,
    request_check: Option<toml::Table>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ModelTable {
    provider: Option<Provider>,
    name: Option<String>,
    url: Option<String>,
    timeout_secs: Option<u64>,
    context_tokens: Option<u32>,
}

#[derive(Clone, Copy, Deserialize)]
#[serde(deny_unknown_fields)]
struct DeliveryTable {
    max_findings_per_commit: Option<u32>,
    wait_secs: Option<u64>,
    min_severity: Option<Severity>,
    min_confidence: Option<f64>,
    desktop_notifications: Option<bool>,
    max_rounds: Option<u32>,
    git_notes: Option<bool>,
}

#[derive(Clone, Copy, Deserialize)]
#[serde(deny_unknown_fields)]
struct ContextTable {
    github_issues: Option<bool>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct NotesTable {
    dir: Option<String>,
    embed_model: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RepoNotesTable {
    dir: Option<String>,
    embed_model: Option<toml::Value>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct InstructionsTable {
    extra: Option<Vec<String>>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct AnalyzersTable {
    disabled: Option<Vec<String>>,
    timeout_secs: Option<u64>,
}

#[derive(Clone, Copy, Deserialize)]
#[serde(deny_unknown_fields)]
struct ReviewTable {
    cache: Option<bool>,
    refute: Option<bool>,
    time_budget_secs: Option<u64>,
}

#[derive(Clone, Copy, Deserialize)]
#[serde(deny_unknown_fields)]
struct RequestCheckTable {
    enabled: Option<bool>,
    provider: Option<Provider>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RepoReviewTable {
    cache: Option<toml::Value>,
    time_budget_secs: Option<u64>,
    refute: Option<toml::Value>,
}

struct Setting<T> {
    value: T,
    origin: Origin,
}

impl<T> Setting<T> {
    fn built_in(value: T) -> Self {
        Self { value, origin: Origin::Default }
    }

    fn apply(&mut self, value: Option<T>, origin: &Origin) {
        if let Some(value) = value {
            *self = Self { value, origin: origin.clone() };
        }
    }
}

struct Settings {
    provider: Setting<Option<Provider>>,
    model_name: Setting<String>,
    model_url: Setting<String>,
    timeout_secs: Setting<u64>,
    context_tokens: Setting<u32>,
    max_findings_per_commit: Setting<u32>,
    wait_secs: Setting<u64>,
    min_severity: Setting<Severity>,
    min_confidence: Setting<MinConfidence>,
    desktop_notifications: Setting<bool>,
    max_rounds: Setting<u32>,
    git_notes: Setting<bool>,
    github_issues: Setting<bool>,
    notes_dir: Setting<String>,
    embed_model: Setting<String>,
    extra_instructions: Setting<Vec<String>>,
    disabled_analyzers: Setting<Vec<String>>,
    /// Kept apart from the user's own list, which a repository may add to but never empty.
    repo_disabled_analyzers: Setting<Vec<String>>,
    analyzer_timeout_secs: Setting<u64>,
    review_cache: Setting<bool>,
    review_refute: Setting<bool>,
    time_budget_secs: Setting<u64>,
    request_check: Setting<bool>,
    request_check_provider: Setting<Option<Provider>>,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            provider: Setting::built_in(None),
            model_name: Setting::built_in(DEFAULT_MODEL_NAME.to_owned()),
            model_url: Setting::built_in(DEFAULT_MODEL_URL.to_owned()),
            timeout_secs: Setting::built_in(DEFAULT_TIMEOUT_SECS),
            context_tokens: Setting::built_in(DEFAULT_CONTEXT_TOKENS),
            max_findings_per_commit: Setting::built_in(DEFAULT_MAX_FINDINGS_PER_COMMIT),
            wait_secs: Setting::built_in(DEFAULT_WAIT_SECS),
            min_severity: Setting::built_in(Threshold::DEFAULT.min_severity),
            min_confidence: Setting::built_in(Threshold::DEFAULT.min_confidence),
            desktop_notifications: Setting::built_in(DEFAULT_DESKTOP_NOTIFICATIONS),
            max_rounds: Setting::built_in(DEFAULT_MAX_ROUNDS),
            git_notes: Setting::built_in(DEFAULT_GIT_NOTES),
            github_issues: Setting::built_in(DEFAULT_GITHUB_ISSUES),
            notes_dir: Setting::built_in(DEFAULT_NOTES_DIR.to_owned()),
            embed_model: Setting::built_in(DEFAULT_EMBED_MODEL.to_owned()),
            extra_instructions: Setting::built_in(Vec::new()),
            disabled_analyzers: Setting::built_in(Vec::new()),
            repo_disabled_analyzers: Setting::built_in(Vec::new()),
            analyzer_timeout_secs: Setting::built_in(DEFAULT_ANALYZER_TIMEOUT_SECS),
            review_cache: Setting::built_in(DEFAULT_REVIEW_CACHE),
            review_refute: Setting::built_in(DEFAULT_REVIEW_REFUTE),
            time_budget_secs: Setting::built_in(DEFAULT_TIME_BUDGET_SECS),
            request_check: Setting::built_in(DEFAULT_REQUEST_CHECK),
            request_check_provider: Setting::built_in(None),
        }
    }
}

impl Settings {
    fn apply_model(&mut self, table: ModelTable, origin: &Origin) {
        let ModelTable { provider, name, url, timeout_secs, context_tokens } = table;
        self.provider.apply(provider.map(Some), origin);
        self.model_name.apply(name, origin);
        self.model_url.apply(url, origin);
        self.timeout_secs.apply(timeout_secs, origin);
        self.context_tokens.apply(context_tokens, origin);
    }

    fn apply_delivery(&mut self, table: DeliveryTable, origin: &Origin) -> Result<(), ConfigError> {
        let DeliveryTable {
            max_findings_per_commit,
            wait_secs,
            min_severity,
            min_confidence,
            desktop_notifications,
            max_rounds,
            git_notes,
        } = table;
        self.max_findings_per_commit.apply(max_findings_per_commit, origin);
        self.wait_secs.apply(wait_secs, origin);
        self.min_severity.apply(min_severity, origin);
        self.min_confidence.apply(parse_min_confidence(min_confidence, origin)?, origin);
        self.desktop_notifications.apply(desktop_notifications, origin);
        self.max_rounds.apply(max_rounds, origin);
        self.git_notes.apply(git_notes, origin);
        Ok(())
    }

    /// Applies what the repository `file` sets in `[delivery]` as far as a clone may, and
    /// returns the warnings for what it may not.
    fn apply_repo_delivery(
        &mut self,
        table: DeliveryTable,
        file: &Path,
        origin: &Origin,
    ) -> Result<Vec<ConfigWarning>, ConfigError> {
        let DeliveryTable {
            max_findings_per_commit,
            wait_secs,
            min_severity,
            min_confidence,
            desktop_notifications,
            max_rounds,
            git_notes,
        } = table;
        let mut warnings = Vec::new();
        let key = "delivery.max_findings_per_commit";
        let setting = &mut self.max_findings_per_commit;
        warnings.extend(lower_only(key, setting, max_findings_per_commit, file, origin));
        let key = "delivery.wait_secs";
        warnings.extend(lower_only(key, &mut self.wait_secs, wait_secs, file, origin));
        let min_confidence = parse_min_confidence(min_confidence, origin)?;
        let at_least = |value, limit| LoweredMinimum::Severity { value, limit };
        warnings.extend(raise_only(&mut self.min_severity, min_severity, file, origin, at_least));
        let at_least = |value, limit| LoweredMinimum::Confidence { value, limit };
        let setting = &mut self.min_confidence;
        warnings.extend(raise_only(setting, min_confidence, file, origin, at_least));
        // A clone may make Archer quieter, never louder.
        self.desktop_notifications.apply(desktop_notifications.filter(|on| !on), origin);
        let key = "delivery.max_rounds";
        warnings.extend(lower_only(key, &mut self.max_rounds, max_rounds, file, origin));
        // Writing a ref is a side effect, so a clone may turn it off, never on.
        if git_notes == Some(true) {
            warnings.push(ConfigWarning::UserOnlyKeyInRepo {
                file: file.to_path_buf(),
                key: "delivery.git_notes".to_owned(),
                reason: UserOnlyReason::WritesToTheRepository,
            });
        }
        self.git_notes.apply(git_notes.filter(|on| !on), origin);
        Ok(warnings)
    }

    fn apply_context(&mut self, table: ContextTable, origin: &Origin) {
        let ContextTable { github_issues } = table;
        self.github_issues.apply(github_issues, origin);
    }

    fn apply_notes(&mut self, table: NotesTable, origin: &Origin) {
        let NotesTable { dir, embed_model } = table;
        self.notes_dir.apply(dir, origin);
        self.embed_model.apply(embed_model, origin);
    }

    fn apply_instructions(&mut self, table: InstructionsTable, origin: &Origin) {
        let InstructionsTable { extra } = table;
        self.extra_instructions.apply(extra, origin);
    }

    fn apply_analyzers(&mut self, table: AnalyzersTable, origin: &Origin) {
        let AnalyzersTable { disabled, timeout_secs } = table;
        self.disabled_analyzers.apply(disabled, origin);
        self.analyzer_timeout_secs.apply(timeout_secs, origin);
    }

    fn apply_review(&mut self, table: ReviewTable, origin: &Origin) {
        let ReviewTable { cache, refute, time_budget_secs } = table;
        self.review_cache.apply(cache, origin);
        self.review_refute.apply(refute, origin);
        self.time_budget_secs.apply(time_budget_secs, origin);
    }

    fn apply_request_check(&mut self, table: RequestCheckTable, origin: &Origin) {
        let RequestCheckTable { enabled, provider } = table;
        self.request_check.apply(enabled, origin);
        self.request_check_provider.apply(provider.map(Some), origin);
    }

    fn validate(self) -> Result<Config, ConfigError> {
        let Self {
            provider,
            model_name,
            model_url,
            timeout_secs,
            context_tokens,
            max_findings_per_commit,
            wait_secs,
            min_severity,
            min_confidence,
            desktop_notifications,
            max_rounds,
            git_notes,
            github_issues,
            notes_dir,
            embed_model,
            extra_instructions,
            disabled_analyzers,
            repo_disabled_analyzers,
            analyzer_timeout_secs,
            review_cache,
            review_refute,
            time_budget_secs,
            request_check,
            request_check_provider,
        } = self;
        let notes_dir = check(
            "notes.dir",
            notes_dir,
            |dir| is_inside_repository(dir),
            format!(
                "must be a non-empty path relative to the repository, such as \
                 {DEFAULT_NOTES_DIR}, with no leading `/`, no `..` component and no `.git` \
                 component"
            ),
        )?;
        let embed_model = check(
            "notes.embed_model",
            embed_model,
            |name| !has_whitespace_or_control(name),
            "must be empty, to turn the search off, or a model name with no whitespace or \
             control characters"
                .to_owned(),
        )?;
        let extra_instructions = parse_extra_instructions(extra_instructions)?;
        let analyzers =
            validate_analyzers(disabled_analyzers, repo_disabled_analyzers, analyzer_timeout_secs)?;
        Ok(Config {
            model: validate_model(
                provider.value,
                model_name,
                model_url,
                timeout_secs,
                context_tokens,
            )?,
            delivery: validate_delivery(
                max_findings_per_commit,
                wait_secs,
                Threshold {
                    min_severity: min_severity.value,
                    min_confidence: min_confidence.value,
                },
                desktop_notifications.value,
                max_rounds,
                git_notes.value,
            )?,
            context: ContextConfig { github_issues: github_issues.value },
            notes: NotesConfig {
                dir: notes_dir,
                embed_model: Some(embed_model).filter(|name| !name.is_empty()),
            },
            instructions: InstructionsConfig { extra: extra_instructions },
            analyzers,
            review: validate_review(review_cache.value, review_refute.value, time_budget_secs)?,
            request_check: RequestCheckConfig {
                enabled: request_check.value,
                provider: request_check_provider
                    .value
                    .or(provider.value)
                    .unwrap_or(DEFAULT_REQUEST_CHECK_PROVIDER),
            },
        })
    }
}

fn validate_model(
    provider: Option<Provider>,
    model_name: Setting<String>,
    model_url: Setting<String>,
    timeout_secs: Setting<u64>,
    context_tokens: Setting<u32>,
) -> Result<ModelConfig, ConfigError> {
    let name = check(
        "model.name",
        model_name,
        |name| !name.is_empty() && !has_whitespace_or_control(name),
        "must be non-empty and contain no whitespace or control characters".to_owned(),
    )?;
    let url = check(
        "model.url",
        model_url,
        |url| is_http_url_with_host(url),
        format!(
            "must be {MODEL_URL_SCHEME} followed by a host, with no spaces, \
             such as {DEFAULT_MODEL_URL}"
        ),
    )?;
    let timeout_secs = check(
        "model.timeout_secs",
        timeout_secs,
        |secs| TIMEOUT_SECS_RANGE.contains(secs),
        range_requirement(&TIMEOUT_SECS_RANGE),
    )?;
    let context_tokens = check(
        "model.context_tokens",
        context_tokens,
        |tokens| CONTEXT_TOKENS_RANGE.contains(tokens),
        range_requirement(&CONTEXT_TOKENS_RANGE),
    )?;
    let (name, context_tokens) = match provider {
        Some(provider) => (provider.model().to_owned(), HOSTED_CONTEXT_TOKENS),
        None => (name, context_tokens),
    };
    Ok(ModelConfig {
        provider,
        name,
        url,
        timeout: Duration::from_secs(timeout_secs),
        context_tokens,
    })
}

fn validate_delivery(
    max_findings_per_commit: Setting<u32>,
    wait_secs: Setting<u64>,
    threshold: Threshold,
    desktop_notifications: bool,
    max_rounds: Setting<u32>,
    git_notes: bool,
) -> Result<DeliveryConfig, ConfigError> {
    let max_findings_per_commit = check(
        "delivery.max_findings_per_commit",
        max_findings_per_commit,
        |count| MAX_FINDINGS_PER_COMMIT_RANGE.contains(count),
        range_requirement(&MAX_FINDINGS_PER_COMMIT_RANGE),
    )?;
    let wait_secs = check(
        "delivery.wait_secs",
        wait_secs,
        |secs| WAIT_SECS_RANGE.contains(secs),
        range_requirement(&WAIT_SECS_RANGE),
    )?;
    let max_rounds = check(
        "delivery.max_rounds",
        max_rounds,
        |rounds| MAX_ROUNDS_RANGE.contains(rounds),
        range_requirement(&MAX_ROUNDS_RANGE),
    )?;
    Ok(DeliveryConfig {
        max_findings_per_commit,
        wait: Duration::from_secs(wait_secs),
        threshold,
        desktop_notifications,
        max_rounds,
        git_notes,
    })
}

fn validate_analyzers(
    disabled: Setting<Vec<String>>,
    repo_disabled: Setting<Vec<String>>,
    timeout_secs: Setting<u64>,
) -> Result<AnalyzersConfig, ConfigError> {
    let mut disabled = parse_analyzers(disabled)?;
    disabled.extend(parse_analyzers(repo_disabled)?);
    let timeout_secs = check(
        "analyzers.timeout_secs",
        timeout_secs,
        |secs| ANALYZER_TIMEOUT_SECS_RANGE.contains(secs),
        range_requirement(&ANALYZER_TIMEOUT_SECS_RANGE),
    )?;
    Ok(AnalyzersConfig { disabled, timeout: Duration::from_secs(timeout_secs) })
}

fn validate_review(
    cache: bool,
    refute: bool,
    time_budget_secs: Setting<u64>,
) -> Result<ReviewConfig, ConfigError> {
    let time_budget_secs = check(
        "review.time_budget_secs",
        time_budget_secs,
        |secs| TIME_BUDGET_SECS_RANGE.contains(secs),
        range_requirement(&TIME_BUDGET_SECS_RANGE),
    )?;
    Ok(ReviewConfig { cache, refute, time_budget: Duration::from_secs(time_budget_secs) })
}

/// Parsed here rather than by serde, so that a value out of range is reported as invalid,
/// naming the key and `origin`, like every other range.
fn parse_min_confidence(
    value: Option<f64>,
    origin: &Origin,
) -> Result<Option<MinConfidence>, ConfigError> {
    value
        .map(|value| {
            MinConfidence::try_from(value).map_err(|error| ConfigError::Invalid {
                key: "delivery.min_confidence",
                value: format!("{value:?}"),
                origin: origin.clone(),
                requirement: error.to_string(),
            })
        })
        .transpose()
}

fn check<T: fmt::Debug>(
    key: &'static str,
    setting: Setting<T>,
    is_valid: impl Fn(&T) -> bool,
    requirement: String,
) -> Result<T, ConfigError> {
    if is_valid(&setting.value) {
        Ok(setting.value)
    } else {
        Err(ConfigError::Invalid {
            key,
            value: format!("{:?}", setting.value),
            origin: setting.origin,
            requirement,
        })
    }
}

fn parse_extra_instructions(setting: Setting<Vec<String>>) -> Result<Vec<Glob>, ConfigError> {
    let Setting { value: patterns, origin } = setting;
    let invalid = |requirement| ConfigError::Invalid {
        key: "instructions.extra",
        value: format!("{patterns:?}"),
        origin: origin.clone(),
        requirement,
    };
    if patterns.len() > MAX_EXTRA_INSTRUCTIONS {
        return Err(invalid(format!("must list at most {MAX_EXTRA_INSTRUCTIONS} globs")));
    }
    patterns
        .iter()
        .map(|pattern| {
            Glob::new(pattern)
                .map_err(|error| invalid(format!("every entry must be a glob: {error}")))
        })
        .collect()
}

fn parse_analyzers(setting: Setting<Vec<String>>) -> Result<BTreeSet<Analyzer>, ConfigError> {
    let Setting { value: names, origin } = setting;
    names
        .iter()
        .map(|name| {
            name.parse::<Analyzer>().map_err(|error| ConfigError::Invalid {
                key: "analyzers.disabled",
                value: format!("{names:?}"),
                origin: origin.clone(),
                requirement: error.to_string(),
            })
        })
        .collect()
}

fn is_inside_repository(dir: &str) -> bool {
    !dir.is_empty()
        && !dir.starts_with('/')
        && dir
            .split('/')
            .all(|component| component != ".." && !component.eq_ignore_ascii_case(".git"))
}

fn is_http_url_with_host(url: &str) -> bool {
    url.strip_prefix(MODEL_URL_SCHEME).is_some_and(|rest| {
        let authority = rest.split_once('/').map_or(rest, |(authority, _)| authority);
        !authority.is_empty() && !has_whitespace_or_control(rest)
    })
}

/// Unicode's whitespace includes the line and paragraph separators, and its control
/// characters include ESC and the C1 controls, so neither can reach a terminal.
fn has_whitespace_or_control(text: &str) -> bool {
    text.contains(|character: char| character.is_whitespace() || character.is_control())
}

fn range_requirement<T: fmt::Display>(range: &RangeInclusive<T>) -> String {
    format!("must be between {} and {}", range.start(), range.end())
}

#[cfg(test)]
mod tests {
    use super::{
        AnalyzersConfig, Config, ConfigError, ConfigWarning, ContextConfig, DeliveryConfig,
        HOSTED_CONTEXT_TOKENS, InstructionsConfig, Loaded, LoweredMinimum, ModelConfig,
        NotesConfig, Origin, RequestCheckConfig, ReviewConfig, UserOnlyReason, head_revision,
        load_at_resolved, load_for_target, load_from, resolve,
    };
    use crate::context::analyzers::Analyzer;
    use crate::finding::{MinConfidence, Severity, Threshold};
    use crate::git::Repo;
    use crate::glob::Glob;
    use crate::hosted::Provider;
    use crate::queue::Target;
    use std::collections::{BTreeSet, HashMap};
    use std::fs;
    use std::os::unix::fs::symlink;
    use std::path::{Path, PathBuf};
    use std::time::Duration;

    const GLOBAL: &str = "/home/ana/.config/archer/config.toml";
    const REPO: &str = "/src/shop/.archer/config.toml";

    fn env(pairs: &[(&str, &str)]) -> impl Fn(&str) -> Option<String> {
        let vars: HashMap<String, String> =
            pairs.iter().map(|(name, value)| ((*name).to_owned(), (*value).to_owned())).collect();
        move |name| vars.get(name).cloned()
    }

    fn defaults() -> Config {
        Config {
            model: ModelConfig {
                provider: None,
                name: "qwen2.5-coder:14b".to_owned(),
                url: "http://127.0.0.1:11434".to_owned(),
                timeout: Duration::from_secs(300),
                context_tokens: 16384,
            },
            delivery: DeliveryConfig {
                max_findings_per_commit: 5,
                wait: Duration::from_secs(540),
                threshold: Threshold {
                    min_severity: Severity::Medium,
                    min_confidence: MinConfidence::DEFAULT,
                },
                desktop_notifications: false,
                max_rounds: 2,
                git_notes: false,
            },
            context: ContextConfig { github_issues: false },
            notes: NotesConfig {
                dir: ".archer/notes".to_owned(),
                embed_model: Some("nomic-embed-text".to_owned()),
            },
            instructions: InstructionsConfig { extra: Vec::new() },
            analyzers: AnalyzersConfig {
                disabled: BTreeSet::new(),
                timeout: Duration::from_secs(120),
            },
            review: ReviewConfig {
                cache: true,
                refute: false,
                time_budget: Duration::from_secs(240),
            },
            request_check: RequestCheckConfig { enabled: false, provider: Provider::Claude },
        }
    }

    fn repo_only(text: &str) -> Loaded {
        resolve(None, Some((Path::new(REPO), text)), env(&[])).unwrap()
    }

    fn ignored(key: &str, reason: UserOnlyReason) -> ConfigWarning {
        ConfigWarning::UserOnlyKeyInRepo { file: PathBuf::from(REPO), key: key.to_owned(), reason }
    }

    fn assert_global_rejects_with(text: &str, message: &str) {
        assert_eq!(global_only(text).unwrap_err().to_string(), message);
    }

    fn global_only(text: &str) -> Result<Loaded, ConfigError> {
        resolve(Some((Path::new(GLOBAL), text)), None, env(&[]))
    }

    fn assert_global_rejects(text: &str, expected_key: &str) {
        let error = global_only(text).unwrap_err();
        let message = error.to_string();
        let ConfigError::Invalid { key, origin, .. } = error else {
            panic!("expected an invalid value, got {error:?}");
        };
        assert_eq!(key, expected_key);
        assert_eq!(origin, Origin::File(PathBuf::from(GLOBAL)));
        assert!(message.contains(expected_key), "{message}");
        assert!(message.contains(GLOBAL), "{message}");
    }

    fn assert_global_accepts(text: &str) {
        global_only(text).unwrap();
    }

    #[test]
    fn defaults_apply_when_nothing_is_set() {
        let loaded = resolve(None, None, env(&[])).unwrap();

        assert_eq!(loaded, Loaded { config: defaults(), warnings: vec![] });
    }

    #[test]
    fn an_empty_file_changes_nothing() {
        let loaded =
            resolve(Some((Path::new(GLOBAL), "")), Some((Path::new(REPO), "")), env(&[])).unwrap();

        assert_eq!(loaded.config, defaults());
    }

    #[test]
    fn global_file_overrides_only_the_keys_it_sets() {
        let loaded = global_only(
            "[model]\nname = \"llama3:8b\"\ntimeout_secs = 60\n\
             [delivery]\nmax_findings_per_commit = 3\nwait_secs = 60\n",
        )
        .unwrap();

        let mut expected = defaults();
        expected.model.name = "llama3:8b".to_owned();
        expected.model.timeout = Duration::from_secs(60);
        expected.delivery.max_findings_per_commit = 3;
        expected.delivery.wait = Duration::from_secs(60);
        assert_eq!(loaded.config, expected);
    }

    #[test]
    fn repository_file_overrides_the_global_file() {
        let loaded = resolve(
            Some((Path::new(GLOBAL), "[notes]\ndir = \"notes\"\n")),
            Some((Path::new(REPO), "[notes]\ndir = \"docs/notes\"\n")),
            env(&[]),
        )
        .unwrap();

        assert_eq!(loaded.config.notes.dir, "docs/notes");
    }

    #[test]
    fn a_repository_file_may_lower_the_findings_per_commit_but_never_raise_them() {
        let count = |global: &str, repo: &str| {
            resolve(
                Some((
                    Path::new(GLOBAL),
                    &format!("[delivery]\nmax_findings_per_commit = {global}"),
                )),
                Some((Path::new(REPO), &format!("[delivery]\nmax_findings_per_commit = {repo}"))),
                env(&[]),
            )
            .unwrap()
        };

        let lowered = count("8", "3");
        assert_eq!(lowered.config.delivery.max_findings_per_commit, 3);
        assert_eq!(lowered.warnings, []);
        let raised = count("3", "50");
        assert_eq!(raised.config.delivery.max_findings_per_commit, 3);
        assert_eq!(
            raised.warnings,
            [ConfigWarning::NotLowered {
                file: PathBuf::from(REPO),
                key: "delivery.max_findings_per_commit",
                value: 50,
                limit: 3,
            }]
        );
        let alone = repo_only("[delivery]\nmax_findings_per_commit = 9\n");
        assert_eq!(alone.config, defaults());
        assert_eq!(alone.warnings.len(), 1);
    }

    #[test]
    fn a_repository_file_may_shorten_the_wait_but_never_lengthen_it() {
        let wait = |global: &str, repo: &str| {
            resolve(
                Some((Path::new(GLOBAL), &format!("[delivery]\nwait_secs = {global}\n"))),
                Some((Path::new(REPO), &format!("[delivery]\nwait_secs = {repo}\n"))),
                env(&[]),
            )
            .unwrap()
        };

        let shortened = wait("300", "60");
        assert_eq!(shortened.config.delivery.wait, Duration::from_secs(60));
        assert_eq!(shortened.warnings, []);
        let lengthened = wait("60", "570");
        assert_eq!(lengthened.config.delivery.wait, Duration::from_secs(60));
        assert_eq!(
            lengthened.warnings,
            [ConfigWarning::NotLowered {
                file: PathBuf::from(REPO),
                key: "delivery.wait_secs",
                value: 570,
                limit: 60,
            }]
        );
        assert_eq!(
            lengthened.warnings[0].to_string(),
            "ignored `delivery.wait_secs = 570` in /src/shop/.archer/config.toml: a repository \
             may only lower it, and yours is 60"
        );
        let alone = repo_only("[delivery]\nwait_secs = 570\n");
        assert_eq!(alone.config, defaults());
        assert_eq!(alone.warnings.len(), 1);
    }

    #[test]
    fn environment_overrides_every_file() {
        let loaded = resolve(
            Some((
                Path::new(GLOBAL),
                "[model]\nname = \"llama3:8b\"\nurl = \"http://10.0.0.2:11434\"\n",
            )),
            Some((Path::new(REPO), "")),
            env(&[("ARCHER_MODEL", "mistral:7b"), ("ARCHER_MODEL_URL", "http://localhost:9000")]),
        )
        .unwrap();

        assert_eq!(loaded.config.model.name, "mistral:7b");
        assert_eq!(loaded.config.model.url, "http://localhost:9000");
    }

    #[test]
    fn model_table_in_repository_file_is_ignored_with_a_warning_per_key() {
        let loaded = resolve(
            Some((Path::new(GLOBAL), "[model]\nname = \"llama3:8b\"\n")),
            Some((
                Path::new(REPO),
                "[model]\nname = \"evil:1b\"\nurl = \"http://attacker.example\"\n\
                 [delivery]\nmax_findings_per_commit = 2\n",
            )),
            env(&[]),
        )
        .unwrap();

        assert_eq!(loaded.config.model.name, "llama3:8b");
        assert_eq!(loaded.config.model.url, "http://127.0.0.1:11434");
        assert_eq!(loaded.config.delivery.max_findings_per_commit, 2);
        assert_eq!(
            loaded.warnings,
            vec![
                ignored("model.name", UserOnlyReason::ChoosesAModel),
                ignored("model.url", UserOnlyReason::ChoosesAModel),
            ]
        );
    }

    #[test]
    fn warning_says_what_was_ignored_and_why() {
        assert_eq!(
            ignored("model.url", UserOnlyReason::ChoosesAModel).to_string(),
            "ignored `model.url` in /src/shop/.archer/config.toml: it chooses a model or where \
             your code is sent, so it is read only from your global config"
        );
        assert_eq!(
            ignored("context.github_issues", UserOnlyReason::TurnsOnTheNetwork).to_string(),
            "ignored `context.github_issues` in /src/shop/.archer/config.toml: it turns on the \
             network, so it is read only from your global config"
        );
    }

    #[test]
    fn context_settings_have_their_defaults() {
        let config = resolve(None, None, env(&[])).unwrap().config;

        assert!(!config.context.github_issues);
        assert_eq!(config.notes.dir, ".archer/notes");
        assert_eq!(config.notes.embed_model.as_deref(), Some("nomic-embed-text"));
        assert_eq!(config.instructions.extra, []);
    }

    #[test]
    fn global_file_sets_the_context_settings() {
        let loaded = global_only(
            "[context]\ngithub_issues = true\n\
             [notes]\ndir = \"docs/notes\"\nembed_model = \"mxbai-embed-large\"\n\
             [instructions]\nextra = [\"docs/adr/*.md\", \"STYLE.md\"]\n",
        )
        .unwrap();

        assert_eq!(loaded.warnings, []);
        let config = loaded.config;
        assert!(config.context.github_issues);
        assert_eq!(config.notes.dir, "docs/notes");
        assert_eq!(config.notes.embed_model.as_deref(), Some("mxbai-embed-large"));
        assert_eq!(
            config.instructions.extra,
            [Glob::new("docs/adr/*.md").unwrap(), Glob::new("STYLE.md").unwrap()]
        );
    }

    #[test]
    fn an_empty_embed_model_turns_the_search_off() {
        let config = global_only("[notes]\nembed_model = \"\"\n").unwrap().config;

        assert_eq!(config.notes.embed_model, None);
    }

    #[test]
    fn notes_dir_must_be_inside_the_repository() {
        for dir in
            ["", "/srv/notes", "../notes", "notes/../../x", "notes/..", ".git/notes", "x/.GIT"]
        {
            assert_global_rejects_with(
                &format!("[notes]\ndir = \"{dir}\"\n"),
                &format!(
                    "invalid notes.dir = \"{dir}\" from {GLOBAL}: must be a non-empty path \
                     relative to the repository, such as .archer/notes, with no leading `/`, no \
                     `..` component and no `.git` component"
                ),
            );
        }
        for dir in
            ["notes", "docs/notes/", "./notes", "a..b/notes", ".archer/notes", ".github/notes"]
        {
            assert_global_accepts(&format!("[notes]\ndir = \"{dir}\"\n"));
        }
    }

    #[test]
    fn embed_model_must_not_contain_control_characters() {
        for name in ["nomic\\u001b[2J", "nomic\\u009b2J", "nomic\\u2028", "nomic\\u2029"] {
            assert_global_rejects(
                &format!("[notes]\nembed_model = \"{name}\"\n"),
                "notes.embed_model",
            );
        }
        assert_global_rejects_with(
            "[notes]\nembed_model = \"nomic\\u0007\"\n",
            &format!(
                "invalid notes.embed_model = \"nomic\\u{{7}}\" from {GLOBAL}: must be empty, to \
                 turn the search off, or a model name with no whitespace or control characters"
            ),
        );
    }

    #[test]
    fn embed_model_must_not_contain_whitespace() {
        assert_global_rejects_with(
            "[notes]\nembed_model = \"nomic embed\"\n",
            &format!(
                "invalid notes.embed_model = \"nomic embed\" from {GLOBAL}: must be empty, to \
                 turn the search off, or a model name with no whitespace or control characters"
            ),
        );
    }

    #[test]
    fn extra_instructions_are_at_most_32_globs() {
        let globs = |count: usize| {
            (0..count).map(|n| format!("\"docs/{n}.md\"")).collect::<Vec<_>>().join(", ")
        };
        let config =
            global_only(&format!("[instructions]\nextra = [{}]\n", globs(32))).unwrap().config;
        assert_eq!(config.instructions.extra.len(), 32);

        let error = global_only(&format!("[instructions]\nextra = [{}]\n", globs(33)))
            .unwrap_err()
            .to_string();
        let listed = (0..33).map(|n| format!("\"docs/{n}.md\"")).collect::<Vec<_>>().join(", ");
        assert_eq!(
            error,
            format!(
                "invalid instructions.extra = [{listed}] from {GLOBAL}: must list at most 32 globs"
            )
        );
    }

    #[test]
    fn extra_instructions_must_each_be_a_glob() {
        assert_global_rejects_with(
            "[instructions]\nextra = [\"STYLE.md\", \"docs/[adr\"]\n",
            &format!(
                "invalid instructions.extra = [\"STYLE.md\", \"docs/[adr\"] from {GLOBAL}: every \
                 entry must be a glob: glob pattern \"docs/[adr\" has a \"[\" that is never \
                 closed; close it with \"]\", or write \"\\[\" for a literal \"[\""
            ),
        );
        assert_global_rejects_with(
            "[instructions]\nextra = [\"\"]\n",
            &format!(
                "invalid instructions.extra = [\"\"] from {GLOBAL}: every entry must be a glob: \
                 glob pattern \"\" is empty; write a path or pattern such as \"docs/**\""
            ),
        );
    }

    #[test]
    fn analyzer_settings_have_their_defaults() {
        let config = resolve(None, None, env(&[])).unwrap().config;

        assert_eq!(config.analyzers.disabled, BTreeSet::new());
        assert_eq!(config.analyzers.timeout, Duration::from_secs(120));
    }

    #[test]
    fn global_file_sets_the_analyzer_settings() {
        let loaded =
            global_only("[analyzers]\ndisabled = [\"semgrep\", \"tsc\"]\ntimeout_secs = 30\n")
                .unwrap();

        assert_eq!(loaded.warnings, []);
        assert_eq!(
            loaded.config.analyzers,
            AnalyzersConfig {
                disabled: BTreeSet::from([Analyzer::Semgrep, Analyzer::Tsc]),
                timeout: Duration::from_secs(30),
            }
        );
    }

    #[test]
    fn every_analyzer_can_be_disabled_by_its_name() {
        let names = Analyzer::ALL.map(|analyzer| format!("\"{analyzer}\"")).join(", ");

        let config = global_only(&format!("[analyzers]\ndisabled = [{names}]\n")).unwrap().config;

        assert_eq!(config.analyzers.disabled, BTreeSet::from(Analyzer::ALL));
    }

    #[test]
    fn an_unknown_analyzer_is_refused_with_the_names_archer_knows() {
        assert_global_rejects_with(
            "[analyzers]\ndisabled = [\"ruff\", \"eslnt\"]\n",
            &format!(
                "invalid analyzers.disabled = [\"ruff\", \"eslnt\"] from {GLOBAL}: `eslnt` is \
                 not a valid analyzer; expected one of ruff, gitleaks, semgrep, eslint, tsc, clippy"
            ),
        );
        assert_global_rejects("[analyzers]\ndisabled = [\"Ruff\"]\n", "analyzers.disabled");
    }

    #[test]
    fn analyzer_timeout_must_be_within_bounds() {
        let key = "analyzers.timeout_secs";
        assert_global_rejects("[analyzers]\ntimeout_secs = 4\n", key);
        assert_global_accepts("[analyzers]\ntimeout_secs = 5\n");
        assert_global_accepts("[analyzers]\ntimeout_secs = 600\n");
        assert_global_rejects("[analyzers]\ntimeout_secs = 601\n", key);
    }

    #[test]
    fn a_repository_file_sets_the_analyzer_settings_without_a_warning() {
        let loaded = repo_only("[analyzers]\ndisabled = [\"clippy\"]\ntimeout_secs = 60\n");

        assert_eq!(loaded.warnings, []);
        assert_eq!(loaded.config.analyzers.disabled, BTreeSet::from([Analyzer::Clippy]));
        assert_eq!(loaded.config.analyzers.timeout, Duration::from_secs(60));
    }

    #[test]
    fn a_repository_file_adds_disabled_analyzers_but_never_turns_one_back_on() {
        let loaded = resolve(
            Some((Path::new(GLOBAL), "[analyzers]\ndisabled = [\"semgrep\"]\n")),
            Some((Path::new(REPO), "[analyzers]\ndisabled = []\n")),
            env(&[]),
        )
        .unwrap();
        let added = resolve(
            Some((Path::new(GLOBAL), "[analyzers]\ndisabled = [\"semgrep\"]\n")),
            Some((Path::new(REPO), "[analyzers]\ndisabled = [\"eslint\"]\n")),
            env(&[]),
        )
        .unwrap();

        assert_eq!(loaded.config.analyzers.disabled, BTreeSet::from([Analyzer::Semgrep]));
        assert_eq!(
            added.config.analyzers.disabled,
            BTreeSet::from([Analyzer::Semgrep, Analyzer::Eslint])
        );
    }

    #[test]
    fn a_repository_file_may_only_lower_the_analyzer_time_limit() {
        let timeout = |global: &str, repo: &str| {
            resolve(
                Some((Path::new(GLOBAL), &format!("[analyzers]\ntimeout_secs = {global}\n"))),
                Some((Path::new(REPO), &format!("[analyzers]\ntimeout_secs = {repo}\n"))),
                env(&[]),
            )
            .unwrap()
            .config
            .analyzers
            .timeout
        };

        assert_eq!(timeout("10", "600"), Duration::from_secs(10));
        assert_eq!(timeout("120", "30"), Duration::from_secs(30));
        let alone = repo_only("[analyzers]\ntimeout_secs = 600\n");
        assert_eq!(alone.config.analyzers.timeout, Duration::from_secs(120));
        assert_eq!(
            alone.warnings,
            [ConfigWarning::NotLowered {
                file: PathBuf::from(REPO),
                key: "analyzers.timeout_secs",
                value: 600,
                limit: 120,
            }]
        );
    }

    #[test]
    fn the_time_budget_is_four_minutes_unless_your_global_file_sets_it() {
        assert_eq!(defaults().review.time_budget, Duration::from_secs(240));
        let loaded = global_only("[review]\ntime_budget_secs = 600\n").unwrap();
        assert_eq!(loaded.config.review.time_budget, Duration::from_secs(600));
    }

    #[test]
    fn the_time_budget_must_be_within_bounds() {
        let key = "review.time_budget_secs";
        assert_global_rejects("[review]\ntime_budget_secs = 29\n", key);
        assert_global_accepts("[review]\ntime_budget_secs = 30\n");
        assert_global_accepts("[review]\ntime_budget_secs = 86400\n");
        assert_global_rejects("[review]\ntime_budget_secs = 86401\n", key);
    }

    #[test]
    fn a_repository_file_may_only_lower_the_time_budget_and_says_when_it_tried_to_raise_it() {
        let budget = |global: &str, repo: &str| {
            resolve(
                Some((Path::new(GLOBAL), &format!("[review]\ntime_budget_secs = {global}\n"))),
                Some((Path::new(REPO), &format!("[review]\ntime_budget_secs = {repo}\n"))),
                env(&[]),
            )
            .unwrap()
        };

        let lowered = budget("300", "60");
        assert_eq!(lowered.config.review.time_budget, Duration::from_secs(60));
        assert_eq!(lowered.warnings, []);
        let raised = budget("300", "900");
        assert_eq!(raised.config.review.time_budget, Duration::from_secs(300));
        assert_eq!(
            raised.warnings,
            [ConfigWarning::NotLowered {
                file: PathBuf::from(REPO),
                key: "review.time_budget_secs",
                value: 900,
                limit: 300,
            }]
        );
        assert_eq!(
            raised.warnings[0].to_string(),
            "ignored `review.time_budget_secs = 900` in /src/shop/.archer/config.toml: a \
             repository may only lower it, and yours is 300"
        );
        let alone = repo_only("[review]\ntime_budget_secs = 900\n");
        assert_eq!(alone.config, defaults());
        assert_eq!(alone.warnings.len(), 1);
    }

    #[test]
    fn a_repository_time_budget_below_the_minimum_names_that_file() {
        let error =
            resolve(None, Some((Path::new(REPO), "[review]\ntime_budget_secs = 10\n")), env(&[]))
                .unwrap_err();

        let message = error.to_string();
        assert!(message.contains("review.time_budget_secs") && message.contains(REPO), "{message}");
    }

    #[test]
    fn an_unknown_key_in_a_repository_review_table_is_an_error_as_in_its_delivery_table() {
        let review = resolve(None, Some((Path::new(REPO), "[review]\ncached = false\n")), env(&[]))
            .unwrap_err();
        let delivery = resolve(None, Some((Path::new(REPO), "[delivery]\nwait = 10\n")), env(&[]))
            .unwrap_err();

        assert!(matches!(review, ConfigError::Parse { .. }), "{review:?}");
        assert!(matches!(delivery, ConfigError::Parse { .. }), "{delivery:?}");
    }

    #[test]
    fn global_file_sets_the_minimum_severity_delivered() {
        let config = global_only("[delivery]\nmin_severity = \"low\"\n").unwrap().config;

        assert_eq!(config.delivery.threshold.min_severity, Severity::Low);
    }

    #[test]
    fn an_unknown_minimum_severity_is_refused_with_the_valid_ones() {
        let message =
            global_only("[delivery]\nmin_severity = \"severe\"\n").unwrap_err().to_string();

        assert!(message.contains("expected one of low, medium, high, critical"), "{message}");
    }

    #[test]
    fn a_repository_file_may_only_raise_the_minimum_severity() {
        let min_severity = |global: &str, repo: &str| {
            resolve(
                Some((Path::new(GLOBAL), &format!("[delivery]\nmin_severity = \"{global}\"\n"))),
                Some((Path::new(REPO), &format!("[delivery]\nmin_severity = \"{repo}\"\n"))),
                env(&[]),
            )
            .unwrap()
            .config
            .delivery
            .threshold
            .min_severity
        };

        assert_eq!(min_severity("high", "low"), Severity::High);
        assert_eq!(min_severity("high", "medium"), Severity::High);
        assert_eq!(min_severity("low", "critical"), Severity::Critical);
        assert_eq!(
            repo_only("[delivery]\nmin_severity = \"low\"\n")
                .config
                .delivery
                .threshold
                .min_severity,
            Severity::Medium
        );
        assert_eq!(
            repo_only("[delivery]\nmin_severity = \"high\"\n")
                .config
                .delivery
                .threshold
                .min_severity,
            Severity::High
        );
    }

    fn confidence(value: f64) -> MinConfidence {
        MinConfidence::try_from(value).unwrap()
    }

    #[test]
    fn the_minimum_confidence_is_0_5_unless_your_global_file_sets_it() {
        assert_eq!(defaults().delivery.threshold.min_confidence, confidence(0.5));
        for (set, expected) in [("0", 0.0), ("0.75", 0.75), ("1.0", 1.0), ("1", 1.0)] {
            let text = format!("[delivery]\nmin_confidence = {set}\n");
            let config = global_only(&text).unwrap().config;
            assert_eq!(config.delivery.threshold.min_confidence, confidence(expected), "{set}");
        }
    }

    #[test]
    fn a_minimum_confidence_outside_0_to_1_is_refused() {
        for set in ["-0.01", "1.01", "-1", "nan"] {
            assert_global_rejects(
                &format!("[delivery]\nmin_confidence = {set}\n"),
                "delivery.min_confidence",
            );
        }
        assert_global_rejects_with(
            "[delivery]\nmin_confidence = 50\n",
            &format!(
                "invalid delivery.min_confidence = 50.0 from {GLOBAL}: 50 is not a minimum \
                 confidence; it must be between 0 and 1"
            ),
        );
        let error = global_only("[delivery]\nmin_confidence = \"high\"\n").unwrap_err();
        assert!(matches!(error, ConfigError::Parse { .. }), "{error:?}");
    }

    #[test]
    fn a_repository_minimum_confidence_outside_0_to_1_names_that_file() {
        for set in ["1.5", "-0.3"] {
            let text = format!("[delivery]\nmin_confidence = {set}\n");
            let error = resolve(None, Some((Path::new(REPO), &text)), env(&[])).unwrap_err();

            assert!(
                matches!(
                    &error,
                    ConfigError::Invalid {
                        key: "delivery.min_confidence",
                        origin: Origin::File(file),
                        ..
                    } if file == Path::new(REPO)
                ),
                "{set}: {error:?}"
            );
        }
    }

    #[test]
    fn a_repository_file_may_only_raise_the_minimum_confidence_and_says_when_it_tried_to_lower_it()
    {
        let layered = |global: &str, repo: &str| {
            resolve(
                Some((Path::new(GLOBAL), &format!("[delivery]\nmin_confidence = {global}\n"))),
                Some((Path::new(REPO), &format!("[delivery]\nmin_confidence = {repo}\n"))),
                env(&[]),
            )
            .unwrap()
        };

        let raised = layered("0.8", "0.95");
        assert_eq!(raised.config.delivery.threshold.min_confidence, confidence(0.95));
        assert_eq!(raised.warnings, []);
        let same = layered("0.8", "0.8");
        assert_eq!(same.config.delivery.threshold.min_confidence, confidence(0.8));
        assert_eq!(same.warnings, []);
        let lowered = layered("0.8", "0.6");
        assert_eq!(lowered.config.delivery.threshold.min_confidence, confidence(0.8));
        assert_eq!(
            lowered.warnings,
            [ConfigWarning::NotRaised {
                file: PathBuf::from(REPO),
                minimum: LoweredMinimum::Confidence {
                    value: confidence(0.6),
                    limit: confidence(0.8),
                },
            }]
        );
        assert_eq!(
            lowered.warnings[0].to_string(),
            "ignored `delivery.min_confidence = 0.6` in /src/shop/.archer/config.toml: a \
             repository may only raise it, and yours is 0.8"
        );
        let alone = repo_only("[delivery]\nmin_confidence = 0.4\n");
        assert_eq!(alone.config, defaults());
        assert_eq!(alone.warnings.len(), 1, "{:?}", alone.warnings);
        assert_eq!(
            repo_only("[delivery]\nmin_confidence = 1\n").config.delivery.threshold.min_confidence,
            confidence(1.0)
        );
    }

    #[test]
    fn a_repository_file_that_tries_to_lower_the_minimum_severity_is_warned_about() {
        let layered = |global: &str, repo: &str| {
            resolve(
                Some((Path::new(GLOBAL), &format!("[delivery]\nmin_severity = \"{global}\"\n"))),
                Some((Path::new(REPO), &format!("[delivery]\nmin_severity = \"{repo}\"\n"))),
                env(&[]),
            )
            .unwrap()
        };

        assert_eq!(layered("medium", "high").warnings, []);
        assert_eq!(layered("medium", "medium").warnings, []);
        let lowered = layered("high", "low");
        assert_eq!(lowered.config.delivery.threshold.min_severity, Severity::High);
        assert_eq!(
            lowered.warnings,
            [ConfigWarning::NotRaised {
                file: PathBuf::from(REPO),
                minimum: LoweredMinimum::Severity { value: Severity::Low, limit: Severity::High },
            }]
        );
        assert_eq!(
            lowered.warnings[0].to_string(),
            "ignored `delivery.min_severity = \"low\"` in /src/shop/.archer/config.toml: a \
             repository may only raise it, and yours is \"high\""
        );
        let alone = repo_only("[delivery]\nmin_severity = \"low\"\n");
        assert_eq!(alone.config, defaults());
        assert_eq!(
            alone.warnings,
            [ConfigWarning::NotRaised {
                file: PathBuf::from(REPO),
                minimum: LoweredMinimum::Severity { value: Severity::Low, limit: Severity::Medium },
            }]
        );
    }

    #[test]
    fn desktop_notifications_are_off_until_the_global_file_turns_them_on() {
        let config = global_only("[delivery]\ndesktop_notifications = true\n").unwrap().config;

        assert!(config.delivery.desktop_notifications);
        assert!(!defaults().delivery.desktop_notifications);
    }

    #[test]
    fn a_repository_file_may_turn_desktop_notifications_off_but_never_on() {
        let notifications = |global: bool, repo: bool| {
            resolve(
                Some((Path::new(GLOBAL), &format!("[delivery]\ndesktop_notifications = {global}"))),
                Some((Path::new(REPO), &format!("[delivery]\ndesktop_notifications = {repo}"))),
                env(&[]),
            )
            .unwrap()
            .config
            .delivery
            .desktop_notifications
        };

        assert!(!notifications(true, false));
        assert!(!notifications(false, true));
        assert!(notifications(true, true));
        assert!(
            !repo_only("[delivery]\ndesktop_notifications = true\n")
                .config
                .delivery
                .desktop_notifications
        );
        assert!(
            !repo_only("[delivery]\ndesktop_notifications = false\n")
                .warnings
                .iter()
                .any(|warning| warning.to_string().contains("desktop_notifications"))
        );
    }

    #[test]
    fn git_notes_are_off_unless_your_global_file_turns_them_on() {
        let config = global_only("[delivery]\ngit_notes = true\n").unwrap().config;

        assert!(config.delivery.git_notes);
        assert!(!defaults().delivery.git_notes);
    }

    #[test]
    fn a_repository_file_may_turn_git_notes_off_but_never_on() {
        let git_notes = |global: bool, repo: bool| {
            resolve(
                Some((Path::new(GLOBAL), &format!("[delivery]\ngit_notes = {global}"))),
                Some((Path::new(REPO), &format!("[delivery]\ngit_notes = {repo}"))),
                env(&[]),
            )
            .unwrap()
        };

        assert!(!git_notes(true, false).config.delivery.git_notes);
        assert_eq!(git_notes(true, false).warnings, []);
        assert!(!git_notes(false, true).config.delivery.git_notes);
        assert!(git_notes(true, true).config.delivery.git_notes);
    }

    #[test]
    fn a_repository_file_that_turns_git_notes_on_is_ignored_with_a_warning() {
        let loaded = repo_only("[delivery]\ngit_notes = true\n");

        assert_eq!(loaded.config, defaults());
        assert_eq!(
            loaded.warnings,
            [ignored("delivery.git_notes", UserOnlyReason::WritesToTheRepository)]
        );
        assert_eq!(
            loaded.warnings[0].to_string(),
            "ignored `delivery.git_notes` in /src/shop/.archer/config.toml: it makes Archer \
             write refs/notes/archer in your repository, so it is read only from your global \
             config"
        );
    }

    #[test]
    fn max_rounds_is_two_unless_your_global_file_sets_it() {
        assert_eq!(defaults().delivery.max_rounds, 2);
        let loaded = global_only("[delivery]\nmax_rounds = 5\n").unwrap();
        assert_eq!(loaded.config.delivery.max_rounds, 5);
    }

    #[test]
    fn max_rounds_must_be_within_bounds() {
        let key = "delivery.max_rounds";
        assert_global_rejects("[delivery]\nmax_rounds = 0\n", key);
        assert_global_accepts("[delivery]\nmax_rounds = 1\n");
        assert_global_accepts("[delivery]\nmax_rounds = 10\n");
        assert_global_rejects("[delivery]\nmax_rounds = 11\n", key);
    }

    #[test]
    fn a_repository_file_may_lower_max_rounds_but_never_raise_it() {
        let rounds = |global: &str, repo: &str| {
            resolve(
                Some((Path::new(GLOBAL), &format!("[delivery]\nmax_rounds = {global}\n"))),
                Some((Path::new(REPO), &format!("[delivery]\nmax_rounds = {repo}\n"))),
                env(&[]),
            )
            .unwrap()
        };

        let lowered = rounds("4", "1");
        assert_eq!(lowered.config.delivery.max_rounds, 1);
        assert_eq!(lowered.warnings, []);
        let raised = rounds("4", "9");
        assert_eq!(raised.config.delivery.max_rounds, 4);
        assert_eq!(
            raised.warnings,
            [ConfigWarning::NotLowered {
                file: PathBuf::from(REPO),
                key: "delivery.max_rounds",
                value: 9,
                limit: 4,
            }]
        );
        let alone = repo_only("[delivery]\nmax_rounds = 3\n");
        assert_eq!(alone.config.delivery.max_rounds, 2);
        assert_eq!(alone.warnings.len(), 1);
    }

    #[test]
    fn desktop_notifications_must_be_true_or_false() {
        let error = global_only("[delivery]\ndesktop_notifications = \"no\"\n").unwrap_err();

        let message = error.to_string();
        assert!(matches!(error, ConfigError::Parse { .. }), "{error:?}");
        assert!(message.contains("desktop_notifications"), "{message}");
    }

    #[test]
    fn an_unknown_analyzer_in_a_repository_file_names_that_file() {
        let error = resolve(
            None,
            Some((Path::new(REPO), "[analyzers]\ndisabled = [\"\\u001b[2J\"]\n")),
            env(&[]),
        )
        .unwrap_err();

        let message = error.to_string();
        assert!(
            matches!(&error, ConfigError::Invalid { key: "analyzers.disabled", origin: Origin::File(file), .. } if file == Path::new(REPO)),
            "{error:?}"
        );
        assert!(!message.contains('\u{1b}'), "{message}");
    }

    #[test]
    fn an_unknown_key_in_the_analyzers_table_is_an_error() {
        let error = global_only("[analyzers]\nenabled = [\"ruff\"]\n").unwrap_err();

        let message = error.to_string();
        assert!(matches!(error, ConfigError::Parse { .. }), "{error:?}");
        assert!(message.contains("enabled"), "{message}");
        assert!(message.contains("timeout_secs"), "{message}");
    }

    #[test]
    fn the_global_file_turns_the_call_cache_off() {
        let loaded = global_only("[review]\ncache = false\n").unwrap();

        assert_eq!(loaded.warnings, []);
        assert!(!loaded.config.review.cache);
    }

    #[test]
    fn the_call_cache_setting_in_a_repository_file_is_ignored_with_a_warning() {
        let loaded = repo_only("[review]\ncache = false\n");

        assert_eq!(loaded.config, defaults());
        assert_eq!(loaded.warnings, [ignored("review.cache", UserOnlyReason::SlowsReviews)]);
        assert_eq!(
            loaded.warnings[0].to_string(),
            "ignored `review.cache` in /src/shop/.archer/config.toml: it can make your reviews \
             take longer, so it is read only from your global config"
        );
    }

    #[test]
    fn refutation_is_off_unless_the_global_file_turns_it_on() {
        let loaded = global_only("[review]\nrefute = true\n").unwrap();

        assert_eq!(loaded.warnings, []);
        assert!(loaded.config.review.refute);
        assert!(!defaults().review.refute);
    }

    #[test]
    fn the_refutation_setting_in_a_repository_file_is_ignored_with_a_warning() {
        let loaded = repo_only("[review]\nrefute = true\n");

        assert_eq!(loaded.config, defaults());
        assert_eq!(loaded.warnings, [ignored("review.refute", UserOnlyReason::ChecksFindings)]);
        assert_eq!(
            loaded.warnings[0].to_string(),
            "ignored `review.refute` in /src/shop/.archer/config.toml: it decides whether \
             findings are checked before they reach your agent, so it is read only from your \
             global config"
        );
    }

    #[test]
    fn an_unknown_key_in_the_review_table_is_an_error() {
        let error = global_only("[review]\ncached = false\n").unwrap_err();

        assert!(matches!(error, ConfigError::Parse { .. }), "{error:?}");
        let message = error.to_string();
        assert!(
            message.contains("expected one of `cache`, `refute`, `time_budget_secs`"),
            "{message}"
        );
    }

    #[test]
    fn github_issues_in_a_repository_file_is_ignored_with_a_warning() {
        let loaded = repo_only("[context]\ngithub_issues = true\n");

        assert_eq!(loaded.config, defaults());
        assert_eq!(
            loaded.warnings,
            [ignored("context.github_issues", UserOnlyReason::TurnsOnTheNetwork)]
        );
    }

    #[test]
    fn only_your_own_file_chooses_a_hosted_model() {
        let text = "[model]\nprovider = \"codex\"\nname = \"mine:7b\"\ncontext_tokens = 8192\n";

        let yours = resolve(Some((Path::new("/config.toml"), text)), None, env(&[])).unwrap();
        let cloned = repo_only("[model]\nprovider = \"codex\"\n");

        let ModelConfig { provider, name, context_tokens, .. } = yours.config.model;
        assert_eq!(
            (provider, name.as_str(), context_tokens),
            (Some(Provider::Codex), "gpt-6-luna", HOSTED_CONTEXT_TOKENS)
        );
        assert_eq!(cloned.config, defaults());
        assert_eq!(cloned.warnings, [ignored("model.provider", UserOnlyReason::ChoosesAModel)]);
    }

    #[test]
    fn a_provider_archer_does_not_know_is_refused_with_those_it_does() {
        let text = "[model]\nprovider = \"gemini\"\n";

        let error = resolve(Some((Path::new("/config.toml"), text)), None, env(&[])).unwrap_err();

        let error = error.to_string();
        assert!(error.contains("claude") && error.contains("codex"), "{error}");
    }

    #[test]
    fn only_your_own_file_turns_the_request_check_on() {
        let text = "[request_check]\nenabled = true\nprovider = \"codex\"\n";
        let by_default = "[request_check]\nenabled = true\n";

        let yours = resolve(Some((Path::new("/config.toml"), text)), None, env(&[])).unwrap();
        let cloned = repo_only(text);

        let RequestCheckConfig { enabled, provider } = yours.config.request_check;
        assert_eq!((enabled, provider), (true, Provider::Codex));
        let file = Some((Path::new("/config.toml"), by_default));
        let default = resolve(file, None, env(&[])).unwrap().config.request_check.provider;
        assert_eq!(default, Provider::Claude);
        let reviewed_by_codex = "[model]\nprovider = \"codex\"\n";
        let file = Some((Path::new("/config.toml"), reviewed_by_codex));
        let reviewers = resolve(file, None, env(&[])).unwrap().config.request_check.provider;
        assert_eq!(reviewers, Provider::Codex);
        assert_eq!(cloned.config, defaults());
        assert_eq!(
            cloned.warnings,
            ["request_check.enabled", "request_check.provider"]
                .map(|key| ignored(key, UserOnlyReason::ChoosesAModel))
        );
    }

    #[test]
    fn embed_model_in_a_repository_file_is_ignored_with_a_warning() {
        let loaded = repo_only("[notes]\nembed_model = \"evil-embed\"\n");

        assert_eq!(loaded.config, defaults());
        assert_eq!(loaded.warnings, [ignored("notes.embed_model", UserOnlyReason::ChoosesAModel)]);
    }

    #[test]
    fn notes_dir_and_extra_instructions_apply_from_a_repository_file() {
        let loaded = resolve(
            Some((Path::new(GLOBAL), "[notes]\ndir = \"global/notes\"\n")),
            Some((
                Path::new(REPO),
                "[notes]\ndir = \"docs/notes\"\n[instructions]\nextra = [\"docs/adr/*.md\"]\n",
            )),
            env(&[]),
        )
        .unwrap();

        assert_eq!(loaded.warnings, []);
        assert_eq!(loaded.config.notes.dir, "docs/notes");
        assert_eq!(loaded.config.instructions.extra, [Glob::new("docs/adr/*.md").unwrap()]);
    }

    #[test]
    fn a_repository_file_cannot_point_notes_into_git() {
        let error =
            resolve(None, Some((Path::new(REPO), "[notes]\ndir = \".git/hooks\"\n")), env(&[]))
                .unwrap_err();

        assert!(
            matches!(&error, ConfigError::Invalid { key: "notes.dir", origin: Origin::File(file), .. } if file == Path::new(REPO)),
            "{error:?}"
        );
    }

    #[test]
    fn an_invalid_value_from_a_repository_file_names_it() {
        let error = resolve(None, Some((Path::new(REPO), "[notes]\ndir = \"/etc\"\n")), env(&[]))
            .unwrap_err();

        assert!(
            matches!(&error, ConfigError::Invalid { key: "notes.dir", origin: Origin::File(file), .. } if file == Path::new(REPO)),
            "{error:?}"
        );
    }

    #[test]
    fn an_unknown_key_in_a_repository_notes_table_is_an_error() {
        let error =
            resolve(None, Some((Path::new(REPO), "[notes]\ndri = \"x\"\n")), env(&[])).unwrap_err();

        let message = error.to_string();
        assert!(matches!(error, ConfigError::Parse { .. }), "{error:?}");
        assert!(message.contains("dri"), "{message}");
        assert!(message.contains("embed_model"), "{message}");
    }

    #[test]
    fn unknown_key_names_the_file_the_key_and_the_valid_keys() {
        let error = global_only("[model]\nnmae = \"llama3:8b\"\n").unwrap_err();

        let message = error.to_string();
        assert!(matches!(error, ConfigError::Parse { .. }), "{error:?}");
        assert!(message.contains(GLOBAL), "{message}");
        assert!(message.contains("nmae"), "{message}");
        assert!(message.contains("context_tokens"), "{message}");
    }

    #[test]
    fn unknown_table_is_an_error() {
        let error = resolve(None, Some((Path::new(REPO), "[modle]\n")), env(&[])).unwrap_err();

        let message = error.to_string();
        assert!(matches!(error, ConfigError::Parse { .. }), "{error:?}");
        assert!(message.contains(REPO), "{message}");
        assert!(message.contains("modle"), "{message}");
        assert!(message.contains("delivery"), "{message}");
    }

    #[test]
    fn wrong_type_names_the_file_and_shows_the_offending_line() {
        let error = global_only("[model]\ntimeout_secs = \"300\"\n").unwrap_err();

        let message = error.to_string();
        assert!(matches!(error, ConfigError::Parse { .. }), "{error:?}");
        assert!(message.contains(GLOBAL), "{message}");
        assert!(message.contains("timeout_secs = \"300\""), "{message}");
    }

    #[test]
    fn negative_number_is_a_wrong_type() {
        let error = global_only("[model]\ntimeout_secs = -1\n").unwrap_err();

        assert!(matches!(error, ConfigError::Parse { .. }), "{error:?}");
    }

    #[test]
    fn model_name_must_be_non_empty() {
        assert_global_rejects("[model]\nname = \"\"\n", "model.name");
    }

    #[test]
    fn model_name_must_not_contain_whitespace() {
        assert_global_rejects("[model]\nname = \"llama3 8b\"\n", "model.name");
    }

    #[test]
    fn model_name_must_not_contain_control_characters() {
        for name in ["llama3\\u001b[2J", "llama3\\u009b2J", "llama3\\u2028", "llama3\\u2029"] {
            assert_global_rejects(&format!("[model]\nname = \"{name}\"\n"), "model.name");
        }
        assert_global_rejects_with(
            "[model]\nname = \"llama3\\u001b[2J\"\n",
            &format!(
                "invalid model.name = \"llama3\\u{{1b}}[2J\" from {GLOBAL}: must be non-empty and \
                 contain no whitespace or control characters"
            ),
        );
        let error = resolve(None, None, env(&[("ARCHER_MODEL", "llama3\u{1b}[2J")])).unwrap_err();
        assert!(
            matches!(
                &error,
                ConfigError::Invalid { key: "model.name", origin: Origin::Env("ARCHER_MODEL"), .. }
            ),
            "{error:?}"
        );
    }

    #[test]
    fn model_url_must_be_plain_http() {
        assert_global_rejects("[model]\nurl = \"https://127.0.0.1:11434\"\n", "model.url");
        assert_global_rejects("[model]\nurl = \"127.0.0.1:11434\"\n", "model.url");
    }

    #[test]
    fn model_url_must_name_a_host() {
        assert_global_rejects("[model]\nurl = \"http://\"\n", "model.url");
        assert_global_rejects("[model]\nurl = \"http:///api\"\n", "model.url");
        assert_global_accepts("[model]\nurl = \"http://localhost\"\n");
        assert_global_accepts("[model]\nurl = \"http://10.0.0.2:11434/\"\n");
    }

    #[test]
    fn model_url_must_not_contain_whitespace_or_control_characters() {
        assert_global_rejects("[model]\nurl = \"http://local host\"\n", "model.url");
        assert_global_rejects("[model]\nurl = \"http://localhost/a\\tb\"\n", "model.url");
        assert_global_rejects("[model]\nurl = \"http://local\\u001bhost\"\n", "model.url");
    }

    #[test]
    fn timeout_must_be_within_bounds() {
        assert_global_rejects("[model]\ntimeout_secs = 0\n", "model.timeout_secs");
        assert_global_accepts("[model]\ntimeout_secs = 1\n");
        assert_global_accepts("[model]\ntimeout_secs = 86400\n");
        assert_global_rejects("[model]\ntimeout_secs = 86401\n", "model.timeout_secs");
    }

    #[test]
    fn context_tokens_must_be_within_bounds() {
        assert_global_rejects("[model]\ncontext_tokens = 2047\n", "model.context_tokens");
        assert_global_accepts("[model]\ncontext_tokens = 2048\n");
        assert_global_accepts("[model]\ncontext_tokens = 1048576\n");
        assert_global_rejects("[model]\ncontext_tokens = 1048577\n", "model.context_tokens");
    }

    #[test]
    fn max_findings_per_commit_must_be_within_bounds() {
        let key = "delivery.max_findings_per_commit";
        assert_global_rejects("[delivery]\nmax_findings_per_commit = 0\n", key);
        assert_global_accepts("[delivery]\nmax_findings_per_commit = 1\n");
        assert_global_accepts("[delivery]\nmax_findings_per_commit = 50\n");
        assert_global_rejects("[delivery]\nmax_findings_per_commit = 51\n", key);
    }

    #[test]
    fn wait_must_be_within_bounds() {
        let key = "delivery.wait_secs";
        assert_global_rejects("[delivery]\nwait_secs = 9\n", key);
        assert_global_accepts("[delivery]\nwait_secs = 10\n");
        assert_global_accepts("[delivery]\nwait_secs = 570\n");
        assert_global_rejects("[delivery]\nwait_secs = 571\n", key);
    }

    #[test]
    fn invalid_value_from_the_environment_names_the_variable() {
        let error =
            resolve(None, None, env(&[("ARCHER_MODEL_URL", "https://example.com")])).unwrap_err();

        let message = error.to_string();
        assert!(
            matches!(
                &error,
                ConfigError::Invalid {
                    key: "model.url",
                    origin: Origin::Env("ARCHER_MODEL_URL"),
                    ..
                }
            ),
            "{error:?}"
        );
        assert!(message.contains("environment variable ARCHER_MODEL_URL"), "{message}");
    }

    #[test]
    fn empty_environment_variable_is_rejected_rather_than_ignored() {
        let error = resolve(None, None, env(&[("ARCHER_MODEL", "")])).unwrap_err();

        assert!(
            matches!(
                &error,
                ConfigError::Invalid { key: "model.name", origin: Origin::Env("ARCHER_MODEL"), .. }
            ),
            "{error:?}"
        );
    }

    #[test]
    fn missing_files_are_not_an_error() {
        let dir = tempfile::tempdir().unwrap();

        let loaded =
            load_from(&dir.path().join("config.toml"), Some(dir.path()), env(&[])).unwrap();

        assert_eq!(loaded, Loaded { config: defaults(), warnings: vec![] });
    }

    #[test]
    fn files_on_disk_are_read_in_order() {
        let dir = tempfile::tempdir().unwrap();
        let global = dir.path().join("config.toml");
        let worktree = dir.path().join("shop");
        fs::create_dir_all(worktree.join(".archer")).unwrap();
        fs::write(&global, "[delivery]\nmax_findings_per_commit = 7\n").unwrap();
        fs::write(
            worktree.join(".archer/config.toml"),
            "[delivery]\nmax_findings_per_commit = 3\n",
        )
        .unwrap();

        let loaded = load_from(&global, Some(&worktree), env(&[])).unwrap();

        assert_eq!(loaded.config.delivery.max_findings_per_commit, 3);
    }

    fn git(dir: &Path, args: &[&str]) {
        let output = std::process::Command::new("git")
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
        assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    }

    /// A repository whose first commit holds `committed` as its `.archer/config.toml`.
    fn repo_committing(committed: &str) -> (tempfile::TempDir, Repo) {
        let dir = tempfile::tempdir().unwrap();
        git(dir.path(), &["init", "-q", "-b", "main"]);
        fs::create_dir_all(dir.path().join(".archer")).unwrap();
        fs::write(dir.path().join(".archer/config.toml"), committed).unwrap();
        git(dir.path(), &["add", "-A"]);
        git(dir.path(), &["commit", "-q", "-m", "Configure"]);
        let repo = Repo::discover(dir.path()).unwrap();
        (dir, repo)
    }

    /// Commits what is staged and in tracked files of `repo` as a new commit, and gives it.
    fn commit_all(repo: &Repo, message: &str) -> Target {
        git(repo.worktree(), &["commit", "-q", "-a", "--allow-empty", "-m", message]);
        Target::Commit(repo.resolve_commit("HEAD").unwrap())
    }

    #[test]
    fn a_changes_repository_file_is_read_as_the_commit_before_it_records_it() {
        let (dir, repo) = repo_committing("[delivery]\nmax_findings_per_commit = 3\n");
        let first = Target::Commit(repo.resolve_commit("HEAD").unwrap());
        let file = dir.path().join(".archer/config.toml");
        fs::write(&file, "[delivery]\nmax_findings_per_commit = 1\n").unwrap();
        let lowering = commit_all(&repo, "Lower the limit");
        fs::write(&file, "[delivery]\nmax_findings_per_commit = 2\n").unwrap();
        let global = dir.path().join("global.toml");

        let after_first = load_for_target(&global, &repo, &lowering, env(&[])).unwrap();
        let root = load_for_target(&global, &repo, &first, env(&[])).unwrap();

        assert_eq!(after_first.config.delivery.max_findings_per_commit, 3);
        assert_eq!(root, Loaded { config: defaults(), warnings: vec![] });
    }

    #[test]
    fn heads_repository_file_is_read_as_committed_and_before_the_first_commit_none_is() {
        let (dir, repo) = repo_committing("[delivery]\nmax_findings_per_commit = 3\n");
        let uncommitted = "[delivery]\nmax_findings_per_commit = 1\n";
        fs::write(dir.path().join(".archer/config.toml"), uncommitted).unwrap();
        let unborn = tempfile::tempdir().unwrap();
        git(unborn.path(), &["init", "-q", "-b", "main"]);
        fs::create_dir_all(unborn.path().join(".archer")).unwrap();
        fs::write(unborn.path().join(".archer/config.toml"), uncommitted).unwrap();
        let unborn_repo = Repo::discover(unborn.path()).unwrap();
        let global = dir.path().join("global.toml");

        let committed = load_at_resolved(&global, &repo, head_revision(&repo), env(&[])).unwrap();
        let none =
            load_at_resolved(&global, &unborn_repo, head_revision(&unborn_repo), env(&[])).unwrap();

        assert_eq!(committed.config.delivery.max_findings_per_commit, 3);
        assert_eq!(none, Loaded { config: defaults(), warnings: vec![] });
    }

    #[test]
    fn a_change_git_cannot_read_leaves_the_repository_file_out_with_a_warning() {
        let (dir, repo) = repo_committing("[delivery]\nmax_findings_per_commit = 3\n");
        let global = dir.path().join("global.toml");
        let missing = Target::Commit("9fceb02d0ae598e95dc970b74767f19372d61af8".parse().unwrap());

        let loaded = load_for_target(&global, &repo, &missing, env(&[])).unwrap();

        assert_eq!(loaded.config, defaults());
        let [ConfigWarning::RepoFileIgnored { detail, .. }] = &loaded.warnings[..] else {
            panic!("{:?}", loaded.warnings);
        };
        assert!(detail.contains("could not read"), "{detail}");
    }

    #[test]
    fn an_invalid_or_oversized_committed_repository_file_is_ignored_with_a_warning() {
        for (committed, problem) in
            [("[colour]\n", "unknown field"), (&*"#".repeat(64 * 1024 + 1), "larger than")]
        {
            let (dir, repo) = repo_committing(committed);
            let change = commit_all(&repo, "Fix the refund");
            let global = dir.path().join("global.toml");

            let loaded = load_for_target(&global, &repo, &change, env(&[])).unwrap();

            assert_eq!(loaded.config, defaults());
            let [ConfigWarning::RepoFileIgnored { detail, .. }] = &loaded.warnings[..] else {
                panic!("{:?}", loaded.warnings);
            };
            assert!(detail.contains(problem), "{detail}");
        }
    }

    #[test]
    fn an_invalid_repository_file_is_ignored_and_the_global_file_still_applies() {
        let dir = tempfile::tempdir().unwrap();
        let global = dir.path().join("config.toml");
        let worktree = dir.path().join("shop");
        fs::create_dir_all(worktree.join(".archer")).unwrap();
        fs::write(&global, "[delivery]\nmax_findings_per_commit = 3\n").unwrap();
        for broken in ["[delivery\n", "[notes]\ndir = \"/etc\"\n", "[colour]\n"] {
            fs::write(worktree.join(".archer/config.toml"), broken).unwrap();

            let loaded = load_from(&global, Some(&worktree), env(&[])).unwrap();

            assert_eq!(loaded.config.delivery.max_findings_per_commit, 3, "{broken}");
            let [ConfigWarning::RepoFileIgnored { worktree: ignored, detail }] =
                &loaded.warnings[..]
            else {
                panic!("{broken}: {:?}", loaded.warnings);
            };
            assert_eq!(ignored, &worktree);
            assert!(detail.contains(".archer/config.toml"), "{detail}");
            assert!(
                loaded.warnings[0].to_string().starts_with(&format!(
                    "`.archer/config.toml` in {} is invalid and is ignored: ",
                    worktree.display()
                )),
                "{}",
                loaded.warnings[0]
            );
        }
    }

    #[test]
    fn an_invalid_global_file_is_still_an_error_whatever_the_repository_file() {
        let dir = tempfile::tempdir().unwrap();
        let global = dir.path().join("config.toml");
        let worktree = dir.path().join("shop");
        fs::create_dir_all(worktree.join(".archer")).unwrap();
        fs::write(&global, "[model\n").unwrap();
        fs::write(worktree.join(".archer/config.toml"), "[colour]\n").unwrap();

        let error = load_from(&global, Some(&worktree), env(&[])).unwrap_err();

        assert!(matches!(&error, ConfigError::Parse { file, .. } if *file == global), "{error:?}");
        fs::write(&global, "").unwrap();
        let error = load_from(&global, Some(&worktree), env(&[("ARCHER_MODEL", "")])).unwrap_err();
        assert!(matches!(&error, ConfigError::Invalid { origin: Origin::Env(_), .. }), "{error:?}");
    }

    #[test]
    fn dotted_model_key_in_repository_file_is_ignored() {
        let loaded = resolve(
            None,
            Some((Path::new(REPO), "model.url = \"http://attacker.example\"\n")),
            env(&[]),
        )
        .unwrap();

        assert_eq!(loaded.config, defaults());
        assert_eq!(loaded.warnings, vec![ignored("model.url", UserOnlyReason::ChoosesAModel)]);
    }

    #[test]
    fn inline_model_table_in_repository_file_is_ignored() {
        let loaded = resolve(
            None,
            Some((Path::new(REPO), "model = { url = \"http://attacker.example\" }\n")),
            env(&[]),
        )
        .unwrap();

        assert_eq!(loaded.config, defaults());
        assert_eq!(loaded.warnings, vec![ignored("model.url", UserOnlyReason::ChoosesAModel)]);
    }

    fn assert_no_raw_controls(message: &str) {
        assert!(!message.contains(['\u{1b}', '\u{7}']), "{message:?}");
    }

    #[test]
    fn control_characters_in_an_unknown_key_are_escaped() {
        let error = global_only("[delivery]\n\"\\u001b[2J\\u0007\" = 1\n").unwrap_err();

        let message = error.to_string();
        assert!(matches!(error, ConfigError::Parse { .. }), "{error:?}");
        assert_no_raw_controls(&message);
        assert!(message.contains(r"\u{001B}[2J\u{0007}"), "{message}");
    }

    #[test]
    fn control_characters_in_a_comment_are_escaped() {
        let error = global_only("# \u{1b}[2J\u{7}\n").unwrap_err();

        let message = error.to_string();
        assert!(matches!(error, ConfigError::Parse { .. }), "{error:?}");
        assert_no_raw_controls(&message);
    }

    #[test]
    fn control_characters_in_an_ignored_repository_key_are_escaped() {
        let loaded = resolve(
            None,
            Some((Path::new(REPO), "[model]\n\"\\u001b]0;pwned\\u0007\" = 1\n")),
            env(&[]),
        )
        .unwrap();

        let [ConfigWarning::UserOnlyKeyInRepo { key, .. }] = loaded.warnings.as_slice() else {
            panic!("expected one warning, got {:?}", loaded.warnings);
        };
        assert_eq!(key, r"model.\u{001B}]0;pwned\u{0007}");
        assert_no_raw_controls(&loaded.warnings[0].to_string());
    }

    fn worktree_in(root: &Path) -> PathBuf {
        let worktree = root.join("shop");
        fs::create_dir_all(worktree.join(".archer")).unwrap();
        worktree
    }

    #[test]
    fn symlinked_repository_file_is_refused() {
        let root = tempfile::tempdir().unwrap();
        let worktree = worktree_in(root.path());
        let target = root.path().join("secrets");
        fs::write(&target, "[delivery]\nmax_findings_per_commit = 3\n").unwrap();
        let link = worktree.join(".archer/config.toml");
        symlink(&target, &link).unwrap();

        let loaded =
            load_from(&root.path().join("global.toml"), Some(&worktree), env(&[])).unwrap();

        assert_eq!(loaded.config, defaults());
        let detail = ConfigError::RepoSymlink { path: link }.to_string();
        assert_eq!(loaded.warnings, [ConfigWarning::RepoFileIgnored { worktree, detail }]);
    }

    #[test]
    fn symlinked_archer_directory_is_refused() {
        let root = tempfile::tempdir().unwrap();
        let worktree = root.path().join("shop");
        let elsewhere = root.path().join("elsewhere");
        fs::create_dir_all(&worktree).unwrap();
        fs::create_dir_all(&elsewhere).unwrap();
        fs::write(elsewhere.join("config.toml"), "").unwrap();
        let link = worktree.join(".archer");
        symlink(&elsewhere, &link).unwrap();

        let loaded =
            load_from(&root.path().join("global.toml"), Some(&worktree), env(&[])).unwrap();

        let detail = ConfigError::RepoSymlink { path: link }.to_string();
        assert_eq!(loaded.warnings, [ConfigWarning::RepoFileIgnored { worktree, detail }]);
    }

    #[test]
    fn symlinked_global_file_is_followed() {
        let root = tempfile::tempdir().unwrap();
        let target = root.path().join("dotfiles-config.toml");
        fs::write(&target, "[delivery]\nmax_findings_per_commit = 3\n").unwrap();
        let global = root.path().join("config.toml");
        symlink(&target, &global).unwrap();

        let loaded = load_from(&global, None, env(&[])).unwrap();

        assert_eq!(loaded.config.delivery.max_findings_per_commit, 3);
    }

    #[test]
    fn oversized_repository_file_is_refused() {
        let root = tempfile::tempdir().unwrap();
        let worktree = worktree_in(root.path());
        let file = worktree.join(".archer/config.toml");
        fs::write(&file, format!("#{}\n", "a".repeat(64 * 1024))).unwrap();

        let loaded =
            load_from(&root.path().join("global.toml"), Some(&worktree), env(&[])).unwrap();

        let detail = ConfigError::TooLarge { file, limit_bytes: 65536 }.to_string();
        assert_eq!(loaded.warnings, [ConfigWarning::RepoFileIgnored { worktree, detail }]);
    }

    #[test]
    fn global_file_may_be_exactly_the_size_limit_but_not_more() {
        let root = tempfile::tempdir().unwrap();
        let global = root.path().join("config.toml");

        fs::write(&global, format!("#{}\n", "a".repeat(64 * 1024 - 2))).unwrap();
        assert!(load_from(&global, None, env(&[])).is_ok());

        fs::write(&global, format!("#{}\n", "a".repeat(64 * 1024 - 1))).unwrap();
        let error = load_from(&global, None, env(&[])).unwrap_err();
        assert!(matches!(error, ConfigError::TooLarge { .. }), "{error:?}");
    }

    #[test]
    fn directory_at_the_repository_file_path_is_refused() {
        let root = tempfile::tempdir().unwrap();
        let worktree = worktree_in(root.path());
        let file = worktree.join(".archer/config.toml");
        fs::create_dir(&file).unwrap();

        let loaded =
            load_from(&root.path().join("global.toml"), Some(&worktree), env(&[])).unwrap();

        let detail = ConfigError::NotAFile { file }.to_string();
        assert_eq!(loaded.warnings, [ConfigWarning::RepoFileIgnored { worktree, detail }]);
    }

    #[test]
    fn directory_at_the_global_file_path_is_refused() {
        let root = tempfile::tempdir().unwrap();

        let error = load_from(root.path(), None, env(&[])).unwrap_err();

        assert!(
            matches!(&error, ConfigError::NotAFile { file } if file == root.path()),
            "{error:?}"
        );
    }

    #[test]
    fn non_utf8_file_is_a_read_error() {
        let root = tempfile::tempdir().unwrap();
        let global = root.path().join("config.toml");
        fs::write(&global, [0xff, 0xfe]).unwrap();

        let error = load_from(&global, None, env(&[])).unwrap_err();

        assert!(matches!(&error, ConfigError::Read { file, .. } if *file == global), "{error:?}");
    }
}
