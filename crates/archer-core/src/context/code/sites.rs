//! Reading code out of the new tree: the places that may use a changed symbol, as excerpts,
//! and short definitions.

use std::collections::HashMap;
use std::fmt::Write as _;
use std::ops::RangeInclusive;

use super::LeftOut;
use crate::diff::{escape_for_prompt, escape_path};
use crate::git::{Blob, BlobError, BlobId, BlobReader, GitError, Repo};
use crate::truncate;

/// Call sites shown per symbol, as `docs/context.md` says.
pub(super) const MAX_SITES: usize = 5;
/// Call sites read per symbol before giving up on filling [`MAX_SITES`], so that sites in
/// files too large or gone cannot make one symbol read many files.
pub(super) const MAX_SITES_TRIED: usize = 20;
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
/// What separates the number of a line of an excerpt from its content.
const NUMBER_SEPARATOR: &str = "  \t";

/// A place that may use a changed symbol.
#[derive(Clone)]
pub(super) struct Site {
    /// In the new tree.
    pub(super) path: String,
    pub(super) line: u32,
    /// Whether the index saw a call there, rather than another use.
    pub(super) call: bool,
}

/// Lines of one file around one or more sites.
pub(super) struct Excerpt {
    pub(super) text: String,
    /// How many sites it shows.
    pub(super) sites: usize,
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

    /// Excerpts of the first [`MAX_SITES`] of `sites` that can be read, trying at most
    /// [`MAX_SITES_TRIED`]. Sites whose lines overlap or touch share one excerpt.
    pub(super) fn excerpts(&mut self, sites: &[Site]) -> Vec<Excerpt> {
        let mut windows: Vec<Window<'_>> = Vec::new();
        let mut shown = 0;
        for site in sites.iter().take(MAX_SITES_TRIED) {
            if shown == MAX_SITES {
                break;
            }
            let Some(content) = self.content(&site.path) else { continue };
            let count = lines_of(content).len();
            let Ok(count) = u32::try_from(count) else { continue };
            if site.line == 0 || site.line > count {
                continue;
            }
            shown += 1;
            let first = site.line.saturating_sub(SITE_CONTEXT_LINES).max(1);
            let last = site.line.saturating_add(SITE_CONTEXT_LINES).min(count);
            windows.push(Window { path: &site.path, first, last, sites: vec![site.line] });
            merge_touching(&mut windows);
        }
        windows
            .iter()
            .filter_map(|window| {
                let content = self.content(window.path)?;
                Some(Excerpt { text: window.render(content), sites: window.sites.len() })
            })
            .collect()
    }

    /// The path and first line of `lines`, then those lines of the file at `path`, numbered
    /// as in the diff. `None` when the file cannot be shown or ends before them.
    pub(super) fn numbered(&mut self, path: &str, lines: &RangeInclusive<u32>) -> Option<String> {
        let content = lines_of(self.content(path)?);
        if usize::try_from(*lines.end()).ok()? > content.len() {
            return None;
        }
        let mut text = format!("{}:{}", escape_path(path), lines.start());
        push_numbered(&mut text, &content, lines);
        Some(text)
    }

    /// Whether `line` of the file at `path` is inside braces that start before it and end on
    /// the line `end`, which starts with the closing one.
    pub(super) fn is_in_braces_closed_on(&mut self, path: &str, line: u32, end: u32) -> bool {
        let Some(content) = self.content(path).map(lines_of) else { return false };
        let line_at = |number: u32| {
            let raw = content.get(usize::try_from(number.checked_sub(1)?).ok()?)?;
            Some(raw.trim_ascii())
        };
        let between = (line..end).filter_map(line_at);
        line_at(end).is_some_and(|raw| raw.starts_with(b"}"))
            && between.into_iter().all(|raw| !raw.contains(&b'{') && !raw.contains(&b'}'))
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

/// Lines of one file around the sites in it, all 1-based.
struct Window<'s> {
    path: &'s str,
    first: u32,
    last: u32,
    sites: Vec<u32>,
}

impl Window<'_> {
    /// The path and the sites' lines, then the lines around them, numbered as in the diff.
    fn render(&self, content: &[u8]) -> String {
        let mut sites = self.sites.clone();
        sites.sort_unstable();
        let sites: Vec<String> = sites.iter().map(ToString::to_string).collect();
        let mut text = format!("{}:{}", escape_path(self.path), sites.join(", "));
        push_numbered(&mut text, &lines_of(content), &(self.first..=self.last));
        text
    }
}

/// Adds `lines` of a file whose lines are `content` to `text`, each on a line of its own
/// after its number, escaped and cut to [`MAX_LINE_BYTES`].
fn push_numbered(text: &mut String, content: &[&[u8]], lines: &RangeInclusive<u32>) {
    let width = lines.end().to_string().len();
    for number in lines.clone() {
        let raw = number.checked_sub(1).and_then(|at| content.get(usize::try_from(at).ok()?));
        let Some(raw) = raw else { break };
        let shown = truncate::to_bytes_marked(
            &escape_for_prompt(&String::from_utf8_lossy(raw)),
            MAX_LINE_BYTES,
        );
        let _ = write!(text, "\n{number:>width$}{NUMBER_SEPARATOR}{shown}");
    }
}

/// A line of an excerpt without the number [`Window::render`] puts in front of it. A line
/// with no number, such as the heading that names the path and sites, is kept whole.
pub(crate) fn unnumbered(line: &str) -> &str {
    match line.split_once(NUMBER_SEPARATOR) {
        Some((number, content)) if is_line_number(number.trim_start_matches(' ')) => content,
        _ => line,
    }
}

fn is_line_number(text: &str) -> bool {
    !text.is_empty() && text.bytes().all(|byte| byte.is_ascii_digit())
}

/// Merges windows of the same file whose lines overlap or touch, until none do. A merged
/// window keeps the place of the earlier one, so excerpts stay in the order of their best
/// site.
fn merge_touching(windows: &mut Vec<Window<'_>>) {
    while let Some((into, from)) = touching_pair(windows) {
        let from = windows.remove(from);
        let into = &mut windows[into];
        into.first = into.first.min(from.first);
        into.last = into.last.max(from.last);
        into.sites.extend(from.sites);
    }
}

fn touching_pair(windows: &[Window<'_>]) -> Option<(usize, usize)> {
    (0..windows.len()).find_map(|a| {
        let touches = |b: &Window<'_>| {
            windows[a].path == b.path
                && windows[a].first <= b.last.saturating_add(1)
                && b.first <= windows[a].last.saturating_add(1)
        };
        (a + 1..windows.len()).find(|&b| touches(&windows[b])).map(|b| (a, b))
    })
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
        Site { path: path.to_owned(), line, call: true }
    }

    fn texts(excerpts: &[Excerpt]) -> Vec<&str> {
        excerpts.iter().map(|excerpt| excerpt.text.as_str()).collect()
    }

    #[test]
    fn unnumbered_lines_of_an_excerpt_are_the_lines_of_the_file() {
        let content = "\tcode  \there\n".repeat(10);
        let window = Window { path: "a.rs", first: 8, last: 10, sites: vec![9] };

        let excerpt = window.render(content.as_bytes());

        let lines: Vec<&str> = excerpt.lines().map(unnumbered).collect();
        assert_eq!(lines, ["a.rs:9", "\tcode  \there", "\tcode  \there", "\tcode  \there"]);
    }

    #[test]
    fn each_file_is_read_once_and_files_past_the_bytes_allowed_are_not_shown() {
        let (_dir, repo, commit) = committed(&[("a.rs", "one\ntwo\n"), ("b.rs", "three\n")]);
        let mut reader = SiteReader::new(&repo, &commit);
        reader.max_bytes_read = 10;

        let first = reader.excerpts(&[site("a.rs", 1)]);
        let again = reader.excerpts(&[site("a.rs", 2), site("b.rs", 1)]);

        assert_eq!(texts(&first), ["a.rs:1\n1  \tone\n2  \ttwo"]);
        assert_eq!(texts(&again), ["a.rs:2\n1  \tone\n2  \ttwo"]);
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
            reader.excerpts(&sites).into_iter().map(|excerpt| excerpt.text).collect::<Vec<_>>()
        };

        assert_eq!(tried(20), [] as [&str; 0]);
        assert_eq!(tried(19), ["a.rs:1\n1  \tone"]);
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

        let excerpts = reader.excerpts(&[site("absent.rs", 1), site("a.rs", 1)]);

        assert_eq!(texts(&excerpts), ["a.rs:1\n1  \tone"]);
        assert_eq!(
            reader.left_out.iter().map(ToString::to_string).collect::<Vec<_>>(),
            ["absent.rs: it is not in this partial clone, so its code is not read"]
        );
    }
}
