//! The `line_history` items: the earlier commits on the lines a change modifies or removes,
//! marking those that fixed something.

use std::collections::HashSet;
use std::fmt::{self, Write as _};
use std::ops::RangeInclusive;
use std::time::{Duration, Instant};

use super::intent::cut;
use super::item::{Item, Source};
use crate::diff::{FileDiff, LineKind, escape_for_prompt, escape_path};
use crate::escape;
use crate::git::{CommitId, LineHistoryError, PastCommit, Repo};

/// Commits read per range.
const COMMITS_PER_RANGE: usize = 5;
/// Commits shown per file, newest first.
const COMMITS_PER_FILE: usize = 8;
/// Ranges whose history is read per change. Each is one `git log -L`, which can take a
/// second on a long history.
const MAX_CALLS: usize = 20;
/// The time all the ranges of a change share.
pub(super) const TIME_BUDGET: Duration = Duration::from_secs(5);
const MAX_SUBJECT_BYTES: usize = 200;
const SHORT_ID_LEN: usize = 12;
const FIX_MARK: &str = "[fix] ";

/// The change whose lines' history is read.
#[derive(Debug, Clone, Copy)]
pub struct Request<'a> {
    /// The repository.
    pub repo: &'a Repo,
    /// The commit on the old side of `files`, whose line numbers the history is read at.
    pub base: &'a CommitId,
    /// The change, as `Repo::diff` makes it.
    pub files: &'a [FileDiff],
}

/// The `line_history` items, and what could not be read.
#[derive(Debug)]
pub struct LineHistoryContext {
    /// One item per changed file with history, in the order of the files.
    pub items: Vec<Item>,
    /// What was left out, in the order it was found.
    pub left_out: Vec<LeftOut>,
}

/// Lines of the change whose history no item covers.
#[derive(Debug)]
pub enum LeftOut {
    /// Ranges past the first 20 read per change.
    Ranges {
        /// How many ranges.
        count: usize,
    },
    /// Ranges not read because the 5 s the whole change has were spent.
    OutOfTime {
        /// How many ranges.
        count: usize,
    },
    /// One range whose history could not be read, or took too long.
    Failed {
        /// The path on the old side.
        path: String,
        /// The lines on the old side.
        lines: RangeInclusive<u32>,
        /// Why.
        error: LineHistoryError,
    },
}

impl fmt::Display for LeftOut {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            LeftOut::Ranges { count } => write!(
                f,
                "changed lines past the first {MAX_CALLS} ranges have no history: {count} ranges"
            ),
            LeftOut::OutOfTime { count } => write!(
                f,
                "changed lines have no history once {} s were spent reading it: {count} ranges",
                TIME_BUDGET.as_secs()
            ),
            LeftOut::Failed { path, lines, error } => write!(
                f,
                "{} lines {} to {} have no history: {}",
                escape::for_display(path),
                lines.start(),
                lines.end(),
                escape::for_display(&error.to_string())
            ),
        }
    }
}

/// Builds one `line_history` item per changed file: the commits that last changed the lines
/// the change modifies or removes, read on the old side at `base`. Lines that were only
/// added have no history.
///
/// Each hunk gives one range, from its first to its last removed line, and ranges that touch
/// merge; since a hunk shows whole functions, a function gets one call. Each range gives at
/// most 5 commits; a file lists at most 8, each once, newest first, with its short id, its
/// author date in UTC, `[fix]` when its subject names a fix, and its subject.
///
/// At most 20 ranges are read per change, sharing 5 s. A range that fails or runs out of
/// time is reported in [`LineHistoryContext::left_out`], never as an error.
#[must_use]
pub fn items(request: &Request<'_>) -> LineHistoryContext {
    items_within(TIME_BUDGET, request)
}

/// [`items`], with every range sharing `budget`.
pub(super) fn items_within(budget: Duration, request: &Request<'_>) -> LineHistoryContext {
    let deadline = Instant::now().checked_add(budget);
    let mut items = Vec::new();
    let mut left_out = Vec::new();
    let (mut calls, mut past_cap, mut out_of_time) = (0, 0, 0);
    for file in request.files {
        let Some(old_path) = file.old_path.as_deref() else {
            continue;
        };
        let mut commits = Vec::new();
        for lines in old_ranges(file) {
            if calls == MAX_CALLS {
                past_cap += 1;
                continue;
            }
            let left = deadline
                .map_or(budget, |deadline| deadline.saturating_duration_since(Instant::now()));
            if left.is_zero() {
                out_of_time += 1;
                continue;
            }
            calls += 1;
            let history = request.repo.line_history(
                request.base,
                old_path,
                lines.clone(),
                COMMITS_PER_RANGE,
                left,
            );
            match history {
                Ok(found) => commits.extend(found),
                Err(error) => {
                    left_out.push(LeftOut::Failed { path: old_path.to_owned(), lines, error });
                }
            }
        }
        items.extend(file_item(file.path(), commits));
    }
    if past_cap > 0 {
        left_out.push(LeftOut::Ranges { count: past_cap });
    }
    if out_of_time > 0 {
        left_out.push(LeftOut::OutOfTime { count: out_of_time });
    }
    LineHistoryContext { items, left_out }
}

/// The old-side lines `file` modifies or removes: one range per hunk with removed lines,
/// from the first to the last, with ranges that touch or overlap merged.
fn old_ranges(file: &FileDiff) -> Vec<RangeInclusive<u32>> {
    let mut ranges: Vec<RangeInclusive<u32>> = Vec::new();
    for hunk in &file.hunks {
        let mut removed = hunk
            .lines
            .iter()
            .filter(|line| line.kind == LineKind::Removed)
            .filter_map(|line| line.old_no);
        let Some(first) = removed.next() else {
            continue;
        };
        let last = removed.next_back().unwrap_or(first);
        match ranges.last_mut() {
            Some(previous) if previous.end().saturating_add(1) >= first => {
                *previous = *previous.start()..=last.max(*previous.end());
            }
            _ => ranges.push(first..=last),
        }
    }
    ranges
}

/// The item for the file at `path`, listing `commits` once each, newest first, or `None`
/// when there are none.
fn file_item(path: &str, mut commits: Vec<PastCommit>) -> Option<Item> {
    let mut seen = HashSet::new();
    commits.retain(|commit| seen.insert(commit.id.clone()));
    commits.sort_by_key(|commit| std::cmp::Reverse(commit.author_time_ms));
    commits.truncate(COMMITS_PER_FILE);
    if commits.is_empty() {
        return None;
    }
    Some(Item::new(
        Source::LineHistory,
        format!("History of the changed lines in {}", escape_path(path)),
        vec![path.to_owned()],
        commit_lines(&commits),
    ))
}

/// One line per commit, in the order given: its short id, its author date in UTC, `[fix]`
/// when its subject names a fix, and its subject, escaped for the prompt and cut.
pub(crate) fn commit_lines(commits: &[PastCommit]) -> String {
    let mut text = String::new();
    for commit in commits {
        if !text.is_empty() {
            text.push('\n');
        }
        let id = commit.id.as_str();
        let short_id = id.get(..SHORT_ID_LEN).unwrap_or(id);
        let fix = if commit.is_fix { FIX_MARK } else { "" };
        let subject = cut(escape_for_prompt(&commit.subject).into_owned(), MAX_SUBJECT_BYTES);
        let _ = write!(text, "{short_id} {} {fix}{subject}", utc_date(commit.author_time_ms));
    }
    text
}

/// The UTC date of `millis` after the epoch, as `YYYY-MM-DD`, after Howard Hinnant's
/// `civil_from_days`.
fn utc_date(millis: i64) -> String {
    let days = millis.div_euclid(86_400_000);
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let day_of_era = z.rem_euclid(146_097);
    let year_of_era =
        (day_of_era - day_of_era / 1460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let month_from_march = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * month_from_march + 2) / 5 + 1;
    let month = if month_from_march < 10 { month_from_march + 3 } else { month_from_march - 9 };
    let year = year_of_era + era * 400 + i64::from(month <= 2);
    format!("{year:04}-{month:02}-{day:02}")
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::Path;
    use std::process::Command;

    use tempfile::TempDir;

    use super::*;
    use crate::diff::{Change, Hunk, Line};

    /// Longer than any test needs, so a loaded machine cannot run the ranges out of time.
    const LONG_ENOUGH: Duration = Duration::from_secs(600);
    const DAY: i64 = 86_400;
    /// 2025-12-06T05:46:40Z.
    const START: i64 = 1_765_000_000;

    fn git_at(dir: &Path, args: &[&str], time: i64) -> String {
        let date = format!("@{time} +0000");
        let output = Command::new("git")
            .args(args)
            .current_dir(dir)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_AUTHOR_NAME", "Ada")
            .env("GIT_AUTHOR_EMAIL", "ada@example.com")
            .env("GIT_AUTHOR_DATE", &date)
            .env("GIT_COMMITTER_NAME", "Ada")
            .env("GIT_COMMITTER_EMAIL", "ada@example.com")
            .env("GIT_COMMITTER_DATE", &date)
            .output()
            .unwrap();
        assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
        String::from_utf8(output.stdout).unwrap().trim_end().to_owned()
    }

    /// Commits `files` at `day` days after [`START`], and returns the commit's id.
    fn commit(dir: &Path, files: &[(&str, &str)], message: &str, day: i64) -> CommitId {
        for (path, content) in files {
            fs::write(dir.join(path), content).unwrap();
        }
        let time = START + day * DAY;
        git_at(dir, &["add", "-A"], time);
        git_at(dir, &["commit", "-q", "-m", message], time);
        git_at(dir, &["rev-parse", "HEAD"], time).parse().unwrap()
    }

    fn short(id: &CommitId) -> &str {
        &id.as_str()[..12]
    }

    fn numbered(lines: &[&str]) -> String {
        lines.join("\n") + "\n"
    }

    /// A diff of `old_path`, as `new_path`, with one hunk per entry of `hunks`, each removing
    /// the old-side lines listed and adding one line.
    fn diff(old_path: Option<&str>, new_path: &str, hunks: &[&[u32]]) -> FileDiff {
        let hunks = hunks
            .iter()
            .map(|removed| {
                let mut lines: Vec<Line> = removed
                    .iter()
                    .map(|&old_no| Line {
                        kind: LineKind::Removed,
                        old_no: Some(old_no),
                        new_no: None,
                        text: String::new(),
                    })
                    .collect();
                lines.push(Line {
                    kind: LineKind::Added,
                    old_no: None,
                    new_no: Some(1),
                    text: String::new(),
                });
                Hunk {
                    old_start: removed.first().copied().unwrap_or(1),
                    old_len: u32::try_from(removed.len()).unwrap(),
                    new_start: 1,
                    new_len: 1,
                    section: String::new(),
                    lines,
                }
            })
            .collect();
        FileDiff {
            old_path: old_path.map(str::to_owned),
            new_path: Some(new_path.to_owned()),
            change: if old_path.is_some() { Change::Modified } else { Change::Added },
            binary: false,
            hunks,
        }
    }

    fn texts(context: &LineHistoryContext) -> Vec<(&str, &[String], &str)> {
        context.items.iter().map(|item| (item.title(), item.paths(), item.text())).collect()
    }

    #[test]
    fn a_hunk_gives_one_range_from_its_first_to_its_last_removed_line() {
        let file = FileDiff {
            hunks: vec![Hunk {
                old_start: 1,
                old_len: 6,
                new_start: 1,
                new_len: 6,
                section: String::new(),
                lines: [
                    (LineKind::Context, Some(1), Some(1)),
                    (LineKind::Removed, Some(2), None),
                    (LineKind::Added, None, Some(2)),
                    (LineKind::Context, Some(3), Some(3)),
                    (LineKind::Context, Some(4), Some(4)),
                    (LineKind::Removed, Some(5), None),
                    (LineKind::Context, Some(6), Some(5)),
                ]
                .map(|(kind, old_no, new_no)| Line { kind, old_no, new_no, text: String::new() })
                .to_vec(),
            }],
            ..diff(Some("a.rs"), "a.rs", &[])
        };

        assert_eq!(old_ranges(&file), [2..=5]);
    }

    #[test]
    fn ranges_that_touch_or_overlap_merge_and_others_stay_apart() {
        let file = diff(Some("a.rs"), "a.rs", &[&[2, 3], &[4, 6], &[6], &[9], &[20, 21]]);

        assert_eq!(old_ranges(&file), [2..=6, 9..=9, 20..=21]);
    }

    #[test]
    fn hunks_that_only_add_lines_have_no_range() {
        let file = diff(Some("a.rs"), "a.rs", &[&[], &[4], &[]]);

        assert_eq!(old_ranges(&file), [4..=4]);
    }

    #[test]
    fn lists_the_commits_on_the_changed_lines_newest_first_marking_fixes() {
        let dir = TempDir::new().unwrap();
        let path = dir.path();
        git_at(path, &["init", "-q", "-b", "main"], START);
        let add = commit(path, &[("a.rs", &numbered(&["1", "2", "3"]))], "Add a", 0);
        let fix =
            commit(path, &[("a.rs", &numbered(&["1", "two", "3"]))], "Fix the \u{1b}[31mtwo", 1);
        let other = commit(path, &[("a.rs", &numbered(&["one", "two", "3"]))], "Name one", 2);
        let repo = Repo::discover(path).unwrap();
        let files = [diff(Some("a.rs"), "b.rs", &[&[2]])];

        let context =
            items_within(LONG_ENOUGH, &Request { repo: &repo, base: &other, files: &files });

        let expected = format!(
            "{} 2025-12-07 [fix] Fix the \\u{{1b}}[31mtwo\n{} 2025-12-06 Add a",
            short(&fix),
            short(&add)
        );
        assert_eq!(
            texts(&context),
            [("History of the changed lines in b.rs", &["b.rs".to_owned()][..], expected.as_str())]
        );
        assert!(context.left_out.is_empty(), "{:?}", context.left_out);
    }

    #[test]
    fn a_commit_on_several_ranges_of_a_file_is_listed_once() {
        let dir = TempDir::new().unwrap();
        let path = dir.path();
        git_at(path, &["init", "-q", "-b", "main"], START);
        let lines = ["1", "2", "3", "4", "5", "6"];
        let add = commit(path, &[("a.rs", &numbered(&lines))], "Add a", 0);
        let both = commit(
            path,
            &[("a.rs", &numbered(&["1", "B", "3", "4", "E", "6"]))],
            "Change both ends",
            1,
        );
        let repo = Repo::discover(path).unwrap();
        let files = [diff(Some("a.rs"), "a.rs", &[&[2], &[5]])];

        let context =
            items_within(LONG_ENOUGH, &Request { repo: &repo, base: &both, files: &files });

        let expected = format!(
            "{} 2025-12-07 Change both ends\n{} 2025-12-06 Add a",
            short(&both),
            short(&add)
        );
        assert_eq!(context.items.len(), 1);
        assert_eq!(context.items[0].text(), expected);
    }

    #[test]
    fn a_file_lists_at_most_8_commits_the_newest() {
        let many: Vec<_> = (0..12)
            .map(|day| PastCommit {
                id: format!("{day:040x}").parse().unwrap(),
                subject: format!("Day {day}"),
                author_time_ms: (START + day * DAY) * 1000,
                is_fix: false,
            })
            .collect();

        let item = file_item("a.rs", many).unwrap();

        let subjects: Vec<&str> = item.text().lines().map(|line| &line[24..]).collect();
        assert_eq!(
            subjects,
            ["Day 11", "Day 10", "Day 9", "Day 8", "Day 7", "Day 6", "Day 5", "Day 4"]
        );
    }

    #[test]
    fn added_files_and_files_without_history_have_no_item() {
        let dir = TempDir::new().unwrap();
        let path = dir.path();
        git_at(path, &["init", "-q", "-b", "main"], START);
        let base = commit(path, &[("a.rs", "1\n")], "Add a", 0);
        let repo = Repo::discover(path).unwrap();
        let files = [diff(None, "new.rs", &[&[]]), diff(Some("a.rs"), "a.rs", &[&[]])];

        let context =
            items_within(LONG_ENOUGH, &Request { repo: &repo, base: &base, files: &files });

        assert!(context.items.is_empty());
        assert!(context.left_out.is_empty(), "{:?}", context.left_out);
    }

    #[test]
    fn a_range_that_fails_is_left_out_and_the_rest_are_still_read() {
        let dir = TempDir::new().unwrap();
        let path = dir.path();
        git_at(path, &["init", "-q", "-b", "main"], START);
        let add = commit(path, &[("a.rs", "1\n2\n")], "Add a", 0);
        let repo = Repo::discover(path).unwrap();
        let files =
            [diff(Some("gone.rs"), "gone.rs", &[&[1]]), diff(Some("a.rs"), "a.rs", &[&[2]])];

        let context =
            items_within(LONG_ENOUGH, &Request { repo: &repo, base: &add, files: &files });

        assert_eq!(context.items.len(), 1);
        assert_eq!(context.items[0].text(), format!("{} 2025-12-06 Add a", short(&add)));
        assert_eq!(context.left_out.len(), 1);
        assert_eq!(
            context.left_out[0].to_string(),
            format!(
                "gone.rs lines 1 to 1 have no history: `gone.rs` does not exist in commit {add}; \
                 ask about a path the commit has"
            )
        );
    }

    #[test]
    fn at_most_20_ranges_are_read_per_change() {
        let dir = TempDir::new().unwrap();
        let path = dir.path();
        git_at(path, &["init", "-q", "-b", "main"], START);
        let lines: Vec<String> = (1..=50).map(|line| line.to_string()).collect();
        let lines: Vec<&str> = lines.iter().map(String::as_str).collect();
        let add = commit(path, &[("a.rs", &numbered(&lines))], "Add a", 0);
        let repo = Repo::discover(path).unwrap();
        let every_other: Vec<[u32; 1]> = (0..23).map(|range| [1 + 2 * range]).collect();
        let hunks: Vec<&[u32]> = every_other.iter().map(|line| &line[..]).collect();
        let files = [diff(Some("a.rs"), "a.rs", &hunks)];

        let context =
            items_within(LONG_ENOUGH, &Request { repo: &repo, base: &add, files: &files });

        assert_eq!(context.items.len(), 1);
        assert_eq!(
            context.left_out.iter().map(ToString::to_string).collect::<Vec<_>>(),
            ["changed lines past the first 20 ranges have no history: 3 ranges"]
        );
    }

    #[test]
    fn the_ranges_share_one_time_budget() {
        let dir = TempDir::new().unwrap();
        let path = dir.path();
        git_at(path, &["init", "-q", "-b", "main"], START);
        let add = commit(path, &[("a.rs", "1\n2\n3\n"), ("b.rs", "1\n")], "Add a and b", 0);
        let repo = Repo::discover(path).unwrap();
        let files =
            [diff(Some("a.rs"), "a.rs", &[&[1], &[3]]), diff(Some("b.rs"), "b.rs", &[&[1]])];

        let context =
            items_within(Duration::ZERO, &Request { repo: &repo, base: &add, files: &files });

        assert!(context.items.is_empty());
        assert_eq!(
            context.left_out.iter().map(ToString::to_string).collect::<Vec<_>>(),
            ["changed lines have no history once 5 s were spent reading it: 3 ranges"]
        );
    }

    #[test]
    fn dates_are_utc_days() {
        assert_eq!(utc_date(0), "1970-01-01");
        assert_eq!(utc_date(-1), "1969-12-31");
        assert_eq!(utc_date(1_700_000_000_000), "2023-11-14");
        assert_eq!(utc_date(951_782_400_000), "2000-02-29");
        assert_eq!(utc_date(4_107_542_399_000), "2100-02-28");
    }
}
