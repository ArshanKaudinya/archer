//! Configuration: defaults, the global and repository files, and environment overrides.

use std::fmt;
use std::fs::{self, File};
use std::io::{self, Read};
use std::ops::RangeInclusive;
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::Deserialize;

use crate::escape;
use crate::paths::{Paths, repo_config};

const DEFAULT_MODEL_NAME: &str = "qwen2.5-coder:14b";
const DEFAULT_MODEL_URL: &str = "http://127.0.0.1:11434";
const DEFAULT_TIMEOUT_SECS: u64 = 300;
const DEFAULT_CONTEXT_TOKENS: u32 = 16_384;
const DEFAULT_MAX_FINDINGS_PER_COMMIT: u32 = 5;
const DEFAULT_WAIT_SECS: u64 = 540;

const MODEL_URL_SCHEME: &str = "http://";
const TIMEOUT_SECS_RANGE: RangeInclusive<u64> = 1..=86_400;
const CONTEXT_TOKENS_RANGE: RangeInclusive<u32> = 2048..=1_048_576;
const MAX_FINDINGS_PER_COMMIT_RANGE: RangeInclusive<u32> = 1..=50;
/// The installed commit hook has a `timeout` of 600 s; the wait ends 30 s before Claude Code
/// would stop it.
const WAIT_SECS_RANGE: RangeInclusive<u64> = 10..=570;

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
}

/// The `[model]` table.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelConfig {
    /// The Ollama model tag.
    pub name: String,
    /// The Ollama server's base URL, always `http://`.
    pub url: String,
    /// How long one model call may take.
    pub timeout: Duration,
    /// The context window requested from the model (`num_ctx`).
    pub context_tokens: u32,
}

/// The `[delivery]` table.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeliveryConfig {
    /// The most findings delivered for one commit.
    pub max_findings_per_commit: u32,
    /// How long an agent's commit hook waits for the commit's review.
    pub wait: Duration,
}

/// Something in a config file that was ignored rather than rejected.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ConfigWarning {
    /// A repository file set a key that only the user's own config may set.
    #[error(
        "ignored `{key}` in {}: model settings are read only from your global config, \
         so a repository cannot choose the model or where code is sent",
        file.display()
    )]
    UserOnlyKeyInRepo {
        /// The repository config file.
        file: PathBuf,
        /// The dotted key that was ignored, such as `model.url`, with control characters escaped.
        key: String,
    },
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
    /// `worktree`, and the process environment, in that order of precedence.
    ///
    /// # Errors
    ///
    /// Returns [`ConfigError`] when a file exists but cannot be read or parsed, or when a
    /// merged value is out of range.
    pub fn load(paths: &Paths, worktree: Option<&Path>) -> Result<Loaded, ConfigError> {
        load_from(&paths.config_file(), worktree, |name| {
            std::env::var_os(name).map(|value| value.to_string_lossy().into_owned())
        })
    }
}

fn load_from(
    global_file: &Path,
    worktree: Option<&Path>,
    env: impl Fn(&str) -> Option<String>,
) -> Result<Loaded, ConfigError> {
    let global_text = read_regular_file(global_file)?;
    let repo_file = worktree.map(repo_config);
    let repo_text = repo_file.as_deref().map(read_repo_file).transpose()?.flatten();
    resolve(
        global_text.as_deref().map(|text| (global_file, text)),
        repo_file.as_deref().zip(repo_text.as_deref()),
        env,
    )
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
            settings.apply_delivery(delivery, &origin);
        }
    }

    if let Some((file, text)) = repo {
        let repo: RepoFile = parse(file, text)?;
        warnings.extend(repo.model.into_iter().flatten().map(|(key, _)| {
            ConfigWarning::UserOnlyKeyInRepo {
                file: file.to_path_buf(),
                key: escape::for_display(&format!("model.{key}")).into_owned(),
            }
        }));
        if let Some(delivery) = repo.delivery {
            settings.apply_delivery(delivery, &Origin::File(file.to_path_buf()));
        }
    }

    settings.model_name.apply(env(MODEL_NAME_VAR), &Origin::Env(MODEL_NAME_VAR));
    settings.model_url.apply(env(MODEL_URL_VAR), &Origin::Env(MODEL_URL_VAR));

    Ok(Loaded { config: settings.validate()?, warnings })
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
}

/// Untrusted: it arrives with `git clone`, so its `[model]` table is kept only to warn about.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RepoFile {
    model: Option<toml::Table>,
    delivery: Option<DeliveryTable>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ModelTable {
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
    model_name: Setting<String>,
    model_url: Setting<String>,
    timeout_secs: Setting<u64>,
    context_tokens: Setting<u32>,
    max_findings_per_commit: Setting<u32>,
    wait_secs: Setting<u64>,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            model_name: Setting::built_in(DEFAULT_MODEL_NAME.to_owned()),
            model_url: Setting::built_in(DEFAULT_MODEL_URL.to_owned()),
            timeout_secs: Setting::built_in(DEFAULT_TIMEOUT_SECS),
            context_tokens: Setting::built_in(DEFAULT_CONTEXT_TOKENS),
            max_findings_per_commit: Setting::built_in(DEFAULT_MAX_FINDINGS_PER_COMMIT),
            wait_secs: Setting::built_in(DEFAULT_WAIT_SECS),
        }
    }
}

impl Settings {
    fn apply_model(&mut self, table: ModelTable, origin: &Origin) {
        let ModelTable { name, url, timeout_secs, context_tokens } = table;
        self.model_name.apply(name, origin);
        self.model_url.apply(url, origin);
        self.timeout_secs.apply(timeout_secs, origin);
        self.context_tokens.apply(context_tokens, origin);
    }

    fn apply_delivery(&mut self, table: DeliveryTable, origin: &Origin) {
        let DeliveryTable { max_findings_per_commit, wait_secs } = table;
        self.max_findings_per_commit.apply(max_findings_per_commit, origin);
        self.wait_secs.apply(wait_secs, origin);
    }

    fn validate(self) -> Result<Config, ConfigError> {
        let Self {
            model_name,
            model_url,
            timeout_secs,
            context_tokens,
            max_findings_per_commit,
            wait_secs,
        } = self;
        let name = check(
            "model.name",
            model_name,
            |name| !name.is_empty() && !name.contains(char::is_whitespace),
            "must be non-empty and contain no whitespace".to_owned(),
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
            in_range(&TIMEOUT_SECS_RANGE),
        )?;
        let context_tokens = check(
            "model.context_tokens",
            context_tokens,
            |tokens| CONTEXT_TOKENS_RANGE.contains(tokens),
            in_range(&CONTEXT_TOKENS_RANGE),
        )?;
        let max_findings_per_commit = check(
            "delivery.max_findings_per_commit",
            max_findings_per_commit,
            |count| MAX_FINDINGS_PER_COMMIT_RANGE.contains(count),
            in_range(&MAX_FINDINGS_PER_COMMIT_RANGE),
        )?;
        let wait_secs = check(
            "delivery.wait_secs",
            wait_secs,
            |secs| WAIT_SECS_RANGE.contains(secs),
            in_range(&WAIT_SECS_RANGE),
        )?;
        Ok(Config {
            model: ModelConfig {
                name,
                url,
                timeout: Duration::from_secs(timeout_secs),
                context_tokens,
            },
            delivery: DeliveryConfig {
                max_findings_per_commit,
                wait: Duration::from_secs(wait_secs),
            },
        })
    }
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

fn is_http_url_with_host(url: &str) -> bool {
    url.strip_prefix(MODEL_URL_SCHEME).is_some_and(|rest| {
        let authority = rest.split_once('/').map_or(rest, |(authority, _)| authority);
        !authority.is_empty()
            && !rest.contains(|character: char| character.is_whitespace() || character.is_control())
    })
}

fn in_range<T: fmt::Display>(range: &RangeInclusive<T>) -> String {
    format!("must be between {} and {}", range.start(), range.end())
}

#[cfg(test)]
mod tests {
    use super::{
        Config, ConfigError, ConfigWarning, DeliveryConfig, Loaded, ModelConfig, Origin, load_from,
        resolve,
    };
    use std::collections::HashMap;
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
                name: "qwen2.5-coder:14b".to_owned(),
                url: "http://127.0.0.1:11434".to_owned(),
                timeout: Duration::from_secs(300),
                context_tokens: 16384,
            },
            delivery: DeliveryConfig { max_findings_per_commit: 5, wait: Duration::from_secs(540) },
        }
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
            Some((Path::new(GLOBAL), "[delivery]\nmax_findings_per_commit = 3\n")),
            Some((Path::new(REPO), "[delivery]\nmax_findings_per_commit = 9\n")),
            env(&[]),
        )
        .unwrap();

        assert_eq!(loaded.config.delivery.max_findings_per_commit, 9);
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
                ConfigWarning::UserOnlyKeyInRepo {
                    file: PathBuf::from(REPO),
                    key: "model.name".to_owned()
                },
                ConfigWarning::UserOnlyKeyInRepo {
                    file: PathBuf::from(REPO),
                    key: "model.url".to_owned()
                },
            ]
        );
    }

    #[test]
    fn warning_says_what_was_ignored_and_why() {
        let warning = ConfigWarning::UserOnlyKeyInRepo {
            file: PathBuf::from(REPO),
            key: "model.url".to_owned(),
        };

        let message = warning.to_string();

        assert!(message.contains("model.url"), "{message}");
        assert!(message.contains(REPO), "{message}");
        assert!(message.contains("global config"), "{message}");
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
        fs::write(&global, "[delivery]\nmax_findings_per_commit = 3\n").unwrap();
        fs::write(
            worktree.join(".archer/config.toml"),
            "[delivery]\nmax_findings_per_commit = 7\n",
        )
        .unwrap();

        let loaded = load_from(&global, Some(&worktree), env(&[])).unwrap();

        assert_eq!(loaded.config.delivery.max_findings_per_commit, 7);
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
        assert_eq!(
            loaded.warnings,
            vec![ConfigWarning::UserOnlyKeyInRepo {
                file: PathBuf::from(REPO),
                key: "model.url".to_owned()
            }]
        );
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
        assert_eq!(
            loaded.warnings,
            vec![ConfigWarning::UserOnlyKeyInRepo {
                file: PathBuf::from(REPO),
                key: "model.url".to_owned()
            }]
        );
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

        let error =
            load_from(&root.path().join("global.toml"), Some(&worktree), env(&[])).unwrap_err();

        assert!(matches!(&error, ConfigError::RepoSymlink { path } if *path == link), "{error:?}");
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

        let error =
            load_from(&root.path().join("global.toml"), Some(&worktree), env(&[])).unwrap_err();

        assert!(matches!(&error, ConfigError::RepoSymlink { path } if *path == link), "{error:?}");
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

        let error =
            load_from(&root.path().join("global.toml"), Some(&worktree), env(&[])).unwrap_err();

        assert!(
            matches!(&error, ConfigError::TooLarge { file: path, limit_bytes: 65536 } if *path == file),
            "{error:?}"
        );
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

        let error =
            load_from(&root.path().join("global.toml"), Some(&worktree), env(&[])).unwrap_err();

        assert!(
            matches!(&error, ConfigError::NotAFile { file: path } if *path == file),
            "{error:?}"
        );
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
