//! The code around a finding, read from the commit it was found in and never from the
//! worktree, so that its lines are the ones the finding names.

use archer_core::escape;
use archer_core::finding::Finding;
use archer_core::git::Repo;

/// How many lines are shown before the finding's own, and after them.
const CONTEXT_LINES: usize = 4;
/// At most this many of the finding's own lines are shown.
const MAX_FINDING_LINES: usize = 24;
/// At most this many characters of a line are shown.
const MAX_LINE_CHARS: usize = 400;
/// A larger file is not read.
const MAX_FILE_BYTES: u64 = 2 * 1024 * 1024;
const TAB_AS_SPACES: &str = "    ";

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
pub(crate) fn read(finding: &Finding) -> Option<Snippet> {
    let commit = finding.commit.as_ref()?;
    let repo = Repo::discover(&finding.worktree).ok()?;
    let bytes = repo.file_at(commit, &finding.path, MAX_FILE_BYTES).ok()??;
    around(&String::from_utf8_lossy(&bytes), finding)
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
    fn a_long_finding_and_a_long_line_are_cut() {
        let text = format!("{}\n", "x".repeat(MAX_LINE_CHARS + 1)).repeat(60);

        let snippet = around(&text, &finding(10, 60, "xxxx")).unwrap();

        assert_eq!(numbers(&snippet), (6..=33).collect::<Vec<_>>());
        assert_eq!(snippet.lines[0].text, format!("{}…", "x".repeat(MAX_LINE_CHARS)));
    }
}
