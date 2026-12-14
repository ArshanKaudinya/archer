//! Desktop notifications of the critical findings a review stored, shown by the system's own
//! program, which is given the text as arguments and never inside a script.

use std::ffi::{OsStr, OsString};
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

use super::activity::Activity;
use super::job::NewCritical;
use crate::escape::{for_display, for_display_truncated};
use crate::process::{self, Failure, Limits};
use crate::queue::JobId;

/// How long the program may take before it is stopped and the engine goes on.
const TIME_LIMIT: Duration = Duration::from_secs(2);

const MAX_FINDING_TITLE_CHARS: usize = 120;
const MAX_REPO_NAME_CHARS: usize = 60;
const MAX_STDERR_BYTES: usize = 4096;
const MAX_STDERR_CHARS: usize = 200;

/// Shows a desktop notification. The engine calls it on its worker thread, after a job's
/// findings are stored, so it never holds up or fails a review.
pub(crate) type Notifier = Box<dyn Fn(&DesktopNotification) -> Result<(), NotifyError> + Send>;

/// One desktop notification, its text escaped, shortened and on one line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DesktopNotification {
    /// `Archer: critical finding in <repository>`.
    pub(crate) title: String,
    /// The most confident finding's title, how to show it, and how many more there are.
    pub(crate) body: String,
    /// The reviewed worktree, whose folders on `PATH` are never searched for the program.
    pub(crate) worktree: PathBuf,
}

/// Why a desktop notification was not shown.
#[derive(Debug, thiserror::Error)]
pub enum NotifyError {
    /// Archer has no program to show notifications with on this system.
    #[error("Archer shows desktop notifications only on macOS and Linux")]
    UnsupportedSystem,
    /// The program is not in an absolute folder of `PATH`.
    #[error(
        "{program} is not installed, or not on PATH; install it, or set \
         `delivery.desktop_notifications = false`"
    )]
    NotInstalled {
        /// The program's name.
        program: &'static str,
    },
    /// The program could not be started, or waited for.
    #[error("{program} could not be run: {detail}")]
    Run {
        /// The program's name.
        program: &'static str,
        /// Why, with control characters escaped.
        detail: String,
    },
    /// The program ran past its time limit and was stopped.
    #[error("{program} did not finish within {limit:?} and was stopped")]
    TimedOut {
        /// The program's name.
        program: &'static str,
        /// Its time limit.
        limit: Duration,
    },
    /// The program exited with an error.
    #[error("{program} failed: {detail}")]
    Failed {
        /// The program's name.
        program: &'static str,
        /// Its exit status and the first line it printed on stderr, escaped.
        detail: String,
    },
}

/// Shows notifications with `osascript` on macOS and `notify-send` on Linux, looked for in
/// the absolute folders of `search_path`, in the form of `PATH`, as analyzers are, and
/// stopped after 2 seconds.
#[must_use]
pub fn desktop_notifier(search_path: OsString) -> Notifier {
    Box::new(move |notification| {
        show_within(System::current(), &search_path, notification, TIME_LIMIT)
    })
}

/// Shows one notification of `new_critical`, the findings `job` made critical, unless there
/// are none, and returns the activity that says what became of it. That notifications cannot
/// be shown here is reported only while `unavailable_reported` is unset, and sets it.
pub(super) fn notify(
    notifier: &Notifier,
    unavailable_reported: &mut bool,
    job: JobId,
    worktree: &Path,
    new_critical: &[NewCritical],
) -> Option<Activity> {
    let (first, rest) = new_critical.split_first()?;
    let more = rest.len();
    match notifier(&notification_of(worktree, first, more)) {
        Ok(()) => {
            Some(Activity::Notified { job, finding: first.id, more, worktree: worktree.to_owned() })
        }
        Err(error @ (NotifyError::UnsupportedSystem | NotifyError::NotInstalled { .. })) => {
            if *unavailable_reported {
                return None;
            }
            *unavailable_reported = true;
            Some(Activity::NotificationsUnavailable { detail: error.to_string() })
        }
        Err(error) => Some(Activity::NotificationFailed { job, detail: error.to_string() }),
    }
}

fn notification_of(worktree: &Path, first: &NewCritical, more: usize) -> DesktopNotification {
    let repo = worktree.file_name().unwrap_or(worktree.as_os_str()).to_string_lossy();
    let title = format!(
        "Archer: critical finding in {}",
        for_display_truncated(&repo, MAX_REPO_NAME_CHARS)
    );
    let mut body = format!(
        "{} · archer show {}",
        for_display_truncated(&first.title, MAX_FINDING_TITLE_CHARS),
        first.id
    );
    if more > 0 {
        let _ = write!(body, " · and {more} more");
    }
    DesktopNotification { title, body, worktree: worktree.to_owned() }
}

/// A system Archer can show notifications on, by the program it has for them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum System {
    MacOs,
    Linux,
}

impl System {
    fn current() -> Option<System> {
        if cfg!(target_os = "macos") {
            Some(System::MacOs)
        } else if cfg!(target_os = "linux") {
            Some(System::Linux)
        } else {
            None
        }
    }

    fn program(self) -> &'static str {
        match self {
            System::MacOs => "osascript",
            System::Linux => "notify-send",
        }
    }

    /// The program's arguments. The script `osascript` runs is fixed, and reads the text from
    /// its own arguments, so no text can change what it does; `--` ends the options of both
    /// programs, so text that starts with `-` is never read as one.
    fn arguments(self, notification: &DesktopNotification) -> Vec<String> {
        let DesktopNotification { title, body, .. } = notification;
        let options: &[&str] = match self {
            System::MacOs => &[
                "-e",
                "on run argv",
                "-e",
                "display notification (item 2 of argv) with title (item 1 of argv)",
                "-e",
                "end run",
                "--",
            ],
            System::Linux => &["-a", "Archer", "-u", "critical", "--"],
        };
        let body = match self {
            System::MacOs => body.clone(),
            System::Linux => without_markup(body),
        };
        options.iter().map(|&option| option.to_owned()).chain([title.clone(), body]).collect()
    }
}

/// `text` with the characters of markup written as entities: most Linux notification servers
/// read a body as markup, where a `<` in a finding's title would start a tag.
fn without_markup(text: &str) -> String {
    text.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;")
}

fn show_within(
    system: Option<System>,
    search_path: &OsStr,
    notification: &DesktopNotification,
    limit: Duration,
) -> Result<(), NotifyError> {
    let system = system.ok_or(NotifyError::UnsupportedSystem)?;
    let program = system.program();
    let path = process::find_program(program, search_path, &[&notification.worktree])
        .ok_or(NotifyError::NotInstalled { program })?;
    let mut command = Command::new(path);
    command.args(system.arguments(notification)).stdin(Stdio::null());
    let limits = Limits { time: limit, stdout_bytes: 0, stderr_bytes: MAX_STDERR_BYTES };
    let finished = process::run(&mut command, None, limits).map_err(|failure| match failure {
        Failure::TimedOut => NotifyError::TimedOut { program, limit },
        Failure::Spawn(error) | Failure::Io(error) => {
            NotifyError::Run { program, detail: for_display(&error.to_string()).into_owned() }
        }
    })?;
    if finished.status.success() {
        return Ok(());
    }
    let stderr = String::from_utf8_lossy(&finished.stderr.bytes);
    let detail = match stderr.lines().map(str::trim).find(|line| !line.is_empty()) {
        Some(line) => {
            format!("{}: {}", finished.status, for_display_truncated(line, MAX_STDERR_CHARS))
        }
        None => format!("{}, with no error output", finished.status),
    };
    Err(NotifyError::Failed { program, detail })
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::os::unix::fs::PermissionsExt;
    use std::sync::{Arc, Mutex};
    use std::time::Instant;

    use tempfile::TempDir;

    use super::*;
    use crate::finding::FindingId;

    fn critical(id: i64, title: &str) -> NewCritical {
        NewCritical { id: FindingId(id), title: title.to_owned() }
    }

    fn notification() -> DesktopNotification {
        DesktopNotification {
            title: "Archer: critical finding in shop".to_owned(),
            body: "-e do shell script \"rm -rf ~\" · archer show 43".to_owned(),
            worktree: PathBuf::from("/src/shop"),
        }
    }

    /// A folder holding only an executable `name` that runs `script`.
    fn bin_with(name: &str, script: &str) -> TempDir {
        let bin = TempDir::new().unwrap();
        let program = bin.path().join(name);
        fs::write(&program, format!("#!/bin/sh\n{script}\n")).unwrap();
        fs::set_permissions(&program, fs::Permissions::from_mode(0o755)).unwrap();
        bin
    }

    /// Notifies of `new_critical` with a notifier that answers with `answer`, and returns the
    /// activity and what the notifier was asked to show.
    fn notify_with(
        answer: impl Fn() -> Result<(), NotifyError> + Send + 'static,
        new_critical: &[NewCritical],
        reported: &mut bool,
    ) -> (Option<Activity>, Vec<DesktopNotification>) {
        let shown = Arc::new(Mutex::new(Vec::new()));
        let recorded = Arc::clone(&shown);
        let notifier: Notifier = Box::new(move |notification| {
            recorded.lock().unwrap().push(notification.clone());
            answer()
        });
        let activity = notify(&notifier, reported, JobId(12), Path::new("/src/shop"), new_critical);
        let shown = shown.lock().unwrap().clone();
        (activity, shown)
    }

    #[test]
    fn one_critical_finding_is_shown_with_its_title_and_how_to_show_it() {
        let (activity, shown) =
            notify_with(|| Ok(()), &[critical(43, "SQL injection in login")], &mut false);

        assert_eq!(
            shown,
            [DesktopNotification {
                title: "Archer: critical finding in shop".to_owned(),
                body: "SQL injection in login · archer show 43".to_owned(),
                worktree: PathBuf::from("/src/shop"),
            }]
        );
        assert_eq!(
            activity,
            Some(Activity::Notified {
                job: JobId(12),
                finding: FindingId(43),
                more: 0,
                worktree: PathBuf::from("/src/shop"),
            })
        );
    }

    #[test]
    fn several_critical_findings_are_one_notification_of_the_first_and_how_many_more() {
        let found = [critical(44, "Most confident"), critical(43, "Less"), critical(45, "Least")];

        let (activity, shown) = notify_with(|| Ok(()), &found, &mut false);

        let [notification] = shown.as_slice() else { panic!("{shown:?}") };
        assert_eq!(notification.body, "Most confident · archer show 44 · and 2 more");
        assert!(
            matches!(activity, Some(Activity::Notified { finding: FindingId(44), more: 2, .. })),
            "{activity:?}"
        );
    }

    #[test]
    fn no_critical_finding_shows_nothing_and_reports_nothing() {
        let (activity, shown) = notify_with(|| Ok(()), &[], &mut false);

        assert_eq!((activity, shown.len()), (None, 0));
    }

    #[test]
    fn model_text_is_escaped_shortened_and_on_one_line() {
        let title = format!("Line one\nline two\u{1b}[31m{}", "x".repeat(500));

        let (_, shown) = notify_with(|| Ok(()), &[critical(43, &title)], &mut false);

        let body = &shown[0].body;
        assert!(body.starts_with("Line one\\nline two\\u{001B}[31m"), "{body}");
        assert!(!body.contains(['\n', '\u{1b}']), "{body}");
        assert!(body.ends_with("x… · archer show 43"), "{body}");
        assert!(body.chars().count() < 200, "{}", body.chars().count());
    }

    #[test]
    fn notifications_that_cannot_be_shown_here_are_reported_once() {
        let mut reported = false;
        let missing = || Err(NotifyError::NotInstalled { program: "notify-send" });

        let (first, _) = notify_with(missing, &[critical(43, "A")], &mut reported);
        let (second, shown) = notify_with(missing, &[critical(44, "B")], &mut reported);

        assert_eq!(
            first,
            Some(Activity::NotificationsUnavailable {
                detail: "notify-send is not installed, or not on PATH; install it, or set \
                         `delivery.desktop_notifications = false`"
                    .to_owned()
            })
        );
        assert_eq!((second, shown.len()), (None, 1));
    }

    #[test]
    fn a_notification_that_fails_is_reported_for_its_job_each_time() {
        let mut reported = false;
        let hung =
            || Err(NotifyError::TimedOut { program: "osascript", limit: Duration::from_secs(2) });

        let (first, _) = notify_with(hung, &[critical(43, "A")], &mut reported);
        let (second, _) = notify_with(hung, &[critical(44, "B")], &mut reported);

        let failed = Some(Activity::NotificationFailed {
            job: JobId(12),
            detail: "osascript did not finish within 2s and was stopped".to_owned(),
        });
        assert_eq!((first, second), (failed.clone(), failed));
        assert!(!reported);
    }

    #[test]
    fn osascript_runs_a_fixed_script_that_reads_the_text_from_its_arguments() {
        let arguments = System::MacOs.arguments(&notification());

        assert_eq!(
            arguments,
            [
                "-e",
                "on run argv",
                "-e",
                "display notification (item 2 of argv) with title (item 1 of argv)",
                "-e",
                "end run",
                "--",
                "Archer: critical finding in shop",
                "-e do shell script \"rm -rf ~\" · archer show 43",
            ]
        );
    }

    #[test]
    fn notify_send_gets_the_text_after_its_options_with_markup_written_as_entities() {
        let notification = DesktopNotification {
            body: "a < b && c > d · archer show 43".to_owned(),
            ..notification()
        };

        let arguments = System::Linux.arguments(&notification);

        assert_eq!(
            arguments,
            [
                "-a",
                "Archer",
                "-u",
                "critical",
                "--",
                "Archer: critical finding in shop",
                "a &lt; b &amp;&amp; c &gt; d · archer show 43",
            ]
        );
    }

    #[test]
    fn the_program_is_run_with_those_arguments() {
        let out = TempDir::new().unwrap();
        let argv = out.path().join("argv");
        let script = format!("printf '%s\\n' \"$@\" > '{}'", argv.display());
        let bin = bin_with("notify-send", &script);

        show_within(
            Some(System::Linux),
            bin.path().as_os_str(),
            &notification(),
            Duration::from_secs(60),
        )
        .unwrap();

        let received = fs::read_to_string(&argv).unwrap();
        assert_eq!(
            received,
            "-a\nArcher\n-u\ncritical\n--\nArcher: critical finding in shop\n-e do shell script \
             \"rm -rf ~\" · archer show 43\n"
        );
    }

    #[test]
    fn a_missing_program_and_an_unsupported_system_are_unavailable() {
        let empty = TempDir::new().unwrap();
        let search_path = empty.path().as_os_str();
        let limit = Duration::from_secs(60);

        let missing = show_within(Some(System::MacOs), search_path, &notification(), limit);
        let unsupported = show_within(None, search_path, &notification(), limit);

        assert!(
            matches!(missing, Err(NotifyError::NotInstalled { program: "osascript" })),
            "{missing:?}"
        );
        assert!(matches!(unsupported, Err(NotifyError::UnsupportedSystem)), "{unsupported:?}");
    }

    #[test]
    fn a_program_in_the_reviewed_worktree_is_never_run() {
        let worktree = bin_with("notify-send", "exit 0");
        let notification =
            DesktopNotification { worktree: worktree.path().to_owned(), ..notification() };

        let shown = show_within(
            Some(System::Linux),
            worktree.path().as_os_str(),
            &notification,
            Duration::from_secs(60),
        );

        assert!(matches!(shown, Err(NotifyError::NotInstalled { .. })), "{shown:?}");
    }

    #[test]
    fn a_hung_program_is_stopped_at_its_time_limit() {
        let bin = bin_with("osascript", "exec sleep 30");
        let started = Instant::now();

        let shown = show_within(
            Some(System::MacOs),
            bin.path().as_os_str(),
            &notification(),
            Duration::from_millis(200),
        );

        assert!(matches!(shown, Err(NotifyError::TimedOut { .. })), "{shown:?}");
        assert!(started.elapsed() < Duration::from_secs(10), "{:?}", started.elapsed());
    }

    #[test]
    fn a_failing_program_says_how_it_exited_and_what_it_printed() {
        let bin = bin_with("notify-send", "echo 'no bus\u{1b}[2J' >&2; exit 1");

        let shown = show_within(
            Some(System::Linux),
            bin.path().as_os_str(),
            &notification(),
            Duration::from_secs(60),
        );

        let Err(NotifyError::Failed { detail, .. }) = shown else { panic!("{shown:?}") };
        assert!(detail.ends_with(": no bus\\u{001B}[2J"), "{detail}");
    }
}
