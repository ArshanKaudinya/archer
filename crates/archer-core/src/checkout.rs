//! A copy of the files of the revision under review, for a model that reads them itself.

use std::fs;
use std::io;
use std::path::{Component, Path, PathBuf};
use std::time::Duration;

use crate::engine::ExclusionRules;
use crate::git::{Blob, BlobError, GitError, Repo};

const MAX_FILE_BYTES: u64 = 1 << 20;
const TIME_LIMIT: Duration = Duration::from_secs(30);

/// A folder with the regular files of one revision, without what a review leaves out, files
/// over 1 MiB, or anything of the repository's `.git`. Dropping it deletes the folder.
#[derive(Debug)]
pub(crate) struct Checkout {
    folder: PathBuf,
    revision: String,
}

/// Why the files could not be copied.
#[derive(Debug, thiserror::Error)]
pub(crate) enum CheckoutError {
    #[error(transparent)]
    Git(#[from] GitError),
    #[error("could not copy the files under review to {}: {source}", folder.display())]
    Io { folder: PathBuf, source: io::Error },
}

impl Checkout {
    /// Copies the files of `revision` in `repo` to `folder`, in place of what an engine that
    /// was killed left there.
    pub(crate) fn create(
        repo: &Repo,
        revision: &str,
        rules: &ExclusionRules,
        folder: PathBuf,
    ) -> Result<Checkout, CheckoutError> {
        let checkout = Checkout { folder, revision: revision.to_owned() };
        checkout
            .clear()
            .and_then(|()| fs::create_dir_all(&checkout.folder))
            .map_err(|source| CheckoutError::Io { folder: checkout.folder.clone(), source })?;
        let files = repo.files(revision)?.files;
        let left_out = rules.excluded(repo, files.iter().map(|file| file.path.as_str()))?;
        let mut blobs = repo.blobs_within(TIME_LIMIT)?;
        for file in &files {
            if left_out.contains_key(file.path.as_str()) || !stays_inside(&file.path) {
                continue;
            }
            match blobs.read(&file.oid, MAX_FILE_BYTES) {
                Ok(Blob::Content(content)) => checkout.write(&file.path, &content)?,
                Ok(Blob::TooLarge { .. }) | Err(BlobError::NotFound { .. }) => {}
                Err(BlobError::Git(error)) => return Err(error.into()),
            }
        }
        Ok(checkout)
    }

    #[cfg(test)]
    pub(crate) fn empty(folder: PathBuf, revision: &str) -> Checkout {
        fs::create_dir(&folder).unwrap();
        Checkout { folder, revision: revision.to_owned() }
    }

    pub(crate) fn folder(&self) -> &Path {
        &self.folder
    }

    pub(crate) fn revision(&self) -> &str {
        &self.revision
    }

    /// A path this file system cannot hold beside the others, such as one that differs from
    /// another only in case, is left out.
    fn write(&self, path: &str, content: &[u8]) -> Result<(), CheckoutError> {
        let path = self.folder.join(path);
        let written = path
            .parent()
            .map_or(Ok(()), fs::create_dir_all)
            .and_then(|()| fs::write(&path, content));
        match written {
            Err(error) if !cannot_hold(&error) => {
                Err(CheckoutError::Io { folder: self.folder.clone(), source: error })
            }
            Ok(()) | Err(_) => Ok(()),
        }
    }

    fn clear(&self) -> io::Result<()> {
        match fs::remove_dir_all(&self.folder) {
            Err(error) if error.kind() != io::ErrorKind::NotFound => Err(error),
            Ok(()) | Err(_) => Ok(()),
        }
    }
}

impl Drop for Checkout {
    fn drop(&mut self) {
        // The next one clears what is left.
        let _ = self.clear();
    }
}

fn cannot_hold(error: &io::Error) -> bool {
    matches!(
        error.kind(),
        io::ErrorKind::AlreadyExists
            | io::ErrorKind::NotADirectory
            | io::ErrorKind::IsADirectory
            | io::ErrorKind::InvalidFilename
    )
}

/// Whether `path`, which a crafted tree can hold in any form, leads to a file inside the folder
/// and not into a `.git`, whose config can name commands.
fn stays_inside(path: &str) -> bool {
    Path::new(path).components().all(|component| match component {
        Component::Normal(name) => !name.eq_ignore_ascii_case(".git"),
        _ => false,
    })
}

#[cfg(test)]
mod tests {
    use tempfile::TempDir;

    use super::*;

    fn git(dir: &Path, args: &[&str]) {
        let status = std::process::Command::new("git")
            .args(["-c", "user.name=a", "-c", "user.email=a@b.c", "-c", "core.hooksPath=/dev/null"])
            .args(args)
            .current_dir(dir)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .status()
            .unwrap();
        assert!(status.success(), "git {args:?}");
    }

    fn committed(files: &[(&str, &str)]) -> TempDir {
        let dir = TempDir::new().unwrap();
        git(dir.path(), &["init", "-q"]);
        for (path, content) in files {
            let path = dir.path().join(path);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, content).unwrap();
        }
        git(dir.path(), &["add", "-A"]);
        git(dir.path(), &["commit", "-q", "-m", "files"]);
        dir
    }

    fn checkout(repository: &TempDir, folder: &Path) -> Checkout {
        let repo = Repo::discover(repository.path()).unwrap();
        let (rules, _) = ExclusionRules::read(&repo, "HEAD").unwrap();
        Checkout::create(&repo, "HEAD", &rules, folder.to_owned()).unwrap()
    }

    fn paths_in(folder: &Path) -> Vec<String> {
        let mut found = Vec::new();
        let mut folders = vec![folder.to_owned()];
        while let Some(next) = folders.pop() {
            for entry in fs::read_dir(next).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    folders.push(path);
                } else {
                    found.push(path.strip_prefix(folder).unwrap().to_str().unwrap().to_owned());
                }
            }
        }
        found.sort();
        found
    }

    #[test]
    fn it_holds_the_committed_files_but_not_those_a_review_leaves_out() {
        let large = "x".repeat(usize::try_from(MAX_FILE_BYTES).unwrap() + 1);
        let repository = committed(&[
            (".archerignore", "private/\n"),
            ("src/a.rs", "committed"),
            ("private/plan.md", "secret"),
            ("Cargo.lock", "[[package]]"),
            ("data.txt", &large),
        ]);
        fs::write(repository.path().join("src/a.rs"), "changed since").unwrap();
        fs::write(repository.path().join(".env"), "KEY=1").unwrap();
        std::os::unix::fs::symlink("/etc", repository.path().join("outside")).unwrap();
        git(repository.path(), &["add", "outside"]);
        git(repository.path(), &["commit", "-q", "-m", "link"]);
        let parent = TempDir::new().unwrap();

        let checkout = checkout(&repository, &parent.path().join("files"));

        assert_eq!(paths_in(checkout.folder()), [".archerignore", "src/a.rs"]);
        assert_eq!(fs::read_to_string(checkout.folder().join("src/a.rs")).unwrap(), "committed");
    }

    #[test]
    fn it_replaces_what_was_left_there_and_goes_when_dropped() {
        let repository = committed(&[("a.py", "x = 1")]);
        let parent = TempDir::new().unwrap();
        let folder = parent.path().join("files");
        fs::create_dir(&folder).unwrap();
        fs::write(folder.join("old.py"), "").unwrap();

        let checkout = checkout(&repository, &folder);

        assert_eq!(paths_in(&folder), ["a.py"]);
        drop(checkout);
        assert!(!folder.exists());
        assert!(parent.path().exists());
    }

    #[test]
    fn a_path_that_leads_out_or_into_a_git_folder_is_not_written() {
        for path in ["../a", "/a", "a/../../b", ".git/config", "sub/.GIT/hooks/x"] {
            assert!(!stays_inside(path), "{path}");
        }
        for path in ["a", "a/b", ".github/x", "a.git/b"] {
            assert!(stays_inside(path), "{path}");
        }
    }

    #[test]
    fn a_path_the_file_system_cannot_hold_is_left_out() {
        let parent = TempDir::new().unwrap();
        let checkout = Checkout::empty(parent.path().join("files"), "HEAD");

        checkout.write("name", b"1").unwrap();
        checkout.write("name/below", b"2").unwrap();
        checkout.write(&"n".repeat(300), b"3").unwrap();

        assert_eq!(paths_in(checkout.folder()), ["name"]);
    }
}
