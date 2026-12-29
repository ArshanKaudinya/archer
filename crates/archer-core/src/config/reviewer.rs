//! Changing `model.provider`, who reviews your commits, in your global config file.

use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use toml::{Table, Value};

use super::{Config, ConfigError, read_regular_file};
use crate::hosted::Provider;
use crate::paths::Paths;

const TABLE: &str = "model";
const KEY: &str = "provider";

/// Why who reviews could not be changed. The file is as it was.
#[derive(Debug, thiserror::Error)]
pub enum ChooseReviewerError {
    /// The file cannot be used as it is.
    #[error(transparent)]
    Config(#[from] ConfigError),
    /// The file sets the provider in a way Archer does not edit, such as `model = { … }`.
    #[error(
        "Archer cannot change `model.provider` in {} without rewriting it; under `[model]`, {}",
        file.display(),
        provider.map_or_else(
            || "remove `provider`".to_owned(),
            |provider| format!("write `provider = \"{provider}\"`")
        )
    )]
    Unusual {
        /// Your global config file.
        file: PathBuf,
        /// Who was chosen.
        provider: Option<Provider>,
    },
    /// The file could not be written.
    #[error("could not write {}", file.display())]
    Write {
        /// Your global config file.
        file: PathBuf,
        /// What the system reported.
        #[source]
        source: io::Error,
    },
}

/// Has `provider`'s hosted model review your commits from the next one on, or the local model
/// for `None`, and returns whether that changed anything. Only that setting's line in your
/// global config changes.
///
/// # Errors
///
/// [`ChooseReviewerError`] if the file is invalid or cannot be changed.
pub fn choose_reviewer(
    paths: &Paths,
    provider: Option<Provider>,
) -> Result<bool, ChooseReviewerError> {
    if Config::load(paths, None)?.config.model.provider == provider {
        return Ok(false);
    }
    let file = paths.config_file();
    let text = read_regular_file(&file)?.unwrap_or_default();
    let changed = with_provider(&text, provider)
        .ok_or_else(|| ChooseReviewerError::Unusual { file: file.clone(), provider })?;
    replace(&file, &changed).map_err(|source| ChooseReviewerError::Write { file, source })?;
    Ok(true)
}

/// `text` with its `model.provider` set to `provider`, or taken out, and every other line kept.
/// `None` when that would not say the same as `text` otherwise.
fn with_provider(text: &str, provider: Option<Provider>) -> Option<String> {
    let mut wanted: Table = text.parse().ok()?;
    let model = wanted.entry(TABLE).or_insert_with(|| Value::Table(Table::new()));
    match provider {
        Some(provider) => {
            model.as_table_mut()?.insert(KEY.to_owned(), Value::String(provider.to_string()))
        }
        None => model.as_table_mut()?.remove(KEY),
    };

    let setting = provider.map(|provider| format!("{KEY} = \"{provider}\"\n"));
    let mut lines: Vec<String> = text.split_inclusive('\n').map(str::to_owned).collect();
    if let Some(last) = lines.last_mut().filter(|line| !line.ends_with('\n')) {
        last.push('\n');
    }
    let is_header = |line: &str| line.trim_start().starts_with('[');
    let header = lines.iter().position(|line| {
        line.trim_start().strip_prefix('[').and_then(|rest| rest.split(']').next()).map(str::trim)
            == Some(TABLE)
    });
    if let Some(header) = header {
        let body = header + 1;
        let end = lines[body..]
            .iter()
            .position(|line| is_header(line))
            .map_or(lines.len(), |length| body + length);
        let current = lines[body..end]
            .iter()
            .position(|line| line.split('=').next().is_some_and(|key| key.trim() == KEY))
            .map(|index| body + index);
        let replaced = current.map_or(body..body, |line| line..line + 1);
        lines.splice(replaced, setting);
    } else if let Some(setting) = setting {
        let gap = if lines.is_empty() { "" } else { "\n" };
        lines.push(format!("{gap}[{TABLE}]\n{setting}"));
    }

    let changed = lines.concat();
    let mut says: Table = changed.parse().ok()?;
    says.entry(TABLE).or_insert_with(|| Value::Table(Table::new()));
    (says == wanted).then_some(changed)
}

/// Writes `text` to `file` through a new file renamed over it, or over the file it links to,
/// with the permissions it had.
fn replace(file: &Path, text: &str) -> io::Result<()> {
    let file = match fs::canonicalize(file) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            file.parent().map_or(Ok(()), fs::create_dir_all)?;
            file.to_owned()
        }
        Err(error) => return Err(error),
    };
    let temporary = file.with_extension(format!("toml.{}", std::process::id()));
    let written = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&temporary)
        .and_then(|mut new| {
            new.write_all(text.as_bytes())?;
            match fs::metadata(&file) {
                Ok(metadata) => new.set_permissions(metadata.permissions()),
                Err(_) => Ok(()),
            }
        })
        .and_then(|()| fs::rename(&temporary, &file));
    if written.is_err() {
        let _ = fs::remove_file(&temporary);
    }
    written
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::{PermissionsExt, symlink};

    use tempfile::TempDir;

    use super::*;

    fn paths(dir: &TempDir) -> Paths {
        Paths::from_vars(|name| (name == "HOME").then(|| dir.path().into())).unwrap()
    }

    fn reviewer(paths: &Paths) -> Option<Provider> {
        Config::load(paths, None).unwrap().config.model.provider
    }

    #[test]
    fn only_the_providers_line_changes() {
        for (before, after) in [
            ("", "[model]\nprovider = \"codex\"\n"),
            (
                "# mine\n[review]\ncache = false",
                "# mine\n[review]\ncache = false\n\n[model]\nprovider = \"codex\"\n",
            ),
            (
                "[model] # which\nname = \"a:1b\"\n",
                "[model] # which\nprovider = \"codex\"\nname = \"a:1b\"\n",
            ),
            (
                "[model]\nname = \"a:1b\"\nprovider=\"claude\" # me\n[request_check]\nprovider = \"claude\"\n",
                "[model]\nname = \"a:1b\"\nprovider = \"codex\"\n[request_check]\nprovider = \"claude\"\n",
            ),
        ] {
            assert_eq!(with_provider(before, Some(Provider::Codex)).as_deref(), Some(after));
        }
    }

    #[test]
    fn the_local_model_takes_the_line_out() {
        let text = "[model]\nprovider = \"codex\"\nname = \"a:1b\"\n\n[request_check]\nprovider = \"codex\"\n";

        assert_eq!(
            with_provider(text, None).as_deref(),
            Some("[model]\nname = \"a:1b\"\n\n[request_check]\nprovider = \"codex\"\n")
        );
    }

    #[test]
    fn a_file_that_writes_it_another_way_is_left_alone() {
        let dir = TempDir::new().unwrap();
        let paths = paths(&dir);
        fs::create_dir_all(paths.config_file().parent().unwrap()).unwrap();
        for text in ["model = { name = \"a:1b\" }\n", "model.name = \"a:1b\"\n"] {
            fs::write(paths.config_file(), text).unwrap();

            let error = choose_reviewer(&paths, Some(Provider::Codex)).unwrap_err().to_string();

            assert!(error.contains("write `provider = \"codex\"`"), "{error}");
            assert_eq!(fs::read_to_string(paths.config_file()).unwrap(), text);
        }
    }

    #[test]
    fn choosing_makes_the_file_and_choosing_again_changes_nothing() {
        let dir = TempDir::new().unwrap();
        let paths = paths(&dir);

        assert!(!choose_reviewer(&paths, None).unwrap());
        assert!(!paths.config_file().exists());
        assert!(choose_reviewer(&paths, Some(Provider::Codex)).unwrap());
        assert!(!choose_reviewer(&paths, Some(Provider::Codex)).unwrap());
        assert_eq!(reviewer(&paths), Some(Provider::Codex));
        assert!(choose_reviewer(&paths, None).unwrap());
        assert_eq!(reviewer(&paths), None);
    }

    #[test]
    fn a_linked_file_stays_a_link_and_keeps_its_permissions() {
        let dir = TempDir::new().unwrap();
        let paths = paths(&dir);
        let dotfile = dir.path().join("dotfile.toml");
        fs::write(&dotfile, "[model]\n").unwrap();
        fs::set_permissions(&dotfile, fs::Permissions::from_mode(0o600)).unwrap();
        fs::create_dir_all(paths.config_file().parent().unwrap()).unwrap();
        symlink(&dotfile, paths.config_file()).unwrap();

        choose_reviewer(&paths, Some(Provider::Claude)).unwrap();

        assert!(fs::symlink_metadata(paths.config_file()).unwrap().is_symlink());
        assert_eq!(fs::metadata(&dotfile).unwrap().permissions().mode() & 0o777, 0o600);
        assert_eq!(reviewer(&paths), Some(Provider::Claude));
    }
}
