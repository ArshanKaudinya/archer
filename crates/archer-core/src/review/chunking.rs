//! Splitting a diff into chunks that each fit one model call.

use std::collections::HashMap;
use std::ops::RangeInclusive;

use crate::context::token_ratio::TokenRatio;
use crate::diff::{
    Change, FileDiff, Hunk, Line, LineKind, escape_for_prompt, is_outermost, render,
    starts_definition,
};
use crate::truncate;

/// The most bytes of a definition's line that name a piece of it, as git cuts its own names.
const MAX_SECTION_BYTES: usize = 80;

/// What starts an unindented line that is only a comment. A `#` with no space after it is a
/// CSS id, an attribute or a directive.
const COMMENT_STARTS: [&str; 6] = ["//", "/*", "*/", "# ", "-- ", "<!--"];

/// For each path, the lines of its top-level definitions after the change, where a hunk too
/// large for one call is best not cut.
pub(crate) type TopLevel = HashMap<String, Vec<RangeInclusive<u32>>>;

/// The diff split into chunks, each reviewed by one model call.
pub(super) struct Plan {
    /// Files and pieces of files, in diff order.
    pub(super) chunks: Vec<Vec<FileDiff>>,
    /// The path of every hunk with a changed line that does not fit even on its own, once per
    /// hunk.
    pub(super) too_large: Vec<String>,
    /// The path of every file whose room is too small for any of it.
    pub(super) crowded: Vec<String>,
}

/// How large chunks may be.
pub(super) struct Sizing<'a> {
    /// The tokens of diff several files or hunks may take together in one chunk.
    pub(super) target: u64,
    /// The tokens of diff one file's chunk may take when it holds nothing else.
    pub(super) room: &'a dyn Fn(&FileDiff) -> u64,
    pub(super) ratio: TokenRatio,
    pub(super) top_level: &'a TopLevel,
}

/// Packs files into chunks of at most `sizing.target` tokens, in diff order. A file larger
/// than the target is split at hunk boundaries, and a hunk larger than the target gets a
/// chunk of its own, up to the file's whole room. A hunk larger than that is split into runs
/// of lines, cut outside the definitions in `sizing.top_level` where it can be. Files
/// without hunks have no code to review and are left out.
pub(super) fn plan(files: &[FileDiff], sizing: &Sizing<'_>) -> Plan {
    let mut plan = Plan { chunks: Vec::new(), too_large: Vec::new(), crowded: Vec::new() };
    let mut pieces: Vec<Piece> = Vec::new();
    for file in files.iter().filter(|file| !file.hunks.is_empty()) {
        let room = (sizing.room)(file);
        let tokens = rendered_tokens(file, sizing.ratio);
        if rendered_tokens(&with_hunks(file, Vec::new()), sizing.ratio) >= room {
            plan.crowded.push(file.path().to_owned());
        } else if tokens <= sizing.target {
            pieces.push(Piece { file: file.clone(), tokens, alone: false });
        } else if tokens <= room {
            pieces.push(Piece { file: file.clone(), tokens, alone: true });
        } else {
            let definitions = sizing.top_level.get(file.path()).map_or(&[][..], Vec::as_slice);
            let limits = Limits { target: sizing.target, room, ratio: sizing.ratio, definitions };
            split(file, &limits, &mut pieces, &mut plan.too_large);
        }
    }

    let mut chunk = Vec::new();
    let mut used = 0;
    for piece in pieces {
        if !chunk.is_empty() && (piece.alone || used + piece.tokens > sizing.target) {
            plan.chunks.push(std::mem::take(&mut chunk));
            used = 0;
        }
        if piece.alone {
            plan.chunks.push(vec![piece.file]);
        } else {
            chunk.push(piece.file);
            used += piece.tokens;
        }
    }
    if !chunk.is_empty() {
        plan.chunks.push(chunk);
    }
    plan
}

/// A file or a piece of one, and whether it takes a chunk of its own.
struct Piece {
    file: FileDiff,
    tokens: u64,
    alone: bool,
}

/// What the pieces of one file must fit, and where it is best cut.
struct Limits<'a> {
    target: u64,
    room: u64,
    ratio: TokenRatio,
    /// The file's top-level definitions after the change.
    definitions: &'a [RangeInclusive<u32>],
}

/// Cuts `file` into pieces of consecutive hunks within the target, a hunk larger than the
/// target into a piece of its own, and a hunk larger than the room into runs of its lines.
fn split(
    file: &FileDiff,
    limits: &Limits<'_>,
    pieces: &mut Vec<Piece>,
    too_large: &mut Vec<String>,
) {
    let mut piece = with_hunks(file, Vec::new());
    let mut piece_tokens = 0;
    for hunk in &file.hunks {
        piece.hunks.push(hunk.clone());
        let tokens = rendered_tokens(&piece, limits.ratio);
        if tokens <= limits.target {
            piece_tokens = tokens;
            continue;
        }
        piece.hunks.pop();
        if !piece.hunks.is_empty() {
            let file = with_hunks(file, std::mem::take(&mut piece.hunks));
            pieces.push(Piece { file, tokens: piece_tokens, alone: false });
        }
        let alone = with_hunks(file, vec![hunk.clone()]);
        let alone_tokens = rendered_tokens(&alone, limits.ratio);
        if alone_tokens <= limits.target {
            (piece, piece_tokens) = (alone, alone_tokens);
        } else if alone_tokens <= limits.room {
            pieces.push(Piece { file: alone, tokens: alone_tokens, alone: true });
        } else {
            split_hunk(file, hunk, limits, pieces, too_large);
        }
    }
    if !piece.hunks.is_empty() {
        pieces.push(Piece { file: piece, tokens: piece_tokens, alone: false });
    }
}

/// Cuts `hunk` into runs of consecutive lines that each fit the room on their own, keeping their real
/// line numbers. Each cut is made, within the last half of the lines that fit, outside the
/// top-level definitions and after a blank line where it can be, then outside them, then
/// after a blank line, then anywhere. A line that does not fit on its own is left out. A run
/// without a changed line has nothing to review, so it is no piece.
fn split_hunk(
    file: &FileDiff,
    hunk: &Hunk,
    limits: &Limits<'_>,
    pieces: &mut Vec<Piece>,
    too_large: &mut Vec<String>,
) {
    let width = number_width(file, hunk);
    let line_bytes: Vec<usize> = hunk
        .lines
        .iter()
        .map(|line| width + " +\t\n".len() + escape_for_prompt(&line.text).len())
        .collect();
    let starts = Starts::of(hunk);

    let mut any_too_long = false;
    let mut start = 0;
    while start < hunk.lines.len() {
        let header = render(&[with_hunks(file, vec![sub_hunk(hunk, &starts, start..start)])]);
        let fits = |lines: RangeInclusive<usize>| {
            let bytes: usize = line_bytes[lines].iter().sum();
            limits.ratio.tokens(header.len() + bytes) <= limits.room
        };
        let mut end = start;
        while end < hunk.lines.len() && fits(start..=end) {
            end += 1;
        }
        if end == start {
            any_too_long |= is_changed(&hunk.lines[start]);
            start += 1;
            continue;
        }
        let cut = if end == hunk.lines.len() {
            end
        } else {
            let half = start + (end - start).div_ceil(2);
            (half..=end)
                .rev()
                .min_by_key(|&cut| cut_rank(hunk, &starts, limits.definitions, cut))
                .unwrap_or(end)
        };
        if hunk.lines[start..cut].iter().any(is_changed) {
            let piece = with_hunks(file, vec![sub_hunk(hunk, &starts, start..cut)]);
            let tokens = rendered_tokens(&piece, limits.ratio);
            pieces.push(Piece { file: piece, tokens, alone: true });
        }
        start = cut;
    }
    if any_too_long {
        too_large.push(file.path().to_owned());
    }
}

fn is_changed(line: &Line) -> bool {
    line.kind != LineKind::Context
}

/// How bad a cut before `hunk.lines[cut]` is, from 0, the best: outside every top-level
/// definition and after a blank line.
fn cut_rank(hunk: &Hunk, starts: &Starts, definitions: &[RangeInclusive<u32>], cut: usize) -> u8 {
    let (before, after) = (starts.position(hunk, cut - 1), starts.position(hunk, cut));
    let inside = definitions.iter().any(|lines| lines.contains(&before) && lines.contains(&after));
    let after_blank = hunk.lines[cut - 1].text.trim().is_empty();
    u8::from(inside) * 2 + u8::from(!after_blank)
}

/// The numbers the next old and new lines take at each line of a hunk.
struct Starts {
    old: Vec<u32>,
    new: Vec<u32>,
}

impl Starts {
    fn of(hunk: &Hunk) -> Starts {
        let (mut next_old, mut next_new) = (hunk.old_start, hunk.new_start);
        let (mut old, mut new) = (Vec::new(), Vec::new());
        for line in &hunk.lines {
            old.push(next_old);
            new.push(next_new);
            if let Some(number) = line.old_no {
                next_old = number + 1;
            }
            if let Some(number) = line.new_no {
                next_new = number + 1;
            }
        }
        Starts { old, new }
    }

    /// The line's number after the change, or for a removed line that of the line it
    /// precedes.
    fn position(&self, hunk: &Hunk, index: usize) -> u32 {
        hunk.lines[index].new_no.unwrap_or(self.new[index])
    }
}

/// The lines `range` of `hunk` as a hunk of their own.
fn sub_hunk(hunk: &Hunk, starts: &Starts, range: std::ops::Range<usize>) -> Hunk {
    let lines: Vec<Line> = hunk.lines[range.clone()].to_vec();
    let count = |side: fn(&Line) -> Option<u32>| {
        u32::try_from(lines.iter().filter(|line| side(line).is_some()).count()).unwrap_or(u32::MAX)
    };
    Hunk {
        old_start: starts.old[range.start],
        old_len: count(|line| line.old_no),
        new_start: starts.new[range.start],
        new_len: count(|line| line.new_no),
        section: section_at(hunk, range.start).to_owned(),
        lines,
    }
}

/// The definition the lines of `hunk` from `start` on are inside: the last unindented line
/// before them on their side of the change, or nothing when that is no definition, such as a
/// CSS rule. Without such a line, it is the one git named for the hunk.
fn section_at(hunk: &Hunk, start: usize) -> &str {
    let other_side = match hunk.lines.get(start).map(|line| line.kind) {
        Some(LineKind::Removed) => LineKind::Added,
        _ => LineKind::Removed,
    };
    let above = hunk.lines[..start]
        .iter()
        .rev()
        .filter(|line| line.kind != other_side)
        .map(|line| line.text.as_str())
        .find(|text| is_outermost(text) && !is_comment(text));
    match above {
        Some(text) if starts_definition(text) => truncate::to_bytes(text, MAX_SECTION_BYTES),
        Some(_) => "",
        None => &hunk.section,
    }
}

fn is_comment(text: &str) -> bool {
    COMMENT_STARTS.iter().any(|start| text.starts_with(start))
}

/// The width of the number column when `hunk` is rendered alone, as [`render`] sets it.
fn number_width(file: &FileDiff, hunk: &Hunk) -> usize {
    hunk.lines
        .iter()
        .filter_map(|line| if file.change == Change::Deleted { line.old_no } else { line.new_no })
        .max()
        .map_or(1, |widest| widest.to_string().len())
}

fn with_hunks(file: &FileDiff, hunks: Vec<Hunk>) -> FileDiff {
    FileDiff {
        old_path: file.old_path.clone(),
        new_path: file.new_path.clone(),
        change: file.change,
        binary: file.binary,
        cut: file.cut,
        hunks,
    }
}

fn rendered_tokens(file: &FileDiff, ratio: TokenRatio) -> u64 {
    ratio.tokens(render(std::slice::from_ref(file)).len())
}

#[cfg(test)]
mod tests {
    use std::fmt::Write as _;

    use super::*;
    use crate::diff::parse;

    fn added(name: &str, body: &str) -> String {
        format!(
            "diff --git a/{name} b/{name}\nnew file mode 100644\n--- /dev/null\n+++ b/{name}\n\
             @@ -0,0 +1,1 @@\n+{body}\n"
        )
    }

    const TWO_HUNKS: &str = "diff --git a/lib.rs b/lib.rs\n--- a/lib.rs\n+++ b/lib.rs\n\
        @@ -10,1 +10,1 @@\n-let a = 1;\n+let a = 2;\n\
        @@ -90,1 +90,1 @@\n-let b = 1;\n+let b = 2;\n";

    fn tokens(files: &[FileDiff]) -> u64 {
        files.iter().map(|file| rendered_tokens(file, TokenRatio::DEFAULT)).sum()
    }

    /// The plan with `capacity` both the target and every file's room.
    fn plan_in(files: &[FileDiff], capacity: u64) -> Plan {
        let room = |_: &FileDiff| capacity;
        let sizing = Sizing {
            target: capacity,
            room: &room,
            ratio: TokenRatio::DEFAULT,
            top_level: &TopLevel::new(),
        };
        plan(files, &sizing)
    }

    fn piece(file: &FileDiff, hunk: usize) -> FileDiff {
        with_hunks(file, vec![file.hunks[hunk].clone()])
    }

    #[test]
    fn packs_whole_files_in_diff_order() {
        let files = parse(&[added("a", "1"), added("b", "2"), added("c", "3")].concat()).unwrap();

        let plan = plan_in(&files, tokens(&files[..2]));

        assert_eq!(plan.chunks, [files[..2].to_vec(), files[2..].to_vec()]);
        assert!(plan.too_large.is_empty());
    }

    #[test]
    fn leaves_out_files_without_hunks() {
        let mode_only = "diff --git a/run.sh b/run.sh\nold mode 100644\nnew mode 100755\n";
        let files = parse(&[mode_only, &added("a", "1")].concat()).unwrap();

        let plan = plan_in(&files, u64::MAX);

        assert_eq!(plan.chunks, [files[1..].to_vec()]);
    }

    #[test]
    fn splits_a_file_that_does_not_fit_at_hunk_boundaries() {
        let files = parse(TWO_HUNKS).unwrap();
        let (first, second) = (piece(&files[0], 0), piece(&files[0], 1));
        let capacity = rendered_tokens(&first, TokenRatio::DEFAULT)
            .max(rendered_tokens(&second, TokenRatio::DEFAULT));
        assert!(capacity < tokens(&files));

        let plan = plan_in(&files, capacity);

        assert_eq!(plan.chunks, [vec![first], vec![second]]);
        assert!(plan.too_large.is_empty());
    }

    #[test]
    fn leaves_out_only_the_line_too_long_to_fit_alone() {
        let huge = TWO_HUNKS.replace("+let a = 2;", &format!("+let a = \"{}\";", "x".repeat(300)));
        let files = parse(&huge).unwrap();
        let second = piece(&files[0], 1);
        let capacity = rendered_tokens(&second, TokenRatio::DEFAULT);

        let plan = plan_in(&files, capacity);

        let removed = Hunk {
            new_len: 0,
            lines: files[0].hunks[0].lines[..1].to_vec(),
            ..files[0].hunks[0].clone()
        };
        assert_eq!(plan.chunks, [vec![with_hunks(&files[0], vec![removed])], vec![second]]);
        assert_eq!(plan.too_large, ["lib.rs"]);
    }

    #[test]
    fn a_file_without_room_for_its_header_is_crowded_out_not_too_large() {
        let files = parse(TWO_HUNKS).unwrap();

        let plan = plan_in(&files, 0);

        assert!(plan.chunks.is_empty() && plan.too_large.is_empty());
        assert_eq!(plan.crowded, ["lib.rs"]);
    }

    #[test]
    fn a_file_over_the_target_gets_a_chunk_of_its_own_within_its_room() {
        let files =
            parse(&[added("a", "1"), added("big", &"x".repeat(600)), added("b", "2")].concat())
                .unwrap();
        let small = tokens(&files[..1]);
        let room = |_: &FileDiff| 1000;
        let sizing = Sizing {
            target: 2 * small + 1,
            room: &room,
            ratio: TokenRatio::DEFAULT,
            top_level: &TopLevel::new(),
        };

        let plan = plan(&files, &sizing);

        assert_eq!(plan.chunks, [files[..1].to_vec(), files[1..2].to_vec(), files[2..].to_vec()]);
        assert!(plan.too_large.is_empty() && plan.crowded.is_empty());
    }

    /// A new file of `count` functions of four lines, a blank line inside each, and a blank
    /// line after each, so that only the definitions tell the cuts between them apart.
    fn functions(count: u32) -> (Vec<FileDiff>, TopLevel) {
        let body = (1..=count).fold(String::new(), |mut body, n| {
            let _ = write!(body, "+fn f{n}() {{\n+\n+    {n}\n+}}\n+\n");
            body
        });
        let lines = count * 5;
        let diff = format!(
            "diff --git a/f.rs b/f.rs\nnew file mode 100644\n--- /dev/null\n+++ b/f.rs\n\
             @@ -0,0 +1,{lines} @@\n{body}"
        );
        let top_level = (0..count).map(|n| 5 * n + 1..=5 * n + 4).collect();
        (parse(&diff).unwrap(), TopLevel::from([("f.rs".to_owned(), top_level)]))
    }

    #[test]
    fn cuts_a_hunk_larger_than_its_room_between_definitions_keeping_every_line() {
        let (files, top_level) = functions(50);
        let room = |_: &FileDiff| 120;
        let sizing =
            Sizing { target: 60, room: &room, ratio: TokenRatio::DEFAULT, top_level: &top_level };

        let plan = plan(&files, &sizing);

        assert!(plan.chunks.len() > 2, "{} chunks", plan.chunks.len());
        let mut numbers = Vec::new();
        for chunk in &plan.chunks {
            assert_eq!(chunk.len(), 1);
            assert!(rendered_tokens(&chunk[0], TokenRatio::DEFAULT) <= 120);
            let lines = &chunk[0].hunks[0].lines;
            assert!(lines[0].text.starts_with("fn f"), "{:?}", lines[0].text);
            numbers.extend(lines.iter().map(|line| line.new_no.unwrap()));
        }
        assert_eq!(numbers, (1..=250).collect::<Vec<_>>());
        assert!(plan.too_large.is_empty());
    }

    /// `class Ledger:` with `count` changed methods, in one hunk git named `import os`.
    fn ledger(count: u32) -> Vec<FileDiff> {
        let body = (1..=count).fold(String::new(), |mut body, n| {
            let _ = write!(body, " \n     def m{n}(self):\n-        old()\n+        new()\n");
            body
        });
        let lines = 1 + count * 3;
        let diff = format!(
            "diff --git a/l.py b/l.py\n--- a/l.py\n+++ b/l.py\n\
             @@ -9,{lines} +9,{lines} @@ import os\n class Ledger:\n{body}"
        );
        parse(&diff).unwrap()
    }

    #[test]
    fn pieces_without_a_changed_line_are_not_reviewed_nor_reported() {
        let unchanged = |n: u32| format!(" \n     def m{n}(self):\n         {}\n", "x".repeat(20));
        let before: String = (1..=30).map(unchanged).collect();
        let after: String = (32..=60).map(unchanged).collect();
        let too_long = "x".repeat(2000);
        let diff = format!(
            "diff --git a/l.py b/l.py\n--- a/l.py\n+++ b/l.py\n@@ -1,182 +1,182 @@\n\
             \x20class Ledger:\n     {too_long}\n{before} \n     def m31(self):\n\
             -        old()\n+        new()\n{after}"
        );
        let files = parse(&diff).unwrap();

        let plan = plan_in(&files, 120);

        let [chunk] = plan.chunks.as_slice() else { panic!("{} chunks", plan.chunks.len()) };
        assert!(render(chunk).contains("+\t        new()"));
        assert!(plan.too_large.is_empty() && plan.crowded.is_empty());
    }

    #[test]
    fn a_piece_is_named_by_the_top_level_line_above_it_when_that_is_a_definition() {
        for (above, first, section) in [
            (
                &[" class Ledger:", " # Fees.", " "] as &[&str],
                "     def fee(self):",
                "class Ledger:",
            ),
            (
                &[" impl<T> Store<T>", " where", "     T: Clone,", " {"],
                "     fn a() {}",
                "impl<T> Store<T>",
            ),
            (&[" def total(", "     items,", " ) -> int:"], "     return 1", "def total("),
            (&[" body {", "   margin: 0;", " }", " .card {"], "   color: red;", ""),
            (&[" def kept():", "     a()", "-def gone():"], "     b()", "def kept():"),
            (&["-def old(x):", "+def new(x):"], "-    a()", "def old(x):"),
            (&["     a()"], "     b()", "import os"),
        ] {
            let lines = [above, &[first]].concat();
            let count = |other| lines.iter().filter(|line| !line.starts_with(other)).count();
            let diff = format!(
                "diff --git a/a b/a\n--- a/a\n+++ b/a\n@@ -9,{} +9,{} @@ import os\n{}\n",
                count('+'),
                count('-'),
                lines.join("\n")
            );
            let files = parse(&diff).unwrap();

            assert_eq!(section_at(&files[0].hunks[0], above.len()), section, "{lines:?}");
        }
    }

    #[test]
    fn a_piece_names_the_definition_it_starts_inside() {
        let files = ledger(50);
        let room = |_: &FileDiff| 120;
        let sizing = Sizing {
            target: 60,
            room: &room,
            ratio: TokenRatio::DEFAULT,
            top_level: &TopLevel::new(),
        };

        let plan = plan(&files, &sizing);

        assert!(plan.chunks.len() > 2);
        let region_lines: Vec<String> = plan
            .chunks
            .iter()
            .map(|chunk| render(chunk).lines().nth(1).unwrap().to_owned())
            .collect();
        assert_eq!(region_lines[0], "@@");
        assert!(
            region_lines[1..].iter().all(|line| line == "@@ class Ledger:"),
            "{region_lines:?}"
        );
    }

    #[test]
    fn falls_back_to_blank_lines_without_definitions() {
        let (files, _) = functions(50);
        let room = |_: &FileDiff| 120;
        let sizing = Sizing {
            target: 60,
            room: &room,
            ratio: TokenRatio::DEFAULT,
            top_level: &TopLevel::new(),
        };

        let plan = plan(&files, &sizing);

        assert!(plan.chunks.len() > 2);
        for chunk in &plan.chunks[..plan.chunks.len() - 1] {
            let lines = &chunk[0].hunks[0].lines;
            assert_eq!(lines.last().unwrap().text, "");
        }
    }

    #[test]
    fn a_piece_keeps_its_real_line_numbers_and_hunk_position() {
        let (files, top_level) = functions(50);
        let room = |_: &FileDiff| 120;
        let sizing =
            Sizing { target: 60, room: &room, ratio: TokenRatio::DEFAULT, top_level: &top_level };

        let plan = plan(&files, &sizing);

        let second = &plan.chunks[1][0].hunks[0];
        let first_line = second.lines[0].new_no.unwrap();
        assert_eq!(second.new_start, first_line);
        assert_eq!(second.new_len, u32::try_from(second.lines.len()).unwrap());
        assert!(render(&plan.chunks[1]).contains(&format!("\n{first_line} +\tfn f")));
    }
}
