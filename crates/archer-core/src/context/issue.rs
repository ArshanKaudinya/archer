//! The GitHub issue a change links to, fetched with `gh` only when the user turned on
//! `context.github_issues`: the one use of the network the context engine makes.

use std::ffi::OsStr;
use std::fmt::Write as _;
use std::process::{Command, Stdio};
use std::time::Duration;

use serde::Deserialize;

use super::intent::cut;
use crate::diff::escape_for_prompt;
use crate::escape;
use crate::git::{REPOSITORY_ENV_VARS, Repo};
use crate::process::{self, Failure, Limits};

/// How long `gh` may take to answer.
pub(super) const TIME_LIMIT: Duration = Duration::from_secs(10);

/// What is read of gh's answer. An issue body is at most 65,536 characters, which JSON
/// escaping can make a few hundred KiB, so a longer answer is not one gh printed for us.
const MAX_STDOUT_BYTES: usize = 1 << 20;
const MAX_STDERR_BYTES: usize = 64 * 1024;
const MAX_STDERR_EXCERPT_BYTES: usize = 200;
const MAX_TITLE_BYTES: usize = 256;
const MAX_STATE_BYTES: usize = 16;
const MAX_BODY_BYTES: usize = 4 * 1024;

/// The words before an issue number that close it on GitHub, which make it the one a
/// commit is about.
const CLOSING_WORDS: [&str; 9] =
    ["close", "closes", "closed", "fix", "fixes", "fixed", "resolve", "resolves", "resolved"];

/// Why the linked issue could not be fetched. None of these fails a review.
#[derive(Debug, thiserror::Error)]
pub(crate) enum IssueError {
    /// No `gh` program was found outside the repository.
    #[error(
        "issue #{number} could not be fetched: gh is not installed, or not on PATH; install \
         GitHub's gh and run `gh auth login`, or turn off context.github_issues"
    )]
    NotInstalled {
        /// The issue.
        number: u64,
    },
    /// `gh` did not answer in time and was stopped.
    #[error("issue #{number} could not be fetched: gh did not answer within {} s", limit.as_secs())]
    TimedOut {
        /// The issue.
        number: u64,
        /// The time it was given.
        limit: Duration,
    },
    /// `gh` could not be started, or failed: not logged in, no such issue, no GitHub remote.
    #[error("issue #{number} could not be fetched: {detail}")]
    Failed {
        /// The issue.
        number: u64,
        /// What went wrong, with the start of gh's error output, already escaped.
        detail: String,
    },
    /// `gh` answered with something other than the JSON asked for.
    #[error("issue #{number} could not be fetched: gh's answer could not be read: {detail}")]
    Unreadable {
        /// The issue.
        number: u64,
        /// Why, without quoting the answer.
        detail: String,
    },
}

/// An issue as `gh issue view --json number,title,body,state` prints it.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Issue {
    number: u64,
    title: String,
    body: String,
    state: String,
}

impl Issue {
    /// The issue for the prompt: a line with its number, state and title, then its body on
    /// one line, cut to 4 KiB.
    pub(super) fn render(&self) -> String {
        let state =
            cut(escape_for_prompt(&self.state.to_lowercase()).into_owned(), MAX_STATE_BYTES);
        let title = cut(escape_for_prompt(&self.title).into_owned(), MAX_TITLE_BYTES);
        let mut text = format!("Linked issue #{} ({state}): {title}", self.number);
        let body = self.body.trim();
        if !body.is_empty() {
            let body = cut(escape_for_prompt(body).into_owned(), MAX_BODY_BYTES);
            let _ = write!(text, "\n{body}");
        }
        text
    }
}

/// The issue a change links to, or `None`: a reference in `message`, the newest commit's
/// message, else a number in `branch`.
///
/// In the message, a reference is a word that is `#123` or `GH-123` (in any case), once
/// leading `(` or `[` and trailing `.,;:!?)]` are set aside. A word is what lies between
/// whitespace, so `#123` inside a URL, a path or `owner/repo#123` is not one. Text between
/// backticks and lines inside a fenced code block are ignored. A reference after `fixes`,
/// `closes`, `resolves` or another of GitHub's closing words wins; otherwise the first.
///
/// In the branch, only its last `/`-separated part counts: `123-foo`, `123` or `issue-123`,
/// where the digits end the part or come before `-` or `_`.
pub(super) fn linked_number(message: Option<&str>, branch: Option<&str>) -> Option<u64> {
    message.and_then(number_in_message).or_else(|| branch.and_then(number_in_branch))
}

fn number_in_message(message: &str) -> Option<u64> {
    let mut first = None;
    let mut in_fence = false;
    for line in message.lines() {
        let trimmed = line.trim_start();
        if trimmed.starts_with("```") || trimmed.starts_with("~~~") {
            in_fence = !in_fence;
            continue;
        }
        if in_fence {
            continue;
        }
        let mut previous: Option<&str> = None;
        let outside_code = line.split('`').step_by(2);
        for word in outside_code.flat_map(str::split_whitespace) {
            if let Some(number) = reference(word) {
                let closes = previous.is_some_and(|before| {
                    let before = before.trim_end_matches(':');
                    CLOSING_WORDS.iter().any(|closing| before.eq_ignore_ascii_case(closing))
                });
                if closes {
                    return Some(number);
                }
                first = first.or(Some(number));
            }
            previous = Some(word);
        }
    }
    first
}

/// The number `word` refers to, when it is `#123` or `GH-123`.
fn reference(word: &str) -> Option<u64> {
    let word = word
        .trim_start_matches(['(', '['])
        .trim_end_matches(['.', ',', ';', ':', '!', '?', ')', ']']);
    let digits = word.strip_prefix('#').or_else(|| strip_prefix_ignoring_case(word, "gh-"))?;
    issue_number(digits)
}

fn number_in_branch(branch: &str) -> Option<u64> {
    let last = branch.rsplit('/').next()?;
    let name = strip_prefix_ignoring_case(last, "issue-").unwrap_or(last);
    let digits_end = name.find(|c: char| !c.is_ascii_digit()).unwrap_or(name.len());
    let (digits, rest) = name.split_at(digits_end);
    if !(rest.is_empty() || rest.starts_with(['-', '_'])) {
        return None;
    }
    issue_number(digits)
}

fn strip_prefix_ignoring_case<'a>(text: &'a str, prefix: &str) -> Option<&'a str> {
    let head = text.get(..prefix.len())?;
    head.eq_ignore_ascii_case(prefix).then(|| &text[prefix.len()..])
}

/// `digits` as an issue number: only ASCII digits, and not zero.
fn issue_number(digits: &str) -> Option<u64> {
    if digits.is_empty() || !digits.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    digits.parse().ok().filter(|&number| number > 0)
}

/// Fetches issue `number` with `gh issue view`, run in `repo`'s worktree so that gh picks
/// the repository from its remote. `gh` is looked for in `search_path` as the analyzers
/// are, never in a folder of the repository, and finds the `git` it runs in the same folders.
pub(super) fn fetch(
    number: u64,
    repo: &Repo,
    search_path: &OsStr,
    time_limit: Duration,
) -> Result<Issue, IssueError> {
    let folders = process::search_folders(search_path, &[repo.worktree(), repo.common_dir()]);
    let Some(gh) = process::find_in("gh", &folders) else {
        return Err(IssueError::NotInstalled { number });
    };
    let mut command = Command::new(gh);
    command
        .args(["issue", "view", &number.to_string(), "--json", "number,title,body,state"])
        .current_dir(repo.worktree())
        .stdin(Stdio::null())
        // Only a folder whose name holds the separator cannot be joined, and it cannot be on
        // a `PATH` either.
        .env("PATH", std::env::join_paths(&folders).unwrap_or_default())
        .env("GH_PROMPT_DISABLED", "1")
        .env("GH_NO_UPDATE_NOTIFIER", "1")
        .env("NO_COLOR", "1");
    for variable in REPOSITORY_ENV_VARS {
        command.env_remove(variable);
    }
    let limits =
        Limits { time: time_limit, stdout_bytes: MAX_STDOUT_BYTES, stderr_bytes: MAX_STDERR_BYTES };
    let finished = process::run(&mut command, None, limits).map_err(|failure| match failure {
        Failure::TimedOut => IssueError::TimedOut { number, limit: time_limit },
        Failure::Spawn(error) => IssueError::Failed {
            number,
            detail: format!("gh could not be started: {}", escape::for_display(&error.to_string())),
        },
        Failure::Io(error) => IssueError::Failed {
            number,
            detail: format!(
                "gh's output could not be read: {}",
                escape::for_display(&error.to_string())
            ),
        },
    })?;
    if !finished.status.success() {
        let stderr = String::from_utf8_lossy(&finished.stderr.bytes);
        let first_line = stderr.lines().map(str::trim).find(|line| !line.is_empty());
        let detail = match first_line {
            Some(line) => format!(
                "gh failed ({}): {}",
                finished.status,
                escape::for_display(&cut(line.to_owned(), MAX_STDERR_EXCERPT_BYTES))
            ),
            None => format!("gh failed ({}), with no error output", finished.status),
        };
        return Err(IssueError::Failed { number, detail });
    }
    if finished.stdout.cut {
        let detail = format!("it is over the {} MiB Archer reads", MAX_STDOUT_BYTES >> 20);
        return Err(IssueError::Unreadable { number, detail });
    }
    let issue: Issue =
        serde_json::from_slice(&finished.stdout.bytes).map_err(|error| IssueError::Unreadable {
            number,
            detail: format!(
                "it is not the JSON asked for, at line {} column {}",
                error.line(),
                error.column()
            ),
        })?;
    if issue.number != number {
        let detail = format!("it is about issue #{}", issue.number);
        return Err(IssueError::Unreadable { number, detail });
    }
    Ok(issue)
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::Path;
    use std::time::Instant;

    use tempfile::TempDir;

    use super::*;

    const LONG_ENOUGH: Duration = Duration::from_secs(60);

    #[test]
    fn a_closing_word_picks_its_reference_over_an_earlier_one() {
        let message = "Retry uploads\n\nSee #12 for the design.\nFixes #34.";

        assert_eq!(linked_number(Some(message), None), Some(34));
    }

    #[test]
    fn every_closing_word_counts_in_any_case_and_with_a_colon() {
        for message in [
            "See #1. close #7",
            "See #1. Closes #7",
            "See #1. closed #7",
            "See #1. fix #7",
            "See #1. FIXES #7",
            "See #1. fixed #7",
            "See #1. resolve #7",
            "See #1. Resolves: #7",
            "See #1. resolved GH-7",
        ] {
            assert_eq!(linked_number(Some(message), None), Some(7), "{message}");
        }
    }

    #[test]
    fn without_a_closing_word_the_first_reference_wins() {
        assert_eq!(linked_number(Some("Refs #12 and #34"), None), Some(12));
        assert_eq!(linked_number(Some("Add retry (#56)"), None), Some(56));
        assert_eq!(linked_number(Some("Add retry [GH-78]"), None), Some(78));
        assert_eq!(linked_number(Some("Add retry, gh-9!"), None), Some(9));
        assert_eq!(linked_number(Some("#5: crash on start"), None), Some(5));
    }

    #[test]
    fn a_number_that_is_not_a_whole_word_is_not_a_reference() {
        for message in [
            "See https://github.com/acme/shop/issues/12#issuecomment-34",
            "See https://example.com/page#123",
            "Bump acme/shop#45",
            "Use the colour x#123 here",
            "HTML entity &#123; is a brace",
            "Item #12a is odd",
            "Headings: # 12",
            "Zero #0 is not an issue",
            "Signed #+12",
            "Fix GH-",
        ] {
            assert_eq!(linked_number(Some(message), None), None, "{message}");
        }
    }

    #[test]
    fn a_reference_in_code_is_not_one() {
        let message = "Escape `#12` in the parser\n\n```\nlet x = \"fixes #34\";\n```\n\
                       ~~~\n#56\n~~~\nUse `a` and #78";

        assert_eq!(linked_number(Some(message), None), Some(78));
    }

    #[test]
    fn a_number_in_the_branch_counts_when_the_message_has_none() {
        for (branch, number) in [
            ("123-retry-uploads", Some(123)),
            ("ana/123-retry", Some(123)),
            ("feature/issue-45", Some(45)),
            ("Issue-45-retry", Some(45)),
            ("67", Some(67)),
            ("89_retry", Some(89)),
            ("main", None),
            ("release/1.2", None),
            ("2fa-login", None),
            ("123-retry/later", None),
            ("issue-", None),
            ("issue-0", None),
        ] {
            assert_eq!(linked_number(Some("Retry uploads"), Some(branch)), number, "{branch}");
        }
    }

    #[test]
    fn the_message_comes_before_the_branch() {
        assert_eq!(linked_number(Some("Fixes #1"), Some("2-retry")), Some(1));
        assert_eq!(linked_number(None, Some("2-retry")), Some(2));
        assert_eq!(linked_number(None, None), None);
    }

    #[test]
    fn renders_number_state_title_and_body_escaped() {
        let issue = Issue {
            number: 12,
            title: "Uploads \u{1b}[31mfail".to_owned(),
            body: "  Steps:\n1. upload\r\n2. wait\n\n".to_owned(),
            state: "OPEN".to_owned(),
        };

        assert_eq!(
            issue.render(),
            "Linked issue #12 (open): Uploads \\u{1b}[31mfail\nSteps:\\n1. upload\\r\\n2. wait"
        );
    }

    #[test]
    fn an_issue_without_a_body_is_one_line() {
        let issue = Issue {
            number: 12,
            title: "Uploads fail".to_owned(),
            body: String::new(),
            state: "CLOSED".to_owned(),
        };

        assert_eq!(issue.render(), "Linked issue #12 (closed): Uploads fail");
    }

    #[test]
    fn a_long_body_is_cut_to_4_kib() {
        let issue = Issue {
            number: 12,
            title: "t".to_owned(),
            body: "b".repeat(5000),
            state: "OPEN".to_owned(),
        };

        assert_eq!(
            issue.render(),
            format!("Linked issue #12 (open): t\n{} (cut)", "b".repeat(MAX_BODY_BYTES))
        );
    }

    /// A repository, and a folder holding only a fake `gh` that is the whole search path.
    struct Fixture {
        repo_dir: TempDir,
        repo: Repo,
        bin: TempDir,
    }

    impl Fixture {
        fn new(gh: &str) -> Self {
            let repo_dir = TempDir::new().unwrap();
            let status = Command::new("git")
                .args(["init", "-q", "-b", "main"])
                .current_dir(repo_dir.path())
                .env("GIT_CONFIG_GLOBAL", "/dev/null")
                .env("GIT_CONFIG_NOSYSTEM", "1")
                .env_remove("GIT_DIR")
                .status()
                .unwrap();
            assert!(status.success());
            let repo = Repo::discover(repo_dir.path()).unwrap();
            let bin = TempDir::new().unwrap();
            write_program(bin.path(), "gh", gh);
            Self { repo_dir, repo, bin }
        }

        fn fetch(&self, number: u64, time_limit: Duration) -> Result<Issue, IssueError> {
            fetch(number, &self.repo, self.bin.path().as_os_str(), time_limit)
        }
    }

    /// Writes an executable shell script. A child process writes it, so that no thread of the
    /// tests holds it open for writing when another runs it.
    fn write_program(folder: &Path, name: &str, script: &str) {
        let status = Command::new("sh")
            .args(["-c", r#"printf '%s\n' "$2" > "$1" && chmod 755 "$1""#, "sh"])
            .arg(folder.join(name))
            .arg(format!("#!/bin/sh\n{script}"))
            .status()
            .unwrap();
        assert!(status.success());
    }

    #[test]
    fn fetches_the_issue_with_gh_in_the_worktree() {
        let fixture = Fixture::new(
            r#"printf '%s\n' "$PWD" "$@" > "$0.called"
printf '%s' '{"number":12,"title":"Uploads fail","body":"On slow networks.","state":"OPEN"}'"#,
        );

        let issue = fixture.fetch(12, LONG_ENOUGH).unwrap();

        assert_eq!(issue.render(), "Linked issue #12 (open): Uploads fail\nOn slow networks.");
        let called = fs::read_to_string(fixture.bin.path().join("gh.called")).unwrap();
        let worktree = fixture.repo_dir.path().canonicalize().unwrap();
        assert_eq!(
            called,
            format!("{}\nissue\nview\n12\n--json\nnumber,title,body,state\n", worktree.display())
        );
    }

    #[test]
    fn gh_finds_no_program_in_the_repository_and_no_other_repository() {
        let fixture = Fixture::new(
            r#"printf '%s\n' "$PATH" "${GIT_DIR-unset}" > "$0.env"
printf '%s' '{"number":12,"title":"t","body":"b","state":"OPEN"}'"#,
        );
        let inside = fixture.repo_dir.path().join("bin");
        fs::create_dir(&inside).unwrap();
        let search_path =
            std::env::join_paths([Path::new("bin"), &inside, fixture.bin.path()]).unwrap();

        fetch(12, &fixture.repo, &search_path, LONG_ENOUGH).unwrap();

        let env = fs::read_to_string(fixture.bin.path().join("gh.env")).unwrap();
        let outside = fixture.bin.path().canonicalize().unwrap();
        assert_eq!(env, format!("{}\nunset\n", outside.display()));
    }

    #[test]
    fn gh_ignores_an_inherited_git_directory() {
        // Setting the variable in this process would need `unsafe`, which the workspace
        // forbids, so another test runs in a child process that inherits it.
        let child = "context::issue::tests::\
                     gh_finds_no_program_in_the_repository_and_no_other_repository";
        let output = Command::new(std::env::current_exe().unwrap())
            .args([child, "--exact", "--test-threads=1"])
            .env("GIT_DIR", "/nonexistent")
            .output()
            .unwrap();

        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(output.status.success() && stdout.contains("1 passed"), "{stdout}");
    }

    #[test]
    fn an_unknown_issue_gives_the_start_of_gh_error() {
        let fixture = Fixture::new(
            "echo 'GraphQL: Could not resolve to an issue or pull request with the number of 404. (repository.issue)' >&2\n\
             echo 'second line' >&2\nexit 1",
        );

        let error = fixture.fetch(404, LONG_ENOUGH).unwrap_err();

        assert_eq!(
            error.to_string(),
            "issue #404 could not be fetched: gh failed (exit status: 1): GraphQL: Could not \
             resolve to an issue or pull request with the number of 404. (repository.issue)"
        );
    }

    #[test]
    fn a_failure_without_error_output_says_so() {
        let fixture = Fixture::new("exit 4");

        let error = fixture.fetch(12, LONG_ENOUGH).unwrap_err();

        assert_eq!(
            error.to_string(),
            "issue #12 could not be fetched: gh failed (exit status: 4), with no error output"
        );
    }

    #[test]
    fn gh_that_does_not_answer_in_time_is_stopped() {
        let fixture = Fixture::new("exec /bin/sleep 30");
        let started = Instant::now();

        let error = fixture.fetch(12, Duration::from_millis(100)).unwrap_err();

        assert!(matches!(error, IssueError::TimedOut { number: 12, .. }), "{error:?}");
        assert!(started.elapsed() < Duration::from_secs(10), "{:?}", started.elapsed());
    }

    #[test]
    fn an_answer_that_is_not_the_json_asked_for_is_unreadable() {
        for answer in [
            "not json",
            r#"{"number":12,"title":"t","body":"b"}"#,
            r#"{"number":12,"title":"t","body":"b","state":"OPEN","url":"u"}"#,
        ] {
            let fixture = Fixture::new(&format!("printf '%s' '{answer}'"));

            let error = fixture.fetch(12, LONG_ENOUGH).unwrap_err();

            assert!(matches!(error, IssueError::Unreadable { number: 12, .. }), "{error:?}");
        }
    }

    #[test]
    fn an_answer_about_another_issue_is_unreadable() {
        let fixture =
            Fixture::new(r#"printf '%s' '{"number":13,"title":"t","body":"b","state":"OPEN"}'"#);

        let error = fixture.fetch(12, LONG_ENOUGH).unwrap_err();

        assert_eq!(
            error.to_string(),
            "issue #12 could not be fetched: gh's answer could not be read: it is about issue #13"
        );
    }

    #[test]
    fn gh_inside_the_repository_is_never_run() {
        let fixture = Fixture::new("exit 0");
        let inside = fixture.repo_dir.path().join("bin");
        fs::create_dir(&inside).unwrap();
        write_program(&inside, "gh", "exit 0");

        let error = fetch(12, &fixture.repo, inside.as_os_str(), LONG_ENOUGH).unwrap_err();

        assert!(matches!(error, IssueError::NotInstalled { number: 12 }), "{error:?}");
    }
}
