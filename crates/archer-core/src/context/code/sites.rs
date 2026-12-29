//! Reading code out of the new tree: the places that may use a changed symbol, and short
//! definitions.

use std::borrow::Cow;
use std::collections::HashMap;
use std::ops::RangeInclusive;

use super::LeftOut;
use super::items::{CallSite, NumberedLine, shows};
use super::uses::Meaning;
use crate::diff::{FileDiff, escape_for_prompt};
use crate::git::{Blob, BlobError, BlobId, BlobReader, GitError, Repo};
use crate::truncate;

/// Call sites shown per symbol, as `docs/context.md` says.
pub(super) const MAX_SITES: usize = 5;
/// Call sites read per symbol before giving up on filling [`MAX_SITES`], so that sites in
/// files too large or gone cannot make one symbol read many files.
const MAX_SITES_TRIED: usize = 20;
/// Lines shown on either side of a call site.
const SITE_CONTEXT_LINES: u32 = 3;
/// A line of code is cut to this many bytes, so one minified line cannot fill the prompt.
const MAX_LINE_BYTES: usize = 240;
/// A file larger than this shows no code; the index does not parse it either.
const MAX_BLOB_BYTES: u64 = 1 << 20;
/// Bytes read from files for call sites and definitions in one gather. Each file is read once, so this
/// covers hundreds of files of typical size, and bounds the time a change touching many
/// widely used symbols spends reading.
pub(super) const MAX_BYTES_READ: u64 = 32 << 20;

/// A place that may use a changed symbol.
#[derive(Clone)]
pub(super) struct Site {
    /// In the new tree.
    pub(super) path: String,
    pub(super) line: u32,
    /// Whether the index saw a call there, rather than another use.
    pub(super) call: bool,
    pub(super) meaning: Meaning,
}

/// What was read of the sites that may use one symbol.
pub(super) struct SitesRead {
    /// Every site in the diff, and up to [`MAX_SITES`] outside it, in the order given.
    pub(super) sites: Vec<CallSite>,
    /// How many more there are outside the diff.
    pub(super) others: usize,
}

/// What reading a file gave, kept for the rest of the gather.
enum Read {
    Content(Vec<u8>),
    /// Larger than [`MAX_BLOB_BYTES`], or past [`MAX_BYTES_READ`].
    NotKept,
    /// Missing from the repository, or git failed to read it.
    Unreadable,
}

/// Reads call sites and definitions from the new tree through one `git cat-file`, reading each file at
/// most once.
pub(super) struct SiteReader<'r> {
    repo: &'r Repo,
    tree: &'r str,
    /// `None` until the tree is listed, and still `None` if listing it failed.
    blobs: Option<HashMap<String, BlobId>>,
    listing_failed: bool,
    reader: Option<BlobReader>,
    read: HashMap<BlobId, Read>,
    bytes_read: u64,
    /// [`MAX_BYTES_READ`], but for tests.
    max_bytes_read: u64,
    /// What could not be read, in the order found.
    pub(super) left_out: Vec<LeftOut>,
}

impl<'r> SiteReader<'r> {
    pub(super) fn new(repo: &'r Repo, tree: &'r str) -> Self {
        SiteReader {
            repo,
            tree,
            blobs: None,
            listing_failed: false,
            reader: None,
            read: HashMap::new(),
            bytes_read: 0,
            max_bytes_read: MAX_BYTES_READ,
            left_out: Vec::new(),
        }
    }

    /// Reads the lines around `sites`, best first, for the calls that will show them. A site
    /// in `diff`, the whole change, is not shown by the call that reviews its lines, so
    /// [`MAX_SITES`] are read outside it, trying at most [`MAX_SITES_TRIED`], and
    /// [`MAX_SITES_TRIED`] in it. A site that seems to mean another symbol is read only when
    /// no better one is there to show.
    pub(super) fn call_sites(&mut self, sites: &[Site], diff: &[FileDiff]) -> SitesRead {
        let mut read = SitesRead { sites: Vec::new(), others: 0 };
        let (mut tried_in_diff, mut tried_outside, mut read_outside) = (0, 0, 0);
        let mut has_better = false;
        for Site { path, line, meaning, .. } in sites {
            let in_diff = shows(diff, path, &(*line..=*line));
            let is_doubtful = *meaning == Meaning::SeemsAnother;
            let tried = if in_diff { &mut tried_in_diff } else { &mut tried_outside };
            let wanted = *tried < MAX_SITES_TRIED
                && (in_diff || read_outside < MAX_SITES)
                && !(is_doubtful && has_better);
            let around = if wanted {
                *tried += 1;
                self.around(path, *line).unwrap_or_default()
            } else {
                Vec::new()
            };
            has_better |= !is_doubtful && !around.is_empty();
            if around.is_empty() && !in_diff {
                read.others += 1;
                continue;
            }
            read_outside += usize::from(!in_diff);
            read.sites.push(CallSite { path: path.clone(), line: *line, around });
        }
        read
    }

    /// The line `line` of the file at `path` and those around it, or `None` when they cannot
    /// be shown.
    fn around(&mut self, path: &str, line: u32) -> Option<Vec<NumberedLine>> {
        let content = lines_of(self.content(path)?);
        let count = u32::try_from(content.len()).ok()?;
        let first = line.saturating_sub(SITE_CONTEXT_LINES).max(1);
        let last = line.saturating_add(SITE_CONTEXT_LINES).min(count);
        (1..=count).contains(&line).then(|| numbered(&content, &(first..=last)))
    }

    /// The `lines` of the file at `path`, or `None` when the file cannot be shown or ends
    /// before them.
    pub(super) fn lines(
        &mut self,
        path: &str,
        lines: &RangeInclusive<u32>,
    ) -> Option<Vec<NumberedLine>> {
        let content = lines_of(self.content(path)?);
        (usize::try_from(*lines.end()).ok()? <= content.len()).then(|| numbered(&content, lines))
    }

    /// The lines of the file at `path` as text, or `None` when it cannot be shown.
    pub(super) fn text_lines(&mut self, path: &str) -> Option<Vec<Cow<'_, str>>> {
        Some(lines_of(self.content(path)?).into_iter().map(String::from_utf8_lossy).collect())
    }

    /// The content of the file at `path` in the tree, or `None` when it cannot be shown.
    fn content(&mut self, path: &str) -> Option<&[u8]> {
        let oid = self.blob_at(path)?;
        if !self.read.contains_key(&oid) {
            let read = self.read_blob(path, &oid);
            self.read.insert(oid.clone(), read);
        }
        match self.read.get(&oid) {
            Some(Read::Content(content)) => Some(content),
            _ => None,
        }
    }

    fn blob_at(&mut self, path: &str) -> Option<BlobId> {
        if self.blobs.is_none() && !self.listing_failed {
            match self.repo.files(self.tree) {
                Ok(listed) => {
                    let blobs = listed.files.into_iter().map(|file| (file.path, file.oid));
                    self.blobs = Some(blobs.collect());
                }
                Err(error) => {
                    self.listing_failed = true;
                    self.left_out.push(LeftOut::Tree(error));
                }
            }
        }
        self.blobs.as_ref()?.get(path).cloned()
    }

    fn read_blob(&mut self, path: &str, oid: &BlobId) -> Read {
        let room = self.max_bytes_read.saturating_sub(self.bytes_read);
        if room == 0 {
            return Read::NotKept;
        }
        let reader = match &mut self.reader {
            Some(reader) => reader,
            None => match self.repo.blobs() {
                Ok(reader) => self.reader.insert(reader),
                Err(error) => return self.unreadable(path, error),
            },
        };
        match reader.read(oid, room.min(MAX_BLOB_BYTES)) {
            Ok(Blob::Content(content)) => {
                self.bytes_read += content.len() as u64;
                Read::Content(content)
            }
            Ok(Blob::TooLarge { size }) => {
                self.bytes_read = self.bytes_read.saturating_add(size);
                if size <= MAX_BLOB_BYTES && !self.left_out.iter().any(LeftOut::is_read_limit) {
                    self.left_out.push(LeftOut::ReadLimit);
                }
                Read::NotKept
            }
            Err(BlobError::NotFound { .. }) => {
                self.left_out.push(LeftOut::NotInClone { path: path.to_owned() });
                Read::Unreadable
            }
            Err(BlobError::Git(error)) => self.unreadable(path, error),
        }
    }

    fn unreadable(&mut self, path: &str, error: GitError) -> Read {
        self.left_out.push(LeftOut::Unreadable { path: path.to_owned(), error });
        Read::Unreadable
    }
}

/// `lines` of a file whose lines are `content`, escaped and cut to [`MAX_LINE_BYTES`].
fn numbered(content: &[&[u8]], lines: &RangeInclusive<u32>) -> Vec<NumberedLine> {
    lines
        .clone()
        .map_while(|number| {
            let raw = content.get(usize::try_from(number.checked_sub(1)?).ok()?)?;
            let escaped = escape_for_prompt(&String::from_utf8_lossy(raw)).into_owned();
            let text = truncate::to_bytes_marked(&escaped, MAX_LINE_BYTES);
            Some(NumberedLine { number, text })
        })
        .collect()
}

fn lines_of(content: &[u8]) -> Vec<&[u8]> {
    let body = content.strip_suffix(b"\n").unwrap_or(content);
    if body.is_empty() {
        return Vec::new();
    }
    body.split(|byte| *byte == b'\n').collect()
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::Path;
    use std::process::Command;

    use tempfile::TempDir;

    use super::*;

    fn run_git(dir: &Path, args: &[&str]) -> String {
        let output = Command::new("git")
            .args(args)
            .current_dir(dir)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_AUTHOR_NAME", "Ada Author")
            .env("GIT_AUTHOR_EMAIL", "ada@example.com")
            .env("GIT_COMMITTER_NAME", "Cy Committer")
            .env("GIT_COMMITTER_EMAIL", "cy@example.com")
            .output()
            .expect("git runs");
        assert!(output.status.success(), "git failed: {}", String::from_utf8_lossy(&output.stderr));
        String::from_utf8(output.stdout).expect("utf-8 output").trim_end().to_owned()
    }

    /// A repository with one commit of `files`, and that commit.
    fn committed(files: &[(&str, &str)]) -> (TempDir, Repo, String) {
        let dir = TempDir::new().expect("temp dir");
        run_git(dir.path(), &["init", "-q", "-b", "main"]);
        for (path, contents) in files {
            fs::write(dir.path().join(path), contents).expect("write file");
        }
        run_git(dir.path(), &["add", "-A"]);
        run_git(dir.path(), &["commit", "-q", "-m", "Commit"]);
        let commit = run_git(dir.path(), &["rev-parse", "HEAD"]);
        let repo = Repo::discover(dir.path()).expect("discover");
        (dir, repo, commit)
    }

    fn site(path: &str, line: u32) -> Site {
        Site { path: path.to_owned(), line, call: true, meaning: Meaning::Unknown }
    }

    /// The path and line of each site `read` holds, and the lines around it.
    fn shown(read: &SitesRead) -> Vec<(&str, u32, Vec<&str>)> {
        read.sites
            .iter()
            .map(|site| {
                let around = site.around.iter().map(|line| line.text.as_str()).collect();
                (site.path.as_str(), site.line, around)
            })
            .collect()
    }

    #[test]
    fn each_file_is_read_once_and_files_past_the_bytes_allowed_are_not_shown() {
        let (_dir, repo, commit) = committed(&[("a.rs", "one\ntwo\n"), ("b.rs", "three\n")]);
        let mut reader = SiteReader::new(&repo, &commit);
        reader.max_bytes_read = 10;

        let first = reader.call_sites(&[site("a.rs", 1)], &[]);
        let again = reader.call_sites(&[site("a.rs", 2), site("b.rs", 1)], &[]);

        assert_eq!(shown(&first), [("a.rs", 1, vec!["one", "two"])]);
        assert_eq!((shown(&again), again.others), (vec![("a.rs", 2, vec!["one", "two"])], 1));
        assert_eq!(reader.bytes_read, 8 + 6);
        assert_eq!(
            reader.left_out.iter().map(ToString::to_string).collect::<Vec<_>>(),
            ["code in files read past the first 32 MiB is not shown"]
        );
    }

    #[test]
    fn sites_past_the_first_twenty_tried_are_not_read() {
        let (_dir, repo, commit) = committed(&[("a.rs", "one\n")]);
        let tried = |missing: u32| {
            let mut sites: Vec<Site> =
                (0..missing).map(|n| site(&format!("gone{n}.rs"), 1)).collect();
            sites.push(site("a.rs", 1));
            let mut reader = SiteReader::new(&repo, &commit);
            let read = reader.call_sites(&sites, &[]);
            (read.sites.len(), read.others)
        };

        assert_eq!(tried(20), (0, 21));
        assert_eq!(tried(19), (1, 19));
    }

    #[test]
    fn a_site_that_seems_to_mean_another_symbol_is_read_only_without_a_better_one() {
        let (_dir, repo, commit) = committed(&[("a.rs", "one\ntwo\n")]);
        let doubtful = Site { meaning: Meaning::SeemsAnother, ..site("a.rs", 2) };
        let mut reader = SiteReader::new(&repo, &commit);

        let with_better = reader.call_sites(&[site("a.rs", 1), doubtful.clone()], &[]);
        let alone = reader.call_sites(&[site("gone.rs", 1), doubtful], &[]);

        let lines = |read: &SitesRead| -> Vec<u32> { read.sites.iter().map(|s| s.line).collect() };
        assert_eq!((lines(&with_better), with_better.others), (vec![1], 1));
        assert_eq!((lines(&alone), alone.others), (vec![2], 1));
    }

    #[test]
    fn a_file_whose_content_the_clone_lacks_is_said_to_be_not_in_it() {
        use std::io::Write as _;
        let (dir, repo, _) = committed(&[("a.rs", "one\n")]);
        let present = run_git(dir.path(), &["rev-parse", "HEAD:a.rs"]);
        let listing =
            format!("100644 blob {present}\ta.rs\n100644 blob {}\tabsent.rs\n", "1".repeat(40));
        let mut mktree = Command::new("git")
            .args(["mktree", "--missing"])
            .current_dir(dir.path())
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .spawn()
            .expect("git runs");
        mktree.stdin.take().expect("stdin").write_all(listing.as_bytes()).expect("write");
        let output = mktree.wait_with_output().expect("git mktree");
        let tree = String::from_utf8(output.stdout).expect("utf-8").trim_end().to_owned();
        let mut reader = SiteReader::new(&repo, &tree);

        let read = reader.call_sites(&[site("absent.rs", 1), site("a.rs", 1)], &[]);

        assert_eq!(shown(&read), [("a.rs", 1, vec!["one"])]);
        assert_eq!(
            reader.left_out.iter().map(ToString::to_string).collect::<Vec<_>>(),
            ["absent.rs: it is not in this partial clone, so its code is not read"]
        );
    }
}
