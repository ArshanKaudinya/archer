//! Placing findings in the text an editor has open, as diagnostics.
//!
//! A finding's lines are those of the commit that was reviewed, and the code has moved since,
//! so it is placed by the code it quotes, normalised as its fingerprint normalises it.

use archer_core::deliver;
use archer_core::finding::{Finding, FindingId, Gate, normalize_evidence};
use serde_json::{Value, json};

/// The `source` of every diagnostic Archer publishes, which tells them from other servers'.
const SOURCE: &str = "archer";

/// How a position counts the characters before it on its line.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum PositionEncoding {
    Utf8,
    Utf16,
}

impl PositionEncoding {
    /// The encoding to use with a client that offers `offered`: UTF-8 when it is among them,
    /// because it costs nothing to count, else UTF-16, which every client speaks.
    pub(super) fn negotiate(offered: &[String]) -> PositionEncoding {
        if offered.iter().any(|encoding| encoding == "utf-8") {
            PositionEncoding::Utf8
        } else {
            PositionEncoding::Utf16
        }
    }

    pub(super) const fn as_str(self) -> &'static str {
        match self {
            PositionEncoding::Utf8 => "utf-8",
            PositionEncoding::Utf16 => "utf-16",
        }
    }

    fn length(self, line: &str) -> usize {
        match self {
            PositionEncoding::Utf8 => line.len(),
            PositionEncoding::Utf16 => line.encode_utf16().count(),
        }
    }
}

/// The protocol's `DiagnosticSeverity`. A finding is never an `Error`: that is what a compiler
/// says of code that is broken, and a finding is a model's claim that nobody has checked yet.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Severity {
    Warning = 2,
    Information = 3,
}

impl Severity {
    const fn of(gate: Gate) -> Severity {
        match gate {
            Gate::Deliver => Severity::Warning,
            Gate::Report => Severity::Information,
        }
    }
}

/// A document's text, split into lines and normalised once for every finding placed in it.
pub(super) struct Document<'a> {
    lines: Vec<&'a str>,
    /// The whole text with every run of whitespace as one space, as evidence is normalised.
    normalized: String,
    /// Where in `normalized` each line that holds any text starts, with the line's index.
    line_starts: Vec<(usize, usize)>,
}

impl<'a> Document<'a> {
    pub(super) fn new(text: &'a str) -> Document<'a> {
        let lines = lines(text);
        let mut normalized = String::with_capacity(text.len());
        let mut line_starts = Vec::new();
        for (index, line) in lines.iter().enumerate() {
            for (nth, word) in line.split_whitespace().enumerate() {
                if !normalized.is_empty() {
                    normalized.push(' ');
                }
                if nth == 0 {
                    line_starts.push((normalized.len(), index));
                }
                normalized.push_str(word);
            }
        }
        Document { lines, normalized, line_starts }
    }

    /// The diagnostic of each of `findings` whose evidence this document still holds. The
    /// others are left out: their code changed, so they may be fixed.
    pub(super) fn diagnostics<'f>(
        &self,
        findings: impl IntoIterator<Item = &'f Finding>,
        encoding: PositionEncoding,
    ) -> Vec<Value> {
        findings
            .into_iter()
            .filter_map(|finding| {
                let (first, last) = self.locate(&finding.evidence, finding.line_start)?;
                let end = encoding.length(self.lines.get(last)?);
                Some(json!({
                    "range": {
                        "start": { "line": position(first), "character": 0 },
                        "end": { "line": position(last), "character": position(end) },
                    },
                    "severity": Severity::of(finding.gate) as u8,
                    "source": SOURCE,
                    "code": finding.id,
                    "message": deliver::annotation(finding),
                }))
            })
            .collect()
    }

    /// The first and last lines, counted from 0, of the occurrence of `evidence` that starts
    /// nearest `stored_line`, counted from 1, or `None` when the document no longer holds it.
    /// A match may start or end inside a word, because grounding stored such quotes.
    fn locate(&self, evidence: &str, stored_line: u32) -> Option<(usize, usize)> {
        let needle = normalize_evidence(evidence);
        if needle.is_empty() {
            return None;
        }
        let stored = usize::try_from(stored_line.saturating_sub(1)).unwrap_or(usize::MAX);
        self.normalized
            .match_indices(needle.as_str())
            .filter_map(|(start, _)| {
                Some((self.line_at(start)?, self.line_at(start + needle.len() - 1)?))
            })
            .min_by_key(|&(first, _)| first.abs_diff(stored))
    }

    /// The line that the byte at `offset` of the normalised text comes from.
    fn line_at(&self, offset: usize) -> Option<usize> {
        let after = self.line_starts.partition_point(|&(start, _)| start <= offset);
        Some(self.line_starts.get(after.checked_sub(1)?)?.1)
    }
}

/// The finding `diagnostic` shows, if it is one of Archer's: its code is the finding's number.
pub(super) fn finding_of(diagnostic: &Value) -> Option<FindingId> {
    if diagnostic.get("source")?.as_str()? != SOURCE {
        return None;
    }
    finding_id(diagnostic.get("code")?)
}

/// A finding's number, as a diagnostic's code and a quick action's argument carry it.
pub(super) fn finding_id(value: &Value) -> Option<FindingId> {
    value.as_i64()?.to_string().parse().ok()
}

/// `text`'s lines, without their endings: `\n`, `\r\n` or `\r`, as the protocol counts them.
fn lines(text: &str) -> Vec<&str> {
    let mut lines = Vec::new();
    let mut rest = text;
    while let Some(end) = rest.find(['\n', '\r']) {
        lines.push(&rest[..end]);
        let ending = if rest[end..].starts_with("\r\n") { 2 } else { 1 };
        rest = &rest[end + ending..];
    }
    lines.push(rest);
    lines
}

fn position(count: usize) -> u32 {
    u32::try_from(count).unwrap_or(u32::MAX)
}

#[cfg(test)]
mod tests {
    use super::{Document, PositionEncoding, lines};

    #[test]
    fn evidence_at_its_stored_line_is_found_there() {
        let text =
            "def refund(order, amount):\n    if amount <= order.total:\n        pay(amount)\n";

        assert_eq!(Document::new(text).locate("if amount <= order.total:", 2), Some((1, 1)));
    }

    #[test]
    fn evidence_that_moved_is_found_where_it_is_now() {
        let text =
            "import os\nimport sys\n\ndef refund(order, amount):\n    if amount <= order.total:\n";

        assert_eq!(Document::new(text).locate("if amount <= order.total:", 88), Some((4, 4)));
    }

    #[test]
    fn of_several_occurrences_the_one_nearest_the_stored_line_wins() {
        let text = "x = load()\nretry(x)\n\n\n\n\nx = load()\nretry(x)\n\n\nx = load()\nretry(x)\n";
        let document = Document::new(text);

        assert_eq!(document.locate("x = load()", 1), Some((0, 0)));
        assert_eq!(document.locate("x = load()", 6), Some((6, 6)));
        assert_eq!(document.locate("x = load()", 12), Some((10, 10)));
    }

    #[test]
    fn a_tie_goes_to_the_earlier_occurrence() {
        let document = Document::new("a_call()\nother\na_call()\n");

        assert_eq!(document.locate("a_call()", 2), Some((0, 0)));
    }

    #[test]
    fn evidence_the_document_no_longer_holds_is_not_found() {
        let text = "def refund(order, amount):\n    if amount <= order.captured:\n";

        assert_eq!(Document::new(text).locate("if amount <= order.total:", 2), None);
    }

    #[test]
    fn evidence_is_matched_across_lines_and_whitespace_changes() {
        let text = "fn f() {\n\tlet total =\n\t\tprice\n\t\t* quantity;\n}\n";

        assert_eq!(Document::new(text).locate("let total = price * quantity;", 2), Some((1, 3)));
    }

    #[test]
    fn empty_evidence_is_not_found() {
        assert_eq!(Document::new("a\nb\n").locate(" \n\t", 1), None);
    }

    #[test]
    fn lines_end_at_each_line_ending_the_protocol_knows() {
        assert_eq!(lines("a\nb\r\nc\rd"), ["a", "b", "c", "d"]);
        assert_eq!(lines("a\n"), ["a", ""]);
        assert_eq!(lines(""), [""]);
        assert_eq!(lines("\r\n\r"), ["", "", ""]);
    }

    #[test]
    fn utf_8_is_used_only_when_the_client_offers_it() {
        let offer = |encodings: &[&str]| {
            PositionEncoding::negotiate(
                &encodings.iter().map(|&encoding| encoding.to_owned()).collect::<Vec<_>>(),
            )
        };

        assert_eq!(offer(&["utf-16", "utf-8"]), PositionEncoding::Utf8);
        assert_eq!(offer(&["utf-32", "utf-16"]), PositionEncoding::Utf16);
        assert_eq!(offer(&[]), PositionEncoding::Utf16);
    }

    #[test]
    fn a_line_is_as_long_as_its_encoding_counts_it() {
        let line = "let café = \"🦀\"; check(café)";

        assert_eq!(PositionEncoding::Utf8.length(line), 32);
        assert_eq!(PositionEncoding::Utf16.length(line), 28);
    }
}
