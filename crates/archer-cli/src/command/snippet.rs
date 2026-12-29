//! The code around a finding, read from the commit it was found in and never from the
//! worktree, so that its lines are the ones the finding names.

use std::io;
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread;
use std::time::{Duration, Instant};

use archer_core::engine;
use archer_core::escape;
use archer_core::finding::Finding;
use archer_core::store::Store;

/// How many lines are shown before the finding's own, and after them.
const CONTEXT_LINES: usize = 4;
/// At most this many of the finding's own lines are shown.
const MAX_FINDING_LINES: usize = 24;
/// At most this many characters of a line are shown.
const MAX_LINE_CHARS: usize = 400;
/// A larger file is not read.
const MAX_FILE_BYTES: u64 = 2 * 1024 * 1024;
const TAB_AS_SPACES: &str = "    ";
/// How soon a screen that waits for code looks for it again.
const LOOK_EVERY: Duration = Duration::from_millis(30);

/// Consecutive lines of a file, some of them the finding's.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Snippet {
    pub(crate) lines: Vec<CodeLine>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct CodeLine {
    pub(crate) number: usize,
    /// Escaped, without the indentation every line of the snippet has.
    pub(crate) text: String,
    /// Whether the finding is about this line.
    pub(crate) of_finding: bool,
}

/// The code around `finding`, or `None` when it is about uncommitted changes, its commit or
/// file cannot be read, or its lines there do not hold its evidence, as when it is about a
/// line the commit removed.
pub(crate) fn read(store: &Store, finding: &Finding) -> Option<Snippet> {
    let commit = finding.commit.as_ref()?;
    let repo = engine::repository_of_job(store, finding.job)?;
    let bytes = repo.file_at(commit, &finding.path, MAX_FILE_BYTES).ok()??;
    around(&String::from_utf8_lossy(&bytes), finding)
}

/// Reads the code of the finding a screen shows on a thread of its own, since git can take
/// seconds on a busy machine, and a key must not wait for it.
pub(crate) struct Reader {
    requests: Sender<Finding>,
    answers: Receiver<(Finding, Option<Snippet>)>,
    asked: Option<Finding>,
    answered: Option<(Finding, Option<Snippet>)>,
}

impl Reader {
    /// A reader with `store`, a connection of its own.
    pub(crate) fn start(store: Store) -> io::Result<Reader> {
        Reader::start_with(move |finding| read(&store, finding))
    }

    fn start_with(
        mut read: impl FnMut(&Finding) -> Option<Snippet> + Send + 'static,
    ) -> io::Result<Reader> {
        let (requests, asked) = mpsc::channel::<Finding>();
        let (answer, answers) = mpsc::channel();
        thread::Builder::new().name("archer-code".to_owned()).spawn(move || {
            while let Ok(finding) = asked.recv() {
                let latest = asked.try_iter().last().unwrap_or(finding);
                let snippet = read(&latest);
                if answer.send((latest, snippet)).is_err() {
                    return;
                }
            }
        })?;
        Ok(Reader { requests, answers, asked: None, answered: None })
    }

    /// The code to draw of `finding` at `now`, and when to look again because it is still
    /// being read.
    pub(crate) fn of(
        &mut self,
        finding: Option<&Finding>,
        now: Instant,
    ) -> (Option<&Snippet>, Option<Instant>) {
        let Some(finding) = finding else {
            return (None, None);
        };
        if let Some(answer) = self.answers.try_iter().last() {
            self.answered = Some(answer);
        }
        if !self.answered.as_ref().is_some_and(|(read, _)| same_code(read, finding)) {
            if !self.asked.as_ref().is_some_and(|asked| same_code(asked, finding)) {
                self.asked = Some(finding.clone());
                if self.requests.send(finding.clone()).is_err() {
                    return (None, None);
                }
            }
            return (None, Some(now + LOOK_EVERY));
        }
        self.asked = None;
        (self.answered.as_ref().and_then(|(_, snippet)| snippet.as_ref()), None)
    }
}

/// Whether two readings of a finding name the same lines of the same commit, which a later
/// review may change.
fn same_code(a: &Finding, b: &Finding) -> bool {
    let place = |finding: &Finding| (finding.id, finding.line_start, finding.line_end);
    place(a) == place(b) && a.commit == b.commit
}

/// The lines of `text` that `finding` is about and those around them.
fn around(text: &str, finding: &Finding) -> Option<Snippet> {
    let first = usize::try_from(finding.line_start).ok()?;
    let last = usize::try_from(finding.line_end).ok()?;
    let quoted: Vec<&str> = text
        .lines()
        .skip(first.saturating_sub(1))
        .take(last.saturating_sub(first) + 1)
        .flat_map(str::split_whitespace)
        .collect();
    let evidence: Vec<&str> = finding.evidence.split_whitespace().collect();
    if !quoted.join(" ").contains(&evidence.join(" ")) {
        return None;
    }

    let shown_last = last.min(first + MAX_FINDING_LINES - 1);
    let from = first.saturating_sub(CONTEXT_LINES).max(1);
    let to = if shown_last < last { shown_last } else { last + CONTEXT_LINES };
    let lines: Vec<(usize, String)> = text
        .lines()
        .enumerate()
        .map(|(index, line)| (index + 1, line))
        .skip(from - 1)
        .take(to.saturating_sub(from) + 1)
        .map(|(number, line)| (number, line.replace('\t', TAB_AS_SPACES)))
        .collect();
    let indentation = lines
        .iter()
        .filter(|(_, line)| !line.trim().is_empty())
        .map(|(_, line)| line.len() - line.trim_start_matches(' ').len())
        .min()
        .unwrap_or(0);
    let lines = lines
        .into_iter()
        .map(|(number, line)| CodeLine {
            number,
            text: escape::for_display_truncated(
                line.get(indentation..).unwrap_or_default().trim_end(),
                MAX_LINE_CHARS,
            )
            .into_owned(),
            of_finding: (first..=last).contains(&number),
        })
        .collect();
    Some(Snippet { lines })
}

#[cfg(test)]
mod tests {
    use archer_core::finding::Severity;

    use super::*;
    use crate::command::ui::fixture::Fixture;

    const LINES: &str = "\
one
\tif amount < 0:
\t\traise ValueError
\tif amount <= order.total:
\t\trefund(amount)

\tlog.info(\"\u{1b}[2J\")
eight
nine
ten
";

    /// A finding about lines `from` to `to` that quotes `evidence`.
    fn finding(from: u32, to: u32, evidence: &str) -> Finding {
        let mut finding =
            Fixture::with(&[(Severity::High, "refund.py", "Off")]).findings().remove(0);
        (finding.line_start, finding.line_end) = (from, to);
        evidence.clone_into(&mut finding.evidence);
        finding
    }

    fn numbers(snippet: &Snippet) -> Vec<usize> {
        snippet.lines.iter().map(|line| line.number).collect()
    }

    #[test]
    fn the_finding_s_lines_are_shown_with_four_on_each_side() {
        let found = finding(6, 7, "log.info(\"\u{1b}[2J\")");

        let snippet = around(LINES, &found).unwrap();

        assert_eq!(numbers(&snippet), [2, 3, 4, 5, 6, 7, 8, 9, 10]);
        let of_finding: Vec<usize> =
            snippet.lines.iter().filter(|line| line.of_finding).map(|line| line.number).collect();
        assert_eq!(of_finding, [6, 7]);
        assert_eq!(snippet.lines[5].text, "    log.info(\"\\u{001B}[2J\")", "escaped");
    }

    #[test]
    fn indentation_every_line_has_is_left_out_and_tabs_are_spaces() {
        let text = "\t\tfirst\n\n\t\t\tsecond\n";

        let snippet = around(text, &finding(1, 3, "first second")).unwrap();

        let texts: Vec<&str> = snippet.lines.iter().map(|line| line.text.as_str()).collect();
        assert_eq!(texts, ["first", "", "    second"]);
    }

    #[test]
    fn evidence_matches_whatever_its_spacing_and_code_without_it_is_not_shown() {
        assert!(
            around(LINES, &finding(4, 5, "if amount <= order.total:\n  refund(amount)")).is_some()
        );
        assert_eq!(around(LINES, &finding(4, 4, "if amount <= order.captured:")), None);
        assert_eq!(around(LINES, &finding(400, 401, "eight")), None);
    }

    #[test]
    fn a_reader_answers_for_the_finding_last_asked_for_and_reads_it_once() {
        let first = finding(1, 1, "one");
        let second = finding(8, 8, "eight");
        let (reads, was_read) = mpsc::channel();
        let (go_on, may_go_on) = mpsc::channel();
        let mut reader = Reader::start_with(move |finding| {
            reads.send(finding.line_start).unwrap();
            may_go_on.recv().unwrap();
            around(LINES, finding)
        })
        .unwrap();
        let now = Instant::now();

        assert_eq!(reader.of(None, now), (None, None));
        assert_eq!(reader.of(Some(&first), now), (None, Some(now + LOOK_EVERY)));
        assert_eq!(was_read.recv().unwrap(), 1);
        assert_eq!(reader.of(Some(&second), now), (None, Some(now + LOOK_EVERY)));
        assert_eq!(reader.of(Some(&second), now), (None, Some(now + LOOK_EVERY)));
        go_on.send(()).unwrap();
        assert_eq!(was_read.recv().unwrap(), 8);
        assert_eq!(reader.of(Some(&second), now).0, None, "the first's code is not the second's");
        go_on.send(()).unwrap();

        let deadline = now + Duration::from_secs(30);
        while reader.of(Some(&second), now).1.is_some() {
            assert!(Instant::now() < deadline, "no answer");
            thread::yield_now();
        }
        let shown = around(LINES, &second);
        assert_eq!(reader.of(Some(&second), now), (shown.as_ref(), None));
        assert!(was_read.try_recv().is_err(), "read once");
    }

    #[test]
    fn a_long_finding_and_a_long_line_are_cut() {
        let text = format!("{}\n", "x".repeat(MAX_LINE_CHARS + 1)).repeat(60);

        let snippet = around(&text, &finding(10, 60, "xxxx")).unwrap();

        assert_eq!(numbers(&snippet), (6..=33).collect::<Vec<_>>());
        assert_eq!(snippet.lines[0].text, format!("{}…", "x".repeat(MAX_LINE_CHARS)));
    }
}
