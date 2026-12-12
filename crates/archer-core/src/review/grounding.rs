//! Finding a model's quoted evidence in the code it was shown.

use std::ops::RangeInclusive;

use crate::diff::{Change, FileDiff, Hunk, Line, escape_for_prompt, escape_path};

/// Lines of slack on each side of the claimed range, to absorb small miscounts.
const SLACK_LINES: u32 = 3;
/// Shorter evidence matches too much code by accident to prove anything.
pub(super) const MIN_EVIDENCE_CHARS: usize = 8;

/// Where a finding's evidence is.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Location {
    /// The evidence is in the code shown for this file.
    Found(Grounded),
    /// No file in the chunk is shown under the finding's path.
    UnknownPath,
    /// The evidence is too short, or is not near the claimed lines.
    NotFound,
}

/// A finding's place in the code, corrected to where its evidence actually is.
#[derive(Debug, PartialEq, Eq)]
pub(super) struct Grounded {
    /// The file's path after the change, even if the model named its old path.
    pub(super) path: String,
    /// The position of the first line the evidence covers.
    pub(super) line_start: u32,
    /// The position of the last line the evidence covers.
    pub(super) line_end: u32,
    /// The evidence in the form that matched.
    pub(super) evidence: String,
}

/// Looks for `evidence` within the lines of `path` in `chunk` whose shown number lies in
/// `claimed`, widened by [`SLACK_LINES`] on each side.
///
/// `path` is compared with each path as the prompt showed it, so a renamed file is found
/// under its old path too. Lines are compared in the escaped form the model saw, joined by
/// line breaks, with every run of whitespace counted as one space. A match lies within one
/// hunk. Of several matches, the one starting closest to the claimed first line wins.
///
/// Evidence that does not match is tried once more with control characters escaped, because
/// a model may decode a `\n` it saw in code into a real line break. Text that is not in the
/// window still cannot match.
pub(super) fn locate(
    chunk: &[FileDiff],
    path: &str,
    claimed: RangeInclusive<u32>,
    evidence: &str,
) -> Location {
    let files: Vec<&FileDiff> = chunk.iter().filter(|file| is_shown_as(file, path)).collect();
    if files.is_empty() {
        return Location::UnknownPath;
    }
    let escaped = escape_for_prompt(evidence);
    let attempts = [Some(evidence), (escaped != evidence).then_some(&*escaped)];
    for evidence in attempts.into_iter().flatten() {
        if let Some((file, line_start, line_end)) = search(&files, &claimed, evidence) {
            return Location::Found(Grounded {
                path: file.path().to_owned(),
                line_start,
                line_end,
                evidence: evidence.to_owned(),
            });
        }
    }
    Location::NotFound
}

fn is_shown_as(file: &FileDiff, path: &str) -> bool {
    let old_path_shown = match (file.change, &file.old_path) {
        (Change::Renamed { .. }, Some(old)) => escape_path(old) == path,
        _ => false,
    };
    escape_path(file.path()) == path || old_path_shown
}

/// The file and the first and last line positions of the best match of `evidence`.
fn search<'a>(
    files: &[&'a FileDiff],
    claimed: &RangeInclusive<u32>,
    evidence: &str,
) -> Option<(&'a FileDiff, u32, u32)> {
    let needle = evidence.split_whitespace().collect::<Vec<_>>().join(" ");
    if needle.chars().filter(|c| !c.is_whitespace()).count() < MIN_EVIDENCE_CHARS {
        return None;
    }
    let window =
        claimed.start().saturating_sub(SLACK_LINES)..=claimed.end().saturating_add(SLACK_LINES);
    let mut best: Option<(u32, &FileDiff, u32, u32)> = None;
    for &file in files {
        for hunk in &file.hunks {
            let lines: Vec<(u32, &Line)> =
                positioned(file, hunk).filter(|(position, _)| window.contains(position)).collect();
            for (first, last) in matches(&lines, &needle) {
                let distance = first.abs_diff(*claimed.start());
                if best.is_none_or(|(closest, ..)| distance < closest) {
                    best = Some((distance, file, first, last));
                }
            }
        }
    }
    best.map(|(_, file, first, last)| (file, first, last))
}

/// Each line of `hunk` with its position: its shown number, or for a removed line in a file
/// that still exists, the number of the shown line it precedes.
fn positioned<'a>(file: &FileDiff, hunk: &'a Hunk) -> impl Iterator<Item = (u32, &'a Line)> {
    let deleted = file.change == Change::Deleted;
    let mut next = hunk.new_start.max(1);
    hunk.lines.iter().map(move |line| {
        let shown = if deleted { line.old_no } else { line.new_no };
        let position = shown.unwrap_or(next).max(1);
        if shown.is_some() {
            next = position.saturating_add(1);
        }
        (position, line)
    })
}

/// Every match of `needle`, already whitespace-normalized and trimmed, in `lines` normalized
/// the same way, as the positions of the first and last lines it touches.
fn matches(lines: &[(u32, &Line)], needle: &str) -> Vec<(u32, u32)> {
    let mut haystack = String::new();
    let mut owner = Vec::new();
    let mut in_space = false;
    for (index, (_, line)) in lines.iter().enumerate() {
        in_space |= index > 0;
        for c in escape_for_prompt(&line.text).chars() {
            if c.is_whitespace() {
                in_space = true;
                continue;
            }
            if in_space && !haystack.is_empty() {
                haystack.push(' ');
                owner.push(index);
            }
            in_space = false;
            haystack.push(c);
            owner.extend(std::iter::repeat_n(index, c.len_utf8()));
        }
    }
    let position = |byte: usize| Some(lines.get(*owner.get(byte)?)?.0);
    haystack
        .match_indices(needle)
        .filter_map(|(start, _)| Some((position(start)?, position(start + needle.len() - 1)?)))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::diff::parse;

    const MODIFIED: &str = "diff --git a/calc.py b/calc.py\n--- a/calc.py\n+++ b/calc.py\n\
        @@ -10,3 +10,3 @@ def total(items):\n     subtotal = sum(items)\n\
        -    return subtotal * 1.2\n+    return subtotal * TAX_RATE\n     # end of total\n\
        @@ -20,2 +20,2 @@ def mean(items):\n     count = len(items)\n\
        -    return sum(items) // count\n+    return sum(items) / count\n";

    const DELETED: &str = "diff --git a/old.py b/old.py\ndeleted file mode 100644\n\
        --- a/old.py\n+++ /dev/null\n@@ -1,2 +0,0 @@\n-def legacy():\n-    return compute_everything()\n";

    fn locate_in(diff: &str, path: &str, claimed: RangeInclusive<u32>, evidence: &str) -> Location {
        locate(&parse(diff).unwrap(), path, claimed, evidence)
    }

    fn span(location: &Location) -> Option<(u32, u32)> {
        match location {
            Location::Found(grounded) => Some((grounded.line_start, grounded.line_end)),
            _ => None,
        }
    }

    #[test]
    fn places_a_removed_line_before_the_next_shown_line() {
        let location = locate_in(MODIFIED, "calc.py", 11..=11, "return subtotal * 1.2");

        assert_eq!(span(&location), Some((11, 11)));
    }

    #[test]
    fn widens_the_claimed_range_by_three_lines_on_each_side() {
        assert_eq!(
            span(&locate_in(MODIFIED, "calc.py", 13..=13, "subtotal = sum(items)")),
            Some((10, 10))
        );
        assert_eq!(
            locate_in(MODIFIED, "calc.py", 14..=14, "subtotal = sum(items)"),
            Location::NotFound
        );
    }

    #[test]
    fn numbers_a_deleted_file_by_its_old_lines() {
        let location = locate_in(DELETED, "old.py", 2..=2, "return compute_everything()");

        assert_eq!(span(&location), Some((2, 2)));
    }

    #[test]
    fn does_not_match_across_two_hunks() {
        let evidence = "# end of total count = len(items)";

        assert_eq!(locate_in(MODIFIED, "calc.py", 12..=20, evidence), Location::NotFound);
    }

    #[test]
    fn ignores_surrounding_and_repeated_whitespace_in_the_evidence() {
        let location = locate_in(MODIFIED, "calc.py", 21..=21, "  return   sum(items)\t/ count \n");

        assert_eq!(span(&location), Some((21, 21)));
    }
    #[test]
    fn finds_a_renamed_file_under_its_old_path_and_reports_the_new_one() {
        let diff = "diff --git a/old/calc.py b/new/calc.py\nsimilarity index 90%\n\
            rename from old/calc.py\nrename to new/calc.py\n--- a/old/calc.py\n+++ b/new/calc.py\n\
            @@ -1,1 +1,1 @@\n-    return subtotal * 1.2\n+    return subtotal * TAX_RATE\n";

        for path in ["old/calc.py", "new/calc.py"] {
            let location = locate_in(diff, path, 1..=1, "return subtotal * TAX_RATE");

            let Location::Found(grounded) = location else { panic!("{path}: {location:?}") };
            assert_eq!(grounded.path, "new/calc.py");
        }
        assert_eq!(locate_in(diff, "calc.py", 1..=1, "return subtotal"), Location::UnknownPath);
    }

    #[test]
    fn matches_a_path_in_the_escaped_form_the_prompt_showed() {
        let diff = "diff --git \"a/dir\\\\x\\ty.py\" \"b/dir\\\\x\\ty.py\"\n\
            --- \"a/dir\\\\x\\ty.py\"\n+++ \"b/dir\\\\x\\ty.py\"\n\
            @@ -1,1 +1,1 @@\n-x = compute(1)\n+x = compute(2)\n";
        let files = parse(diff).unwrap();
        assert_eq!(files[0].path(), "dir\\x\ty.py");

        let shown = locate(&files, r"dir\\x\ty.py", 1..=1, "x = compute(2)");
        let raw = locate(&files, "dir\\x\ty.py", 1..=1, "x = compute(2)");

        let Location::Found(grounded) = shown else { panic!("{shown:?}") };
        assert_eq!(grounded.path, "dir\\x\ty.py");
        assert_eq!(raw, Location::UnknownPath);
    }

    #[test]
    fn takes_the_repeat_closest_to_the_claimed_first_line() {
        let diff = "diff --git a/main.go b/main.go\n--- a/main.go\n+++ b/main.go\n\
            @@ -1,6 +1,6 @@\n a, err := load()\n if err != nil {\n-\treturn nil\n+\treturn err\n }\n\
            \x20b, err := parse(a)\n if err != nil {\n";

        assert_eq!(span(&locate_in(diff, "main.go", 5..=5, "if err != nil {")), Some((6, 6)));
        assert_eq!(span(&locate_in(diff, "main.go", 3..=3, "if err != nil {")), Some((2, 2)));
        assert_eq!(span(&locate_in(diff, "main.go", 4..=4, "if err != nil {")), Some((2, 2)));
    }

    #[test]
    fn retries_evidence_whose_backslash_escape_the_model_decoded() {
        let diff = "diff --git a/say.py b/say.py\n--- a/say.py\n+++ b/say.py\n\
            @@ -1,1 +1,1 @@\n-print(\"ab\")\n+print(\"a\\nb\")\n";

        let location = locate_in(diff, "say.py", 1..=1, "print(\"a\nb\")");

        let Location::Found(grounded) = location else { panic!("{location:?}") };
        assert_eq!(grounded.evidence, r#"print("a\nb")"#);
        assert_eq!(locate_in(diff, "say.py", 1..=1, "print(\"a\nc\")"), Location::NotFound);
    }
}
