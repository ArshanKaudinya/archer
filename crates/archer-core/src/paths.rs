//! Where Archer keeps its files: config, data, state and cache directories, and its files
//! in a repository.

use std::ffi::OsString;
use std::fs::DirBuilder;
use std::io;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::DirBuilderExt;
use std::path::{Path, PathBuf};

const APP_DIR: &str = "archer";
const PRIVATE_DIR_MODE: u32 = 0o700;

/// The notes directory `notes.dir` names when it is not set, relative to the worktree's root.
pub(crate) const DEFAULT_NOTES_DIR: &str = ".archer/notes";

/// Where proposed notes are written, relative to the worktree's root. The notes loader
/// never reads it, whatever `notes.dir` says.
pub(crate) const PROPOSALS_DIR: &str = ".archer/proposed-notes";

/// Archer's per-user directories, resolved from the environment by the XDG rules.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Paths {
    config: PathBuf,
    data: PathBuf,
    state: PathBuf,
    cache: PathBuf,
}

/// Why Archer's directories could not be resolved or created.
#[derive(Debug, thiserror::Error)]
pub enum PathsError {
    /// `HOME` is needed as a fallback but is unset, empty or relative.
    #[error(
        "HOME is not set to an absolute path, so Archer cannot find its directories; \
         set HOME to your home directory"
    )]
    NoHome,
    /// Something other than a directory sits where a directory must be.
    #[error(
        "{} exists but is not a directory; move it aside so Archer can create its directory there",
        path.display()
    )]
    NotADirectory {
        /// The path that should be a directory.
        path: PathBuf,
    },
    /// The operating system refused to create a directory.
    #[error(
        "could not create directory {}; check that you can write to its parent",
        path.display()
    )]
    CreateDir {
        /// The directory that could not be created.
        path: PathBuf,
        /// The underlying I/O error.
        #[source]
        source: io::Error,
    },
}

impl Paths {
    /// Resolves Archer's directories from the process environment without touching the disk.
    ///
    /// # Errors
    ///
    /// Returns [`PathsError::NoHome`] when an XDG variable is unset, empty or relative and
    /// `HOME` is too.
    pub fn from_env() -> Result<Self, PathsError> {
        Self::from_vars(|name| std::env::var_os(name))
    }

    pub(crate) fn from_vars(var: impl Fn(&str) -> Option<OsString>) -> Result<Self, PathsError> {
        let absolute = |name: &str| var(name).map(PathBuf::from).filter(|path| path.is_absolute());
        let base_dir = |xdg_var: &str, home_relative: &str| {
            absolute(xdg_var)
                .or_else(|| absolute("HOME").map(|home| home.join(home_relative)))
                .ok_or(PathsError::NoHome)
        };
        Ok(Self {
            config: base_dir("XDG_CONFIG_HOME", ".config")?.join(APP_DIR),
            data: base_dir("XDG_DATA_HOME", ".local/share")?.join(APP_DIR),
            state: base_dir("XDG_STATE_HOME", ".local/state")?.join(APP_DIR),
            cache: base_dir("XDG_CACHE_HOME", ".cache")?.join(APP_DIR),
        })
    }

    /// The global config file.
    #[must_use]
    pub(crate) fn config_file(&self) -> PathBuf {
        self.config.join("config.toml")
    }

    /// The SQLite database shared by all repositories.
    #[must_use]
    pub fn database(&self) -> PathBuf {
        self.data.join("archer.db")
    }

    /// The lock held exclusively by the one running engine.
    #[must_use]
    pub fn engine_lock(&self) -> PathBuf {
        self.state.join("engine.lock")
    }

    /// The engine's Unix socket.
    #[must_use]
    pub fn socket(&self) -> PathBuf {
        self.state.join("archer.sock")
    }

    /// Events written while the engine was not running, replayed on its next start.
    #[must_use]
    pub(crate) fn spool(&self) -> PathBuf {
        self.state.join("spool.jsonl")
    }

    /// Events a drain has taken out of the spool and not yet finished handling. One left
    /// behind by a crash is handled by the next drain.
    #[must_use]
    pub(crate) fn spool_draining(&self) -> PathBuf {
        self.state.join("spool.draining")
    }

    /// The engine's log file.
    #[must_use]
    pub fn log(&self) -> PathBuf {
        self.state.join("archer.log")
    }

    /// Where Archer keeps what it can rebuild, such as analyzers' build output. Deleting it
    /// loses nothing.
    #[must_use]
    pub fn cache_dir(&self) -> &Path {
        &self.cache
    }

    /// Archer's folder for what `archer init --codex` adds outside any repository, for every
    /// repository: the user-level install manifest, its lock, and new files before they are
    /// moved into place.
    #[must_use]
    pub(crate) fn user_install_dir(&self) -> PathBuf {
        self.state.join("install")
    }

    /// Creates the data directory and its parents with mode `0700` if they do not exist.
    ///
    /// # Errors
    ///
    /// Returns [`PathsError::NotADirectory`] when a non-directory sits at the path, and
    /// [`PathsError::CreateDir`] when the directory cannot be created.
    pub fn create_data_dir(&self) -> Result<(), PathsError> {
        create_private_dir(&self.data)
    }

    /// Creates the state directory and its parents with mode `0700` if they do not exist.
    ///
    /// # Errors
    ///
    /// Returns [`PathsError::NotADirectory`] when a non-directory sits at the path, and
    /// [`PathsError::CreateDir`] when the directory cannot be created.
    pub fn create_state_dir(&self) -> Result<(), PathsError> {
        create_private_dir(&self.state)
    }
}

/// The repository's own config file in `worktree`.
#[must_use]
pub(crate) fn repo_config(worktree: &Path) -> PathBuf {
    worktree.join(REPO_CONFIG)
}

/// Where a repository's config file is, from the root of its worktree.
pub(crate) const REPO_CONFIG: &str = ".archer/config.toml";

/// Archer's folder in the repository whose git directory is `git_dir`, which holds what
/// `archer init` and `archer uninstall` keep there.
#[must_use]
pub(crate) fn install_dir(git_dir: &Path) -> PathBuf {
    git_dir.join(APP_DIR)
}

/// The record of every file `archer init` changed in the repository whose git directory is `git_dir`.
#[must_use]
pub(crate) fn install_manifest(git_dir: &Path) -> PathBuf {
    manifest_in(&install_dir(git_dir))
}

/// The install manifest kept in `install_dir`, a repository's or the user's.
#[must_use]
pub(crate) fn manifest_in(install_dir: &Path) -> PathBuf {
    install_dir.join("manifest.json")
}

/// The lock held while `archer init` or `archer uninstall` changes what the manifest in
/// `install_dir` records.
#[must_use]
pub(crate) fn lock_in(install_dir: &Path) -> PathBuf {
    install_dir.join("install.lock")
}

/// This repository's folder in Archer's cache, named by a hash of its git directory, so that
/// every worktree of a clone shares it and no two clones do.
#[must_use]
pub(crate) fn repository_cache(cache_dir: &Path, git_dir: &Path) -> PathBuf {
    cache_dir.join(blake3::hash(git_dir.as_os_str().as_bytes()).to_hex().as_str())
}

fn create_private_dir(dir: &Path) -> Result<(), PathsError> {
    DirBuilder::new().recursive(true).mode(PRIVATE_DIR_MODE).create(dir).map_err(|source| {
        match source.kind() {
            io::ErrorKind::AlreadyExists => PathsError::NotADirectory { path: dir.to_path_buf() },
            _ => PathsError::CreateDir { path: dir.to_path_buf(), source },
        }
    })
}

#[cfg(test)]
mod tests {
    use super::{
        Paths, PathsError, install_dir, install_manifest, lock_in, manifest_in, repo_config,
    };
    use std::collections::HashMap;
    use std::ffi::OsString;
    use std::fs;
    use std::os::unix::fs::PermissionsExt;
    use std::path::{Path, PathBuf};

    fn env(pairs: &[(&str, &str)]) -> impl Fn(&str) -> Option<OsString> {
        let vars: HashMap<String, OsString> =
            pairs.iter().map(|(name, value)| ((*name).to_owned(), OsString::from(value))).collect();
        move |name| vars.get(name).cloned()
    }

    fn mode(path: &Path) -> u32 {
        fs::metadata(path).unwrap().permissions().mode() & 0o777
    }

    fn paths_in(home: &Path) -> Paths {
        Paths::from_vars(env(&[("HOME", home.to_str().unwrap())])).unwrap()
    }

    #[test]
    fn xdg_variables_are_used_when_absolute() {
        let paths = Paths::from_vars(env(&[
            ("HOME", "/home/ana"),
            ("XDG_CONFIG_HOME", "/xdg/config"),
            ("XDG_DATA_HOME", "/xdg/data"),
            ("XDG_STATE_HOME", "/xdg/state"),
            ("XDG_CACHE_HOME", "/xdg/cache"),
        ]))
        .unwrap();

        assert_eq!(paths.config_file(), PathBuf::from("/xdg/config/archer/config.toml"));
        assert_eq!(paths.database(), PathBuf::from("/xdg/data/archer/archer.db"));
        assert_eq!(paths.engine_lock(), PathBuf::from("/xdg/state/archer/engine.lock"));
        assert_eq!(paths.cache_dir(), Path::new("/xdg/cache/archer"));
    }

    #[test]
    fn unset_xdg_variables_fall_back_to_home() {
        let paths = Paths::from_vars(env(&[("HOME", "/home/ana")])).unwrap();

        assert_eq!(paths.config_file(), PathBuf::from("/home/ana/.config/archer/config.toml"));
        assert_eq!(paths.database(), PathBuf::from("/home/ana/.local/share/archer/archer.db"));
        assert_eq!(paths.engine_lock(), PathBuf::from("/home/ana/.local/state/archer/engine.lock"));
        assert_eq!(paths.cache_dir(), Path::new("/home/ana/.cache/archer"));
    }

    #[test]
    fn empty_xdg_variables_are_ignored() {
        let paths = Paths::from_vars(env(&[
            ("HOME", "/home/ana"),
            ("XDG_CONFIG_HOME", ""),
            ("XDG_DATA_HOME", ""),
            ("XDG_STATE_HOME", ""),
            ("XDG_CACHE_HOME", ""),
        ]))
        .unwrap();

        assert_eq!(paths, Paths::from_vars(env(&[("HOME", "/home/ana")])).unwrap());
    }

    #[test]
    fn relative_xdg_variables_are_ignored() {
        let paths = Paths::from_vars(env(&[
            ("HOME", "/home/ana"),
            ("XDG_CONFIG_HOME", "config"),
            ("XDG_DATA_HOME", "./data"),
            ("XDG_STATE_HOME", "state/dir"),
            ("XDG_CACHE_HOME", "cache"),
        ]))
        .unwrap();

        assert_eq!(paths, Paths::from_vars(env(&[("HOME", "/home/ana")])).unwrap());
    }

    #[test]
    fn missing_home_is_an_error() {
        let result = Paths::from_vars(env(&[]));

        assert!(matches!(result, Err(PathsError::NoHome)));
    }

    #[test]
    fn empty_home_is_an_error() {
        let result = Paths::from_vars(env(&[("HOME", "")]));

        assert!(matches!(result, Err(PathsError::NoHome)));
    }

    #[test]
    fn relative_home_is_an_error() {
        let result = Paths::from_vars(env(&[("HOME", "home/ana")]));

        assert!(matches!(result, Err(PathsError::NoHome)));
    }

    #[test]
    fn home_is_needed_only_for_a_fallback() {
        let all_xdg_set = Paths::from_vars(env(&[
            ("XDG_CONFIG_HOME", "/xdg/config"),
            ("XDG_DATA_HOME", "/xdg/data"),
            ("XDG_STATE_HOME", "/xdg/state"),
            ("XDG_CACHE_HOME", "/xdg/cache"),
        ]));
        let one_xdg_missing = Paths::from_vars(env(&[
            ("XDG_CONFIG_HOME", "/xdg/config"),
            ("XDG_DATA_HOME", "/xdg/data"),
            ("XDG_STATE_HOME", "/xdg/state"),
        ]));

        assert!(all_xdg_set.is_ok());
        assert!(matches!(one_xdg_missing, Err(PathsError::NoHome)));
    }

    #[test]
    fn getters_name_each_file() {
        let paths = Paths::from_vars(env(&[("HOME", "/home/ana")])).unwrap();

        assert_eq!(paths.config_file(), PathBuf::from("/home/ana/.config/archer/config.toml"));
        assert_eq!(paths.database(), PathBuf::from("/home/ana/.local/share/archer/archer.db"));
        assert_eq!(paths.engine_lock(), PathBuf::from("/home/ana/.local/state/archer/engine.lock"));
        assert_eq!(paths.socket(), PathBuf::from("/home/ana/.local/state/archer/archer.sock"));
        assert_eq!(paths.spool(), PathBuf::from("/home/ana/.local/state/archer/spool.jsonl"));
        assert_eq!(
            paths.spool_draining(),
            PathBuf::from("/home/ana/.local/state/archer/spool.draining")
        );
        assert_eq!(paths.log(), PathBuf::from("/home/ana/.local/state/archer/archer.log"));
    }

    #[test]
    fn resolving_paths_creates_nothing() {
        let home = tempfile::tempdir().unwrap();
        let paths = paths_in(home.path());

        let _ = (
            paths.config_file(),
            paths.database(),
            paths.engine_lock(),
            paths.socket(),
            paths.spool(),
            paths.spool_draining(),
            paths.log(),
        );

        assert_eq!(fs::read_dir(home.path()).unwrap().count(), 0);
    }

    #[test]
    fn create_data_dir_creates_it_and_its_parents_with_mode_0700() {
        let home = tempfile::tempdir().unwrap();
        let paths = paths_in(home.path());

        paths.create_data_dir().unwrap();

        let data_dir = home.path().join(".local/share/archer");
        assert!(data_dir.is_dir());
        assert_eq!(mode(&data_dir), 0o700);
        assert_eq!(mode(&home.path().join(".local/share")), 0o700);
    }

    #[test]
    fn create_state_dir_creates_it_and_its_parents_with_mode_0700() {
        let home = tempfile::tempdir().unwrap();
        let paths = paths_in(home.path());

        paths.create_state_dir().unwrap();

        let state_dir = home.path().join(".local/state/archer");
        assert!(state_dir.is_dir());
        assert_eq!(mode(&state_dir), 0o700);
        assert_eq!(mode(&home.path().join(".local/state")), 0o700);
    }

    #[test]
    fn create_data_dir_is_idempotent() {
        let home = tempfile::tempdir().unwrap();
        let paths = paths_in(home.path());

        paths.create_data_dir().unwrap();
        paths.create_data_dir().unwrap();

        assert!(home.path().join(".local/share/archer").is_dir());
    }

    #[test]
    fn create_state_dir_is_idempotent() {
        let home = tempfile::tempdir().unwrap();
        let paths = paths_in(home.path());

        paths.create_state_dir().unwrap();
        paths.create_state_dir().unwrap();

        assert!(home.path().join(".local/state/archer").is_dir());
    }

    #[test]
    fn create_state_dir_leaves_existing_permissions_alone() {
        let home = tempfile::tempdir().unwrap();
        let state_dir = home.path().join(".local/state/archer");
        fs::create_dir_all(&state_dir).unwrap();
        fs::set_permissions(&state_dir, fs::Permissions::from_mode(0o755)).unwrap();

        paths_in(home.path()).create_state_dir().unwrap();

        assert_eq!(mode(&state_dir), 0o755);
    }

    #[test]
    fn create_data_dir_rejects_a_file_at_its_path() {
        let home = tempfile::tempdir().unwrap();
        let data_dir = home.path().join(".local/share/archer");
        fs::create_dir_all(data_dir.parent().unwrap()).unwrap();
        fs::write(&data_dir, "").unwrap();

        let result = paths_in(home.path()).create_data_dir();

        assert!(matches!(result, Err(PathsError::NotADirectory { path }) if path == data_dir));
    }

    #[test]
    fn create_state_dir_rejects_a_file_at_its_path() {
        let home = tempfile::tempdir().unwrap();
        let state_dir = home.path().join(".local/state/archer");
        fs::create_dir_all(state_dir.parent().unwrap()).unwrap();
        fs::write(&state_dir, "").unwrap();

        let result = paths_in(home.path()).create_state_dir();

        assert!(matches!(result, Err(PathsError::NotADirectory { path }) if path == state_dir));
    }

    #[test]
    fn repo_config_is_inside_the_worktree() {
        assert_eq!(
            repo_config(Path::new("/src/shop")),
            PathBuf::from("/src/shop/.archer/config.toml")
        );
    }

    #[test]
    fn install_manifest_is_inside_the_git_dir() {
        assert_eq!(
            install_manifest(Path::new("/src/shop/.git")),
            PathBuf::from("/src/shop/.git/archer/manifest.json")
        );
    }

    #[test]
    fn the_user_level_install_manifest_is_in_the_state_directory() {
        let paths = Paths::from_vars(env(&[("HOME", "/home/ana")])).unwrap();

        assert_eq!(
            manifest_in(&paths.user_install_dir()),
            PathBuf::from("/home/ana/.local/state/archer/install/manifest.json")
        );
    }

    #[test]
    fn install_lock_is_beside_the_install_manifest() {
        assert_eq!(
            lock_in(&install_dir(Path::new("/src/shop/.git"))),
            PathBuf::from("/src/shop/.git/archer/install.lock")
        );
    }
}
