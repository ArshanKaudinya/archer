//! Finding a model's quoted evidence in the code it was shown.

use std::cmp::Reverse;
use std::collections::HashMap;
use std::ops::RangeInclusive;

use crate::diff::{Change, FileDiff, Hunk, Line, LineKind, escape_for_prompt, escape_path};
use crate::finding::normalize_evidence;

/// Lines of slack on each side of the claimed range, to absorb small miscounts.
const SLACK_LINES: u32 = 3;
/// Shorter evidence matches too much code by accident to prove anything, even as a whole line,
/// such as `return` or `else {`.
pub(crate) const MIN_EVIDENCE_CHARS: usize = 8;

/// Lines of slack on each side of the claimed range for code that only resembles a quote.
const RESEMBLING_SLACK_LINES: u32 = 6;
/// The most lines of code stored in place of a quote that is not in the code word for word.
const MAX_STORED_LINES: usize = 12;
/// The most characters of such code, whitespace left out, so that a minified line is never
/// stored whole for a few words of it.
const MAX_STORED_CHARS: usize = 1000;
/// Shorter quotes resemble too much other code: one character of 12 is all that may differ.
const MIN_RESEMBLING_CHARS: usize = 12;
/// How alike two texts are when one holds the other, as [`likeness`] counts it.
const FULL_LIKENESS: usize = 1000;
/// The least likeness at which code counts as what a quote was meant to copy.
const MIN_LIKENESS: usize = 850;

/// Where a finding's evidence is.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Location {
    /// The evidence is in the code shown for this file.
    Found(Grounded),
    /// No file in the chunk is shown under the finding's path.
    UnknownPath,
    /// The evidence is too short, is at several places far from the claimed lines, or is
    /// nowhere in the file, and near those lines no code resembles it or holds its every line.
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
    /// The evidence in the form that matched, or the code shown on these lines when the
    /// evidence leaves lines of it out or only resembles it.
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

/// Every side; of places equally near, the one on the first of them wins.
const SIDES: [Side; 3] = [Side::AsShown, Side::New, Side::Old];

/// The file and the positions of the first and last lines of a quote.
type Place<'a> = (&'a FileDiff, u32, u32);

/// Looks for `evidence` within the lines of `path` in `chunk` whose shown number lies in
/// `claimed`, widened by [`SLACK_LINES`] on each side, and failing that, in every line of
/// `path` in `chunk`, where it counts only when it is whole words at one place.
///
/// `path` is compared with each path as the prompt showed it, so a renamed file is found
/// under its old path too. Lines are compared in the escaped form the model saw, joined by
/// line breaks, with every run of whitespace counted as one space. A match lies within one
/// hunk, on one of [`SIDES`]. Of several matches near the claimed lines, the one starting
/// closest to the first of them wins.
///
/// Every form of the evidence that [`quote_forms`] gives is looked for near the claimed lines
/// and then everywhere before the next one is. Evidence that is nowhere in the file in any of
/// them may be whole lines of the code [`with_lines_left_out`], and is last compared with the
/// code by [`resembling`]. Either way the code itself is what is given back, so text that was
/// not shown is never evidence.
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
    let found = |(file, line_start, line_end): Place<'_>, evidence: String| {
        Location::Found(Grounded { path: file.path().to_owned(), line_start, line_end, evidence })
    };
    for form in &forms {
        if let Some(place) = nearest(&files, &claimed, form) {
            return found(place, form.clone());
        }
        match occurrence(&files, form) {
            Occurrence::Nowhere => {}
            Occurrence::Once(place) => return found(place, form.clone()),
            Occurrence::Repeated => return Location::NotFound,
        }
    }
    let code_meant = forms
        .iter()
        .find_map(|form| with_lines_left_out(&files, &claimed, form))
        .or_else(|| resembling(&files, &claimed, evidence));
    match code_meant {
        Some((place, code)) => found(place, code),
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
    let code_only = without_line_prefixes(evidence);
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

fn without_line_prefixes(evidence: &str) -> String {
    evidence.lines().map(without_line_prefix).collect::<Vec<_>>().join("\n")
}

/// `line` without the number, marker and tab that the prompt shows before each line of code,
/// or `line` itself when it starts with neither a number nor a marker. The model may write
/// spaces for the tab.
fn without_line_prefix(line: &str) -> &str {
    let prefixed = line.trim_start();
    let unnumbered = prefixed.trim_start_matches(|c: char| c.is_ascii_digit());
    let at_marker = unnumbered.strip_prefix(' ').unwrap_or(unnumbered);
    let code = at_marker.strip_prefix(['+', '-']).unwrap_or(unnumbered);
    let ends_prefix = code.is_empty() || code.starts_with([' ', '\t']);
    if code.len() == prefixed.len() || !ends_prefix {
        return line;
    }
    code.trim_start_matches(' ')
        .strip_prefix('\t')
        .or_else(|| code.strip_prefix(' '))
        .unwrap_or(code)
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
/// [`SLACK_LINES`] of them, on any side.
fn nearest<'a>(
    files: &[&'a FileDiff],
    claimed: &RangeInclusive<u32>,
    evidence: &str,
) -> Option<Place<'a>> {
    let needle = needle(evidence)?;
    let window =
        claimed.start().saturating_sub(SLACK_LINES)..=claimed.end().saturating_add(SLACK_LINES);
    SIDES
        .into_iter()
        .flat_map(|side| places(files, side, Some(&window), &needle))
        .min_by_key(|(_, first, _)| first.abs_diff(*claimed.start()))
}

/// How often the lines shown for a file hold a quote.
enum Occurrence<'a> {
    Nowhere,
    Once(Place<'a>),
    Repeated,
}

/// How often `files` hold `evidence`, as whole words. Code that the change removes and adds
/// again, as when it re-indents a block, is at the one place it has after the change.
fn occurrence<'a>(files: &[&'a FileDiff], evidence: &str) -> Occurrence<'a> {
    let Some(needle) = needle(evidence) else { return Occurrence::Nowhere };
    let after = places(files, Side::New, None, &needle);
    let others: Vec<Place<'a>> = [Side::AsShown, Side::Old]
        .into_iter()
        .flat_map(|side| places(files, side, None, &needle))
        .collect();
    let Some(&place) = after.first().or(others.first()) else { return Occurrence::Nowhere };
    let (file, first, last) = place;
    let is_place =
        |other: &Place<'_>| std::ptr::eq(other.0, file) && (other.1, other.2) == (first, last);
    let once = if after.is_empty() {
        others.iter().all(is_place)
    } else {
        let change = with_its_change(file, first..=last);
        let in_change = |other: &Place<'_>| {
            std::ptr::eq(other.0, file) && other.1 <= *change.end() && other.2 >= *change.start()
        };
        after.iter().all(is_place) && others.iter().all(in_change)
    };
    if once { Occurrence::Once(place) } else { Occurrence::Repeated }
}

/// The positions `lines` of `file` with those of every run of changed lines they touch.
fn with_its_change(file: &FileDiff, lines: RangeInclusive<u32>) -> RangeInclusive<u32> {
    let (mut first, mut last) = lines.clone().into_inner();
    for hunk in &file.hunks {
        let positions: Vec<(u32, &Line)> = positioned(file, hunk).collect();
        for run in positions.split(|(_, line)| line.kind == LineKind::Context) {
            if let (Some(&(start, _)), Some(&(end, _))) = (run.first(), run.last())
                && start <= *lines.end()
                && end >= *lines.start()
            {
                first = first.min(start);
                last = last.max(end);
            }
        }
    }
    first..=last
}

/// The code of `files` that `evidence` quotes with lines left out, and its place: the fewest
/// lines of one side of one hunk that hold every line of the evidence whole and in order, or
/// of several such runs, the one starting closest to the first of the `claimed` lines.
///
/// Every line of the run is within [`SLACK_LINES`] of the `claimed` lines, so the model named
/// the lines it left out as part of its finding, and the run is within what is stored.
fn with_lines_left_out<'a>(
    files: &[&'a FileDiff],
    claimed: &RangeInclusive<u32>,
    evidence: &str,
) -> Option<(Place<'a>, String)> {
    needle(evidence)?;
    let quoted: Vec<String> =
        evidence.lines().map(normalize_evidence).filter(|line| !line.is_empty()).collect();
    if quoted.len() < 2 {
        return None;
    }
    let window =
        claimed.start().saturating_sub(SLACK_LINES)..=claimed.end().saturating_add(SLACK_LINES);
    let mut fewest: Option<((usize, u32), (Place<'a>, String))> = None;
    for side in [Side::New, Side::Old] {
        for &file in files {
            for hunk in &file.hunks {
                let lines: Vec<(u32, &Line)> = positioned(file, hunk)
                    .filter(|(position, line)| window.contains(position) && is_on(side, line.kind))
                    .collect();
                let code: Vec<String> = lines
                    .iter()
                    .map(|(_, line)| normalize_evidence(&escape_for_prompt(&line.text)))
                    .collect();
                for start in 0..code.len() {
                    let Some(more) = lines_until_quoted(&code[start..], &quoted) else { continue };
                    if more >= MAX_STORED_LINES {
                        continue;
                    }
                    let stored = shown_text(&lines[start..=start + more]);
                    if stored.chars().filter(|c| !c.is_whitespace()).count() > MAX_STORED_CHARS {
                        continue;
                    }
                    let (first, last) = (lines[start].0, lines[start + more].0);
                    let rank = (more, first.abs_diff(*claimed.start()));
                    if fewest.as_ref().is_none_or(|(known, _)| rank < *known) {
                        fewest = Some((rank, ((file, first, last), stored)));
                    }
                }
            }
        }
    }
    fewest.map(|(_, code_meant)| code_meant)
}

/// How many lines after the first of `code` the last line of `quoted` is, when `code` starts
/// with the first quoted line and each later one is the next line of `code` equal to it.
fn lines_until_quoted(code: &[String], quoted: &[String]) -> Option<usize> {
    let (first, rest) = quoted.split_first()?;
    if code.first()? != first {
        return None;
    }
    let mut at = 0;
    for line in rest {
        at += 1 + code.get(at + 1..)?.iter().position(|shown| shown == line)?;
    }
    Some(at)
}

/// How good a run of lines is as what a quote was meant to copy: its likeness, whether it is
/// near the claimed lines, then the fewer lines it has after its first, and the closer that
/// one is to the first claimed, the better.
type Rank = (usize, bool, Reverse<usize>, Reverse<u32>);

/// The code of `files` that `evidence`, which is nowhere in them, was meant to copy, and its
/// place: the run of whole lines of one side of one hunk most like it, or the shortest of
/// several.
///
/// Whitespace is left out of the comparison and quote characters count as the same. The code
/// most like the evidence in all of `files` must be within [`RESEMBLING_SLACK_LINES`] of the
/// `claimed` lines: when it is elsewhere, the evidence names that other code, not a near line
/// that happens to look alike. Its operators and digits must be the evidence's too, since a
/// quote with another `<`, `!` or number was not misread in passing.
fn resembling<'a>(
    files: &[&'a FileDiff],
    claimed: &RangeInclusive<u32>,
    evidence: &str,
) -> Option<(Place<'a>, String)> {
    let quote = comparable(&without_line_prefixes(evidence));
    if quote.len() < MIN_RESEMBLING_CHARS {
        return None;
    }
    let window = claimed.start().saturating_sub(RESEMBLING_SLACK_LINES)
        ..=claimed.end().saturating_add(RESEMBLING_SLACK_LINES);
    let sides = [Side::New, Side::Old].into_iter().flat_map(|side| {
        files.iter().flat_map(move |&file| {
            file.hunks.iter().map(move |hunk| {
                let lines = positioned(file, hunk).filter(|(_, line)| is_on(side, line.kind));
                (file, lines.collect::<Vec<_>>())
            })
        })
    });

    let mut best_rank: Option<Rank> = None;
    let mut best = None;
    for (file, lines) in sides {
        for (start, &(first, _)) in lines.iter().enumerate() {
            let mut code: Vec<Glyph> = Vec::new();
            for (more, &(last, line)) in lines[start..].iter().take(MAX_STORED_LINES).enumerate() {
                code.extend(comparable(&escape_for_prompt(&line.text)));
                if code.len() > MAX_STORED_CHARS {
                    break;
                }
                let least = best_rank.map_or(MIN_LIKENESS, |(likeness, ..)| likeness);
                let Some(likeness) = likeness(&quote, &code, least) else { continue };
                let is_near = window.contains(&first) && window.contains(&last);
                let distance = first.abs_diff(*claimed.start());
                let rank = (likeness, is_near, Reverse(more), Reverse(distance));
                if best_rank.is_some_and(|known| rank <= known) {
                    continue;
                }
                best_rank = Some(rank);
                let names_the_code =
                    likeness == FULL_LIKENESS || deciding_marks(&quote).eq(deciding_marks(&code));
                best = (is_near && names_the_code)
                    .then(|| ((file, first, last), shown_text(&lines[start..=start + more])));
            }
        }
    }
    best
}

/// The lines as the prompt shows them, without numbers and markers.
fn shown_text(lines: &[(u32, &Line)]) -> String {
    lines.iter().map(|(_, line)| escape_for_prompt(&line.text)).collect::<Vec<_>>().join("\n")
}

/// A character of code compared without its whitespace.
#[derive(Clone, Copy)]
struct Glyph {
    /// The character, every kind of quote character as the same one.
    char: char,
    /// Whether it and the character before it are of one word.
    continues_word: bool,
}

/// The characters of `text` that say what code it is.
fn comparable(text: &str) -> Vec<Glyph> {
    let mut before = ' ';
    let mut glyphs = Vec::with_capacity(text.len());
    for c in text.chars() {
        if !c.is_whitespace() {
            let char = if matches!(c, '\'' | '`') { '"' } else { c };
            let continues_word = is_word_char(before) && is_word_char(c);
            glyphs.push(Glyph { char, continues_word });
        }
        before = c;
    }
    glyphs
}

fn is_word_char(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

/// The operators and digits of `code`, in order.
fn deciding_marks(code: &[Glyph]) -> impl Iterator<Item = char> {
    code.iter()
        .map(|glyph| glyph.char)
        .filter(|c| c.is_ascii_digit() || "<>=!+-*/%&|^~".contains(*c))
}

/// How alike `quote` and `code` are, or `None` when less than `least`: [`FULL_LIKENESS`] when
/// `code` holds `quote` as whole words, or else its share of twice their longest common
/// subsequence in the characters of both.
fn likeness(quote: &[Glyph], code: &[Glyph], least: usize) -> Option<usize> {
    if holds_words(code, quote) {
        return Some(FULL_LIKENESS);
    }
    let share = |common: usize| 2 * common * FULL_LIKENESS / (quote.len() + code.len());
    // The subsequence takes time in proportion to both lengths, so it is worked out only when
    // the characters the two share, in any order, could be enough.
    if share(quote.len().min(code.len())) < least || share(shared_chars(quote, code)) < least {
        return None;
    }
    Some(share(common_subsequence_len(quote, code))).filter(|likeness| *likeness >= least)
}

/// Whether `code` holds `quote`, neither end of it within a word.
fn holds_words(code: &[Glyph], quote: &[Glyph]) -> bool {
    code.windows(quote.len()).enumerate().any(|(start, window)| {
        window.iter().zip(quote).all(|(a, b)| a.char == b.char)
            && !window.first().is_some_and(|glyph| glyph.continues_word)
            && !code.get(start + quote.len()).is_some_and(|glyph| glyph.continues_word)
    })
}

/// How many characters `a` and `b` share, in any order.
fn shared_chars(a: &[Glyph], b: &[Glyph]) -> usize {
    let mut counts: HashMap<char, usize> = HashMap::new();
    for glyph in a {
        *counts.entry(glyph.char).or_default() += 1;
    }
    let shared = |glyph: &&Glyph| match counts.get_mut(&glyph.char) {
        Some(left) if *left > 0 => {
            *left -= 1;
            true
        }
        _ => false,
    };
    b.iter().filter(shared).count()
}

/// The length of the longest sequence of characters both `a` and `b` hold in the same order.
fn common_subsequence_len(a: &[Glyph], b: &[Glyph]) -> usize {
    // `lengths[j]` is the answer for the characters of `a` read so far and the first `j` of `b`.
    let mut lengths = vec![0; b.len() + 1];
    for glyph in a {
        let mut before = 0;
        for (j, other) in b.iter().enumerate() {
            let without = lengths[j + 1];
            lengths[j + 1] =
                if glyph.char == other.char { before + 1 } else { without.max(lengths[j]) };
            before = without;
        }
    }
    lengths[b.len()]
}

/// Every place of `needle` on `side` of the hunks of `files`, in the order shown: among the
/// lines whose position is in `window`, or without one, among all lines as whole words, since
/// far from the claimed lines nothing else tells `load(x)` from the end of `preload(x)`.
fn places<'a>(
    files: &[&'a FileDiff],
    side: Side,
    window: Option<&RangeInclusive<u32>>,
    needle: &str,
) -> Vec<Place<'a>> {
    let mut places = Vec::new();
    for &file in files {
        for hunk in &file.hunks {
            let lines: Vec<(u32, &Line)> = positioned(file, hunk)
                .filter(|(position, line)| {
                    window.is_none_or(|window| window.contains(position)) && is_on(side, line.kind)
                })
                .collect();
            places.extend(
                matches(&lines, needle, window.is_none())
                    .into_iter()
                    .map(|(first, last)| (file, first, last)),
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
/// the same way, as the positions of the first and last lines it touches. With `whole_words`,
/// a match that starts or ends within a word does not count.
fn matches(lines: &[(u32, &Line)], needle: &str, whole_words: bool) -> Vec<(u32, u32)> {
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
    // Whether the byte is within a word, so that a match that ends or starts there splits it.
    let splits_word = |byte: usize| {
        let (before, after) = haystack.split_at(byte);
        before.ends_with(is_word_char) && after.starts_with(is_word_char)
    };
    haystack
        .match_indices(needle)
        .filter(|(start, _)| {
            !whole_words || !(splits_word(*start) || splits_word(start + needle.len()))
        })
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

    const UNLOCKED: &str = "diff --git a/stats.go b/stats.go\n--- a/stats.go\n+++ b/stats.go\n\
        @@ -20,5 +20,8 @@ func track() {\n \tc.mu.Lock()\n \tc.visits[path]++\n \tc.mu.Unlock()\n\
        +\tif cookie, err := r.Cookie(\"visitor\"); err == nil {\n\
        +\t\tc.visitors[cookie.Value] = struct{}{}\n+\t}\n \tnext.ServeHTTP(w, r)\n }\n";

    #[test]
    fn a_quote_that_leaves_lines_out_is_stored_as_the_code_from_its_first_line_to_its_last() {
        let quote = "c.visits[path]++\nc.visitors[cookie.Value] = struct{}{}";

        let Location::Found(grounded) = locate_in(UNLOCKED, "stats.go", 21..=24, quote) else {
            panic!("a quote of two lines of the change is evidence");
        };

        assert_eq!((grounded.line_start, grounded.line_end), (21, 24));
        assert_eq!(
            grounded.evidence,
            "\tc.visits[path]++\n\tc.mu.Unlock()\n\
             \tif cookie, err := r.Cookie(\"visitor\"); err == nil {\n\
             \t\tc.visitors[cookie.Value] = struct{}{}"
        );
        assert!(shows(&parse(UNLOCKED).unwrap(), "stats.go", &(21..=24), &grounded.evidence));
    }

    #[test]
    fn a_quote_that_leaves_lines_out_must_be_whole_lines_in_order_near_the_claim() {
        let reordered = "c.visitors[cookie.Value] = struct{}{}\nc.visits[path]++";
        let part_of_a_line = "c.visits[path]\nc.visitors[cookie.Value] = struct{}{}";
        let in_order = "c.visits[path]++\nc.visitors[cookie.Value] = struct{}{}";

        assert_eq!(locate_in(UNLOCKED, "stats.go", 21..=24, reordered), Location::NotFound);
        assert_eq!(locate_in(UNLOCKED, "stats.go", 21..=24, part_of_a_line), Location::NotFound);
        assert_eq!(locate_in(UNLOCKED, "stats.go", 40..=44, in_order), Location::NotFound);
    }

    #[test]
    fn a_quote_that_leaves_lines_out_takes_the_fewest_lines_that_hold_it() {
        let idle = "+wait_until_the_queue_is_idle()";
        let diff = one_hunk(&["+retry(job)", idle, "+retry(job)", idle, "+commit(job)"]);

        let location = locate_in(&diff, "a.py", 1..=5, "retry(job)\ncommit(job)");

        assert_eq!(span(&location), Some((3, 5)));
    }

    #[test]
    fn a_quote_that_leaves_out_more_lines_than_are_stored_is_not_evidence() {
        let mut lines = vec!["+open(path)"];
        lines.extend(["+step()"; MAX_STORED_LINES - 1]);
        lines.push("+close(path)");

        let location = locate_in(&one_hunk(&lines), "a.py", 1..=14, "open(path)\nclose(path)");

        assert_eq!(location, Location::NotFound);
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

    /// A diff of `a.py` whose one hunk, at line 1, has `lines`, each led by its marker.
    fn one_hunk(lines: &[&str]) -> String {
        let count = |other| lines.iter().filter(|line| !line.starts_with(other)).count();
        format!(
            "diff --git a/a.py b/a.py\n--- a/a.py\n+++ b/a.py\n@@ -1,{} +1,{} @@\n{}\n",
            count('+'),
            count('-'),
            lines.join("\n")
        )
    }

    #[test]
    fn the_place_nearest_the_claim_wins_whichever_side_it_is_on() {
        let diff = one_hunk(&[
            " a = load(user)",
            "-check(user)",
            "+audit(user)",
            " save(a)",
            " a = load(user)",
            " audit(user)",
        ]);

        let location = locate_in(&diff, "a.py", 1..=2, "a = load(user)\naudit(user)");

        assert_eq!(span(&location), Some((1, 2)));
    }

    #[test]
    fn a_number_that_is_part_of_the_code_is_not_stripped_when_the_quote_is_verbatim() {
        let rows: Vec<String> = (1..=20)
            .map(|n| {
                if n == 3 || n == 15 { format!("+{n}\tAlice Jones") } else { format!("+{n}\tBob") }
            })
            .collect();
        let diff = one_hunk(&rows.iter().map(String::as_str).collect::<Vec<_>>());

        assert_eq!(span(&locate_in(&diff, "a.py", 14..=14, "3\tAlice Jones")), Some((3, 3)));
    }

    #[test]
    fn far_from_the_claim_a_quote_must_be_whole_words() {
        let diff = one_hunk(&["-x = 1", "+rows = preload(user)", " total = add(rows, 'fee')"]);

        assert_eq!(locate_in(&diff, "a.py", 90..=90, "load(user)"), Location::NotFound);
        assert_eq!(locate_in(&diff, "a.py", 90..=90, "rows = preload(us"), Location::NotFound);
        assert_eq!(span(&locate_in(&diff, "a.py", 90..=90, "preload(user)")), Some((1, 1)));
        assert_eq!(locate_in(&diff, "a.py", 2..=2, "dd(rows, \"fee\")"), Location::NotFound);
    }

    #[test]
    fn a_block_the_change_reindents_is_at_one_place() {
        let diff = one_hunk(&[
            "-alpha(user)",
            "-beta(user)",
            "+if user:",
            "+    alpha(user)",
            "+    beta(user)",
            " save(user)",
        ]);
        let repeated =
            one_hunk(&["-beta(user)", "+if user:", "+    beta(user)", "+    beta(user)"]);
        let apart = one_hunk(&["-beta(user)", " save(user)", "+beta(user)"]);

        assert_eq!(span(&locate_in(&diff, "a.py", 90..=90, "beta(user)")), Some((3, 3)));
        assert_eq!(locate_in(&repeated, "a.py", 90..=90, "beta(user)"), Location::NotFound);
        assert_eq!(locate_in(&apart, "a.py", 90..=90, "beta(user)"), Location::NotFound);
    }

    #[test]
    fn strips_the_prefix_of_a_blank_line_whose_tab_was_trimmed() {
        let diff = one_hunk(&["+first(user)", "+", "+second(user)", " ", " third(user)"]);
        let quote = "1 +\tfirst(user)\n2 +\n3 +\tsecond(user)\n4\n5  \tthird(user)";

        let location = locate_in(&diff, "a.py", 1..=5, quote);

        let Location::Found(grounded) = location else { panic!("{location:?}") };
        assert_eq!((grounded.line_start, grounded.line_end), (1, 5));
        assert_eq!(grounded.evidence, "first(user)\n\nsecond(user)\n\nthird(user)");
    }

    #[test]
    fn a_deleted_line_repeated_in_its_file_is_at_several_places() {
        let diff = "diff --git a/o.py b/o.py\ndeleted file mode 100644\n--- a/o.py\n+++ /dev/null\n\
            @@ -1,3 +0,0 @@\n-same(user)\n-other()\n-same(user)\n";

        assert_eq!(span(&locate_in(diff, "o.py", 3..=3, "same(user)")), Some((3, 3)));
        assert_eq!(locate_in(diff, "o.py", 30..=30, "same(user)"), Location::NotFound);
    }

    const FEED: &str = "diff --git a/feed.py b/feed.py\n--- a/feed.py\n+++ b/feed.py\n\
        @@ -10,7 +10,10 @@\n def feed(rows, after):\n-    last = rows[0][\"created_at\"]\n\
        +    last = rows[-1][\"created_at\"] if len(rows) == PAGE_SIZE else None\n\
        +    names = sorted(\n+        row[\"name\"] for row in rows\n+    )\n\
        \x20    audit(\"feed read\", after)\n     return last\n \n def limit():\n\
        -    return 25\n+    return 50\n";

    /// The lines and the evidence `quote`, claimed at `line` of [`FEED`], is stored with.
    fn stored(line: u32, quote: &str) -> Option<(u32, u32, String)> {
        match locate_in(FEED, "feed.py", line..=line, quote) {
            Location::Found(found) => Some((found.line_start, found.line_end, found.evidence)),
            _ => None,
        }
    }

    #[test]
    fn a_quote_copied_almost_right_is_stored_as_the_code_it_copies() {
        let last = "    last = rows[-1][\"created_at\"] if len(rows) == PAGE_SIZE else None";
        for quote in [
            "last = rows[-1]['created_at'] if len(rows) == PAGE_SIZE else None",
            "rows[-1]['created_at']",
            "last = rows[-1][\"created_at\"] if len(rows)==PAGE_SIZE else None",
            "last = rows[-1][\"created_at\"] if len(items) == PAGE_SIZE else None",
            "11 +    last = rows[-1]['created_at'] if len(rows) == PAGE_SIZE else None",
        ] {
            assert_eq!(stored(11, quote), Some((11, 11, last.to_owned())), "{quote}");
        }
        assert_eq!(
            stored(17, "names = sorted(row['name'] for row in rows)"),
            Some((
                12,
                14,
                "    names = sorted(\n        row[\"name\"] for row in rows\n    )".to_owned()
            ))
        );
        assert_eq!(
            stored(11, "last = rows[0]['created_at']"),
            Some((11, 11, "    last = rows[0][\"created_at\"]".to_owned())),
            "code the change removed"
        );
    }

    #[test]
    fn a_prefix_copied_with_spaces_for_its_tab_is_stripped() {
        for quote in ["15      audit(\"feed read\", after)", "15 +    audit(\"feed read\", after)"]
        {
            let (first, last, evidence) = stored(15, quote).unwrap();

            assert_eq!((first, last), (15, 15));
            assert_eq!(evidence.trim(), "audit(\"feed read\", after)");
        }
    }

    #[test]
    fn a_quote_of_other_code_does_not_resemble_the_code_near_it() {
        for quote in [
            // Another operator, number or index than the code's.
            "last = rows[-1]['created_at'] if len(rows) != PAGE_SIZE else None",
            "last = rows[-2]['created_at'] if len(rows) == PAGE_SIZE else None",
            // Other code, and too little of any.
            "first = columns.get('created_at', None)",
            "rows['name']",
            // The end and the start of a word.
            "ows[-1]['created_at']",
            "rows[-1]['created_at'] if le",
            "return 'las'",
        ] {
            assert_eq!(stored(11, quote), None, "{quote}");
        }
        assert_eq!(stored(21, "last = rows[-1]['created_at'] if len(rows)"), None, "too far");
    }

    #[test]
    fn a_quote_of_a_line_far_off_does_not_match_a_near_line_like_it() {
        let filler = "+step()\n".repeat(20);
        let diff = format!(
            "diff --git a/a.py b/a.py\n--- a/a.py\n+++ b/a.py\n@@ -0,0 +1,22 @@\n\
             +comment.deleted_at = load(\"at\")\n{filler}+comment.deleted_by = load(\"at\")\n"
        );

        assert_eq!(
            locate_in(&diff, "a.py", 1..=1, "comment.deleted_by = load('at')"),
            Location::NotFound
        );
        assert_eq!(
            span(&locate_in(&diff, "a.py", 1..=1, "comment.deleted_at = load('at')")),
            Some((1, 1))
        );
    }

    #[test]
    fn likeness_agrees_with_the_ratio_it_was_measured_with() {
        // Python's `difflib.SequenceMatcher(None, a, b).ratio()` of each pair, in thousandths.
        for (a, b, ratio) in [
            ("comment.deleted_at=None;", "comment.deleted_by=None;", 916),
            ("defsubtotal(lines):", "deftotal(lines):", 914),
            ("defget(self,project_id):", "defremove(self,project_id):", 862),
            (
                "letend=self.first_at_or_after(to_ms);",
                "letstart=self.first_at_or_after(from_ms);",
                846,
            ),
            ("invites.delete(invite.token);", "invites.set(invite.token,invite);", 806),
        ] {
            let found = likeness(&comparable(a), &comparable(b), 0).unwrap();

            assert!(found.abs_diff(ratio) <= 1, "{a} and {b}: {found}");
        }
    }

    #[test]
    fn code_a_quote_only_resembles_still_counts_as_shown() {
        let files = parse(FEED).unwrap();
        let (first, last, evidence) =
            stored(12, "names = sorted(row['name'] for row in rows)").unwrap();

        assert!(shows(&files, "feed.py", &(first..=last), &evidence));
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
