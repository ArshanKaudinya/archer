//! Finding a model's quoted evidence in the code it was shown.

use std::ops::RangeInclusive;

use crate::diff::{Change, FileDiff, Hunk, Line, LineKind, escape_for_prompt, escape_path};
use crate::finding::normalize_evidence;

/// Lines of slack on each side of the claimed range, to absorb small miscounts.
const SLACK_LINES: u32 = 3;
/// Shorter evidence matches too much code by accident to prove anything, even as a whole line,
/// such as `return` or `else {`.
pub(super) const MIN_EVIDENCE_CHARS: usize = 8;

/// Where a finding's evidence is.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Location {
    /// The evidence is in the code shown for this file.
    Found(Grounded),
    /// No file in the chunk is shown under the finding's path.
    UnknownPath,
    /// The evidence is too short, or is neither near the claimed lines nor at only one place
    /// in the file.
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

/// Which lines of a hunk a quote is looked for in. Code the model quotes may have lines
/// between its own that are only on the other side of the change.
#[derive(Clone, Copy)]
enum Side {
    /// Every line, in the order shown.
    AsShown,
    /// The lines the file has after the change.
    New,
    /// The lines the file had before the change.
    Old,
}

/// The sides in the order they are tried.
const SIDES: [Side; 3] = [Side::AsShown, Side::New, Side::Old];

/// The file and the positions of the first and last lines of a quote.
type Place<'a> = (&'a FileDiff, u32, u32);

/// Looks for `evidence` within the lines of `path` in `chunk` whose shown number lies in
/// `claimed`, widened by [`SLACK_LINES`] on each side, and failing that, in every line of
/// `path` in `chunk`, where it counts only when it is at one place.
///
/// `path` is compared with each path as the prompt showed it, so a renamed file is found
/// under its old path too. Lines are compared in the escaped form the model saw, joined by
/// line breaks, with every run of whitespace counted as one space. A match lies within one
/// hunk, on one of [`SIDES`]. Of several matches near the claimed lines, the one starting
/// closest to the first of them wins.
///
/// Every form of the evidence that [`quote_forms`] gives is tried. Text that was not shown
/// still cannot match.
pub(super) fn locate(
    chunk: &[FileDiff],
    path: &str,
    claimed: RangeInclusive<u32>,
    evidence: &str,
) -> Location {
    let files = shown_under(chunk, path);
    if files.is_empty() {
        return Location::UnknownPath;
    }
    let forms = quote_forms(evidence);
    let near = forms.iter().find_map(|form| Some((form, nearest(&files, &claimed, form)?)));
    let found =
        near.or_else(|| forms.iter().find_map(|form| Some((form, only_place(&files, form)?))));
    match found {
        Some((form, (file, line_start, line_end))) => Location::Found(Grounded {
            path: file.path().to_owned(),
            line_start,
            line_end,
            evidence: form.clone(),
        }),
        None => Location::NotFound,
    }
}

/// Whether `chunk` shows `evidence`, as [`locate`] stored it, at `lines` of `path`. The same
/// code anywhere else in the file does not count.
pub(super) fn shows(
    chunk: &[FileDiff],
    path: &str,
    lines: &RangeInclusive<u32>,
    evidence: &str,
) -> bool {
    nearest(&shown_under(chunk, path), lines, evidence).is_some()
}

/// `evidence` in each form it is looked for in, in order: as the model wrote it; with control
/// characters escaped, because a model may decode a `\n` it saw in code into a real line
/// break; and both again without the line numbers and markers it may have copied.
fn quote_forms(evidence: &str) -> Vec<String> {
    let code_only = evidence.lines().map(without_line_prefix).collect::<Vec<_>>().join("\n");
    let mut forms: Vec<String> = Vec::new();
    for text in [evidence, &code_only] {
        for form in [text, &*escape_for_prompt(text)] {
            if !forms.iter().any(|known| known == form) {
                forms.push(form.to_owned());
            }
        }
    }
    forms
}

/// `line` without the number, marker and tab that the prompt shows before each line of code,
/// or `line` itself when it does not start with a number or a marker and a tab.
fn without_line_prefix(line: &str) -> &str {
    let Some((prefix, code)) = line.split_once('\t') else { return line };
    let unnumbered = prefix.trim_start().trim_start_matches(|c: char| c.is_ascii_digit());
    let is_prefix = !prefix.trim().is_empty() && matches!(unnumbered.trim(), "" | "+" | "-");
    if is_prefix { code } else { line }
}

fn shown_under<'a>(chunk: &'a [FileDiff], path: &str) -> Vec<&'a FileDiff> {
    chunk.iter().filter(|file| is_shown_as(file, path)).collect()
}

fn is_shown_as(file: &FileDiff, path: &str) -> bool {
    let old_path_shown = match (file.change, &file.old_path) {
        (Change::Renamed { .. }, Some(old)) => escape_path(old) == path,
        _ => false,
    };
    escape_path(file.path()) == path || old_path_shown
}

/// `evidence` as it is compared with code, or `None` when it is too short to prove anything.
fn needle(evidence: &str) -> Option<String> {
    let needle = normalize_evidence(evidence);
    let chars = needle.chars().filter(|c| !c.is_whitespace()).count();
    (chars >= MIN_EVIDENCE_CHARS).then_some(needle)
}

/// The place of `evidence` that starts closest to the first of the `claimed` lines, within
/// [`SLACK_LINES`] of them, on the first side that has one.
fn nearest<'a>(
    files: &[&'a FileDiff],
    claimed: &RangeInclusive<u32>,
    evidence: &str,
) -> Option<Place<'a>> {
    let needle = needle(evidence)?;
    let window =
        claimed.start().saturating_sub(SLACK_LINES)..=claimed.end().saturating_add(SLACK_LINES);
    SIDES.into_iter().find_map(|side| {
        places(files, side, &window, &needle)
            .into_iter()
            .min_by_key(|(_, first, _)| first.abs_diff(*claimed.start()))
    })
}

/// The place of `evidence` in `files`, when it is at only one, whichever side it is on.
fn only_place<'a>(files: &[&'a FileDiff], evidence: &str) -> Option<Place<'a>> {
    let needle = needle(evidence)?;
    let mut found =
        SIDES.into_iter().flat_map(|side| places(files, side, &(0..=u32::MAX), &needle));
    let (file, first, last) = found.next()?;
    found
        .all(|other| std::ptr::eq(other.0, file) && (other.1, other.2) == (first, last))
        .then_some((file, first, last))
}

/// Every place of `needle` on `side` of the hunks of `files`, among the lines whose position
/// is in `window`, in the order shown.
fn places<'a>(
    files: &[&'a FileDiff],
    side: Side,
    window: &RangeInclusive<u32>,
    needle: &str,
) -> Vec<Place<'a>> {
    let mut places = Vec::new();
    for &file in files {
        for hunk in &file.hunks {
            let lines: Vec<(u32, &Line)> = positioned(file, hunk)
                .filter(|(position, line)| window.contains(position) && is_on(side, line.kind))
                .collect();
            places.extend(
                matches(&lines, needle).into_iter().map(|(first, last)| (file, first, last)),
            );
        }
    }
    places
}

fn is_on(side: Side, kind: LineKind) -> bool {
    match side {
        Side::AsShown => true,
        Side::New => kind != LineKind::Removed,
        Side::Old => kind != LineKind::Added,
    }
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
    }

    const REPEATED: &str = "diff --git a/load.go b/load.go\n--- a/load.go\n+++ b/load.go\n\
        @@ -1,6 +1,6 @@\n a, err := load()\n if err != nil {\n-\treturn nil\n+\treturn err\n }\n\
        \x20b, err := parse(a)\n if err != nil {\n";

    #[test]
    fn corrects_lines_far_off_when_the_evidence_is_at_only_one_place() {
        let far = locate_in(MODIFIED, "calc.py", 40..=41, "subtotal = sum(items)");

        assert_eq!(span(&far), Some((10, 10)));
        assert_eq!(locate_in(REPEATED, "load.go", 40..=40, "if err != nil {"), Location::NotFound);
    }

    #[test]
    fn finds_code_of_either_side_with_lines_of_the_other_between() {
        let diff = "diff --git a/a.py b/a.py\n--- a/a.py\n+++ b/a.py\n@@ -1,4 +1,4 @@\n\
            \x20rows = load(user)\n-check(user)\n+audit(user)\n-rows.sort()\n+rows.reverse()\n\
            \x20return rows\n";

        let new = locate_in(diff, "a.py", 1..=3, "rows = load(user)\naudit(user)\nrows.reverse()");
        let old = locate_in(diff, "a.py", 1..=3, "check(user)\nrows.sort()\nreturn rows");
        let mixed = locate_in(diff, "a.py", 1..=3, "check(user)\nrows.reverse()");

        assert_eq!(span(&new), Some((1, 3)));
        assert_eq!(span(&old), Some((2, 4)));
        assert_eq!(mixed, Location::NotFound);
    }

    #[test]
    fn strips_line_numbers_and_markers_copied_with_the_code() {
        let copied = "10  \t    subtotal = sum(items)\n11 +\t    return subtotal * TAX_RATE";

        let location = locate_in(MODIFIED, "calc.py", 10..=11, copied);

        let Location::Found(grounded) = location else { panic!("{location:?}") };
        assert_eq!((grounded.line_start, grounded.line_end), (10, 11));
        assert_eq!(grounded.evidence, "    subtotal = sum(items)\n    return subtotal * TAX_RATE");
        let removed = locate_in(MODIFIED, "calc.py", 11..=11, "   -\t    return subtotal * 1.2");
        assert_eq!(span(&removed), Some((11, 11)));
    }

    #[test]
    fn only_the_lines_a_finding_is_at_count_as_showing_its_evidence() {
        let files = parse(MODIFIED).unwrap();

        assert!(shows(&files, "calc.py", &(10..=10), "subtotal = sum(items)"));
        assert!(!shows(&files, "calc.py", &(40..=40), "subtotal = sum(items)"));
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
        assert_eq!(span(&locate_in(REPEATED, "load.go", 5..=5, "if err != nil {")), Some((6, 6)));
        assert_eq!(span(&locate_in(REPEATED, "load.go", 3..=3, "if err != nil {")), Some((2, 2)));
        assert_eq!(span(&locate_in(REPEATED, "load.go", 4..=4, "if err != nil {")), Some((2, 2)));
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
