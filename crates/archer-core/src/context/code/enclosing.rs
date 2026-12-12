//! Which functions a hunk changes, in a file the code index did not parse, guessed from the
//! hunk's text alone.
//!
//! Git's own name for a hunk, the text after its second `@@`, is the last function line
//! before the hunk starts. Archer's diffs show whole functions, so each hunk starts at the
//! changed function and that name is the function before it. The hunk's lines are read
//! instead: a function holds the lines indented under it. A wrong guess sends the reviewer
//! to unrelated code, which costs more than a missing caller, so whatever is unclear is
//! left out.

use std::collections::HashSet;
use std::collections::hash_map::{Entry, HashMap};
use std::ops::RangeInclusive;
use std::path::Path;

use crate::diff::{Hunk, Line, LineKind};

/// The most lines of one file's hunks read. Hunks past them are not read, so a huge diff
/// costs no more than this many lines.
pub(super) const MAX_LINES_READ: usize = 20_000;

/// The bytes at the start of each line that are read. Real declarations are shorter, and a
/// longer line costs no more.
const MAX_LINE_BYTES: usize = 512;

/// The extensions of programming languages whose functions are declared in a way
/// [`function_name`] reads. Documentation, configuration and data files are never guessed
/// at.
const GUESSED_EXTENSIONS: [&str; 41] = [
    "bash", "c", "cc", "cjs", "cpp", "cs", "cts", "cxx", "dart", "ex", "exs", "go", "groovy", "h",
    "hh", "hpp", "hxx", "java", "jl", "js", "jsx", "kt", "kts", "lua", "m", "mjs", "mm", "mts",
    "php", "pl", "pm", "py", "pyi", "r", "rb", "rs", "scala", "sh", "swift", "ts", "tsx",
];

/// Words that declare a function, followed by its name.
const DECLARING_WORDS: [&str; 8] =
    ["def", "fn", "func", "function", "sub", "proc", "fun", "method"];

/// Words that lead a line that declares nothing, or that cannot be a function's name.
const CONTROL_WORDS: [&str; 30] = [
    "await",
    "case",
    "catch",
    "defer",
    "do",
    "elif",
    "else",
    "except",
    "for",
    "foreach",
    "func",
    "function",
    "go",
    "if",
    "lambda",
    "lock",
    "match",
    "new",
    "raise",
    "return",
    "switch",
    "synchronized",
    "throw",
    "try",
    "unless",
    "until",
    "when",
    "while",
    "with",
    "yield",
];

/// Text before a name on its line that makes the name a call rather than a declaration.
const CALL_MARKS: [&str; 6] = [".", "=", "(", ",", "->", "=>"];

/// A function the hunks of a file seem to change.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct GuessedFunction<'h> {
    pub(super) name: &'h str,
    /// Its own lines in the new file, from its declaration to the next line indented no
    /// deeper, when a hunk shows its declaration there.
    pub(super) own_lines: Option<RangeInclusive<u32>>,
}

/// The functions a file's hunks seem to change, as far as they were read.
#[derive(Debug, Default, PartialEq, Eq)]
pub(super) struct Guessed<'h> {
    /// Each once, in the order found.
    pub(super) functions: Vec<GuessedFunction<'h>>,
    /// The hunks past the first [`MAX_LINES_READ`] lines, which were not read.
    pub(super) hunks_not_read: usize,
}

/// Whether changed functions are guessed in the file at `path`, judged by its extension.
pub(super) fn guessed_in(path: &str) -> bool {
    Path::new(path).extension().and_then(|extension| extension.to_str()).is_some_and(|extension| {
        GUESSED_EXTENSIONS.iter().any(|known| known.eq_ignore_ascii_case(extension))
    })
}

/// The functions `hunks`, a file's, change: for each run of changed lines, the function
/// around it, and each function line a hunk removes. A function a hunk adds has no callers
/// yet, so it is left out. Each line is read a fixed number of times, so the time taken
/// grows with the hunks' size, never faster.
pub(super) fn changed_functions(hunks: &[Hunk]) -> Guessed<'_> {
    let mut guessed = Guessed::default();
    let mut found_at: HashMap<&str, usize> = HashMap::new();
    let mut lines_read = 0;
    for (index, hunk) in hunks.iter().enumerate() {
        lines_read += hunk.lines.len();
        if lines_read > MAX_LINES_READ {
            guessed.hunks_not_read = hunks.len() - index;
            break;
        }
        let mut own_lines = own_lines_of_declarations(hunk);
        for name in names_in(hunk) {
            match found_at.entry(name) {
                Entry::Occupied(found) => {
                    let known = &mut guessed.functions[*found.get()];
                    if known.own_lines.is_none() {
                        known.own_lines = own_lines.remove(name);
                    }
                }
                Entry::Vacant(slot) => {
                    slot.insert(guessed.functions.len());
                    let own_lines = own_lines.remove(name);
                    guessed.functions.push(GuessedFunction { name, own_lines });
                }
            }
        }
    }
    guessed
}

/// A hunk line, as far as guessing reads it.
struct Shape<'h> {
    kind: LineKind,
    new_no: Option<u32>,
    indentation: usize,
    has_word: bool,
    declares: Option<&'h str>,
}

impl<'h> Shape<'h> {
    fn of(line: &'h Line) -> Shape<'h> {
        let text = considered(&line.text);
        let has_word = has_word(text);
        Shape {
            kind: line.kind,
            new_no: line.new_no,
            indentation: indentation(text),
            has_word,
            declares: if has_word { function_name(text) } else { None },
        }
    }
}

/// A line that opens a block around the lines after it, until one is indented no deeper.
struct Open<'h> {
    indentation: usize,
    /// The innermost function it is or is in.
    function: Option<&'h str>,
}

/// The names of the functions `hunk` changes, in the order found, perhaps more than once.
fn names_in(hunk: &Hunk) -> Vec<&str> {
    let mut names = Vec::new();
    for side in [LineKind::Removed, LineKind::Added] {
        let lines: Vec<Shape<'_>> =
            hunk.lines.iter().filter(|line| line.kind != other(side)).map(Shape::of).collect();
        let opens_block = opens_blocks(&lines);
        // Lines with a word in them, each indented deeper than the one before.
        let mut open: Vec<Open<'_>> = Vec::new();
        for (at, line) in lines.iter().enumerate() {
            if line.kind == side {
                if side == LineKind::Removed && opens_block[at] {
                    names.extend(line.declares);
                }
                let starts_run = at == 0 || lines[at - 1].kind != side;
                if starts_run {
                    names.extend(enclosing_function(&open, line.indentation));
                }
            }
            if line.has_word {
                open.truncate(open.partition_point(|outer| outer.indentation < line.indentation));
                let function =
                    line.declares.or_else(|| open.last().and_then(|outer| outer.function));
                open.push(Open { indentation: line.indentation, function });
            }
        }
    }
    names
}

fn other(side: LineKind) -> LineKind {
    match side {
        LineKind::Removed => LineKind::Added,
        LineKind::Added | LineKind::Context => LineKind::Removed,
    }
}

/// For each line, whether the next line with a word in it is indented deeper.
fn opens_blocks(lines: &[Shape<'_>]) -> Vec<bool> {
    let mut opens = vec![false; lines.len()];
    let mut next_indentation = None;
    for (at, line) in lines.iter().enumerate().rev() {
        opens[at] = next_indentation.is_some_and(|next| next > line.indentation);
        if line.has_word {
            next_indentation = Some(line.indentation);
        }
    }
    opens
}

/// The function whose body holds a line indented `depth` deep, among the blocks `open`
/// before it: each line indented less than all below it opens a block around it, and the
/// innermost that names a function wins. Lines with no word in them, such as a lone `{`,
/// open nothing.
fn enclosing_function<'h>(open: &[Open<'h>], depth: usize) -> Option<&'h str> {
    if depth == 0 {
        return None;
    }
    open[..open.partition_point(|outer| outer.indentation < depth)].last()?.function
}

/// The lines of each function declared on the new side of `hunk`, at its first
/// declaration: from it to the line before the next one with a word in it that is indented
/// no deeper, or to the end of the hunk.
fn own_lines_of_declarations(hunk: &Hunk) -> HashMap<&str, RangeInclusive<u32>> {
    let lines: Vec<Shape<'_>> =
        hunk.lines.iter().filter(|line| line.kind != LineKind::Removed).map(Shape::of).collect();
    let mut own_lines = HashMap::new();
    let mut seen = HashSet::new();
    // Declarations not yet closed, each indented deeper than the one before.
    let mut unclosed: Vec<(usize, &str, u32)> = Vec::new();
    for line in lines.iter().filter(|line| line.has_word) {
        while let Some(&(indentation, name, first)) = unclosed.last()
            && indentation >= line.indentation
        {
            unclosed.pop();
            let last = line.new_no.map_or(first, |next| next.saturating_sub(1));
            own_lines.insert(name, first..=last.max(first));
        }
        if let (Some(name), Some(first)) = (line.declares, line.new_no)
            && seen.insert(name)
        {
            unclosed.push((line.indentation, name, first));
        }
    }
    let end = lines.last().and_then(|line| line.new_no);
    for (_, name, first) in unclosed {
        own_lines.insert(name, first..=end.unwrap_or(first).max(first));
    }
    own_lines
}

/// The start of `text` that is read: at most [`MAX_LINE_BYTES`], cut on a character
/// boundary.
fn considered(text: &str) -> &str {
    let mut end = text.len().min(MAX_LINE_BYTES);
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}

/// The function a line declares, if it clearly declares one:
///
/// - a declaring word such as `def`, `fn` or `func`, then the name, as in `def self.pay`,
///   `pub fn pay(`, `function M.pay(` or Go's `func (s *Shop) Pay(`;
/// - or a name followed at once by `(`, after a type or modifier, as in `int pay(` or
///   `public void pay(`.
///
/// Either way nothing before the name may make it a call: a `.`, `=`, `(`, `,`, `->` or
/// `=>`. A line led by a control word such as `if` or `go` declares nothing, nor does one
/// that starts with the name, such as `it('pays', () => {`.
fn function_name(text: &str) -> Option<&str> {
    let words: Vec<(usize, usize)> = words(text).collect();
    let &(first_start, first_end) = words.first()?;
    // A mark has no word characters, so it lies between two words or before the first.
    let mut marked = false;
    let mut read = 0;
    let marked_before: Vec<bool> = words
        .iter()
        .map(|&(start, end)| {
            marked = marked || marks_call(&text[read..start]);
            read = end;
            marked
        })
        .collect();
    for (&(start, end), &marked) in words.iter().zip(&marked_before) {
        if marked {
            break;
        }
        if DECLARING_WORDS.contains(&&text[start..end]) {
            return declared_after(text, end);
        }
    }
    if CONTROL_WORDS.contains(&&text[first_start..first_end]) {
        return None;
    }
    let at = words.iter().skip(1).position(|(_, end)| text[*end..].starts_with('('))? + 1;
    let (start, end) = words[at];
    let name = &text[start..end];
    (!marked_before[at] && is_name(name)).then_some(name)
}

/// The name a declaring word that ends at `end` declares.
fn declared_after(text: &str, end: usize) -> Option<&str> {
    let rest = text[end..].trim_start();
    // A Go method's receiver: the name follows it, and is itself followed by `(`.
    let (rest, needs_parameters) = match rest.strip_prefix('(') {
        Some(receiver) => (receiver[receiver.find(')')? + 1..].trim_start(), true),
        None => (rest, false),
    };
    let dotted_len = rest.find(|c: char| !(is_word_char(c) || c == '.')).unwrap_or(rest.len());
    let name = rest[..dotted_len].rsplit('.').next()?;
    let followed_by_parameters = rest[dotted_len..].starts_with('(');
    (is_name(name) && (followed_by_parameters || !needs_parameters)).then_some(name)
}

fn marks_call(before: &str) -> bool {
    CALL_MARKS.iter().any(|mark| before.contains(mark))
}

fn is_name(word: &str) -> bool {
    is_word(word) && !CONTROL_WORDS.contains(&word) && !DECLARING_WORDS.contains(&word)
}

/// The identifiers in `text`, as the byte range of each.
fn words(text: &str) -> impl Iterator<Item = (usize, usize)> {
    let mut rest = 0;
    std::iter::from_fn(move || {
        loop {
            let start = rest + text[rest..].find(|c: char| c.is_ascii_alphabetic() || c == '_')?;
            let len = text[start..].find(|c: char| !is_word_char(c)).unwrap_or(text.len() - start);
            let preceded_by_digit = text[..start].chars().next_back().is_some_and(is_word_char);
            rest = start + len;
            // A run such as `9abc` is not an identifier.
            if !preceded_by_digit {
                return Some((start, rest));
            }
        }
    })
}

fn is_word_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_'
}

fn is_word(text: &str) -> bool {
    text.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_')
        && text.chars().all(is_word_char)
}

fn has_word(text: &str) -> bool {
    text.chars().any(|c| c.is_ascii_alphabetic() || c == '_')
}

fn indentation(text: &str) -> usize {
    text.len() - text.trim_start_matches([' ', '\t']).len()
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use super::*;

    /// A hunk of `lines`, each led by ` `, `-` or `+` as in a diff, starting at line 1 on
    /// both sides.
    fn hunk(lines: &[&str]) -> Hunk {
        let (mut old_no, mut new_no) = (1, 1);
        let lines: Vec<Line> = lines
            .iter()
            .map(|raw| {
                let (marker, text) = raw.split_at(1);
                let kind = match marker {
                    "-" => LineKind::Removed,
                    "+" => LineKind::Added,
                    _ => LineKind::Context,
                };
                let old = (kind != LineKind::Added).then(|| {
                    old_no += 1;
                    old_no - 1
                });
                let new = (kind != LineKind::Removed).then(|| {
                    new_no += 1;
                    new_no - 1
                });
                Line { kind, old_no: old, new_no: new, text: text.to_owned() }
            })
            .collect();
        Hunk {
            old_start: 1,
            old_len: 0,
            new_start: 1,
            new_len: 0,
            section: "end".to_owned(),
            lines,
        }
    }

    fn names(hunk: &Hunk) -> Vec<&str> {
        changed_functions(std::slice::from_ref(hunk))
            .functions
            .iter()
            .map(|function| function.name)
            .collect()
    }

    #[test]
    fn a_change_in_a_body_names_the_function_around_it_and_its_own_lines() {
        let changed = hunk(&[
            " class Shop",
            "   def pay(amount)",
            "     refund(amount)",
            "   end",
            " ",
            "   def refund(amount)",
            "     if amount > 0",
            "-      amount - 1",
            "+      amount - 2",
            "     end",
            "   end",
            " end",
        ]);

        assert_eq!(
            changed_functions(std::slice::from_ref(&changed)).functions,
            [GuessedFunction { name: "refund", own_lines: Some(6..=9) }]
        );
    }

    #[test]
    fn a_changed_or_removed_function_line_names_that_function() {
        let changed = hunk(&[
            "-def refund(amount)",
            "+def refund(amount, reason)",
            "   amount",
            " end",
            "-",
            "-def self.pay amount",
            "-  amount",
            "-end",
        ]);

        assert_eq!(names(&changed), ["refund", "pay"]);
    }

    #[test]
    fn an_added_function_has_no_callers_to_find() {
        let changed = hunk(&[" class Shop", "+  def fresh(x)", "+    x", "+  end", " end"]);

        assert_eq!(names(&changed), [] as [&str; 0]);
    }

    #[test]
    fn declarations_of_other_languages_and_braces_on_their_own_line_are_read() {
        let go = hunk(&[
            " func (s *Shop) Refund(amount int) int {",
            "-\treturn amount",
            "+\treturn amount - 1",
            " }",
        ]);
        let allman = hunk(&[
            " static int refund(int amount)",
            " {",
            "-    return amount;",
            "+    return amount - 1;",
            " }",
        ]);
        let control = hunk(&[" if (ready) {", "-  go();", "+  stop();", " }"]);

        assert_eq!(names(&go), ["Refund"]);
        assert_eq!(names(&allman), ["refund"]);
        assert_eq!(names(&control), [] as [&str; 0]);
    }

    #[test]
    fn calls_that_open_blocks_are_not_taken_for_declarations() {
        let goroutine = hunk(&[" go func() {", "-\twork(1)", "+\twork(2)", " }()"]);
        let subtest = hunk(&[
            " \tt.Run(\"pays\", func(t *testing.T) {",
            "-\t\tcheck(1)",
            "+\t\tcheck(2)",
            " \t})",
        ]);
        let spec = hunk(&[" it('pays', () => {", "-  expect(1)", "+  expect(2)", " })"]);
        let lambda = hunk(&[" submit(() -> {", "-  work(1);", "+  work(2);", " });"]);
        let bullet = hunk(&[" - pay(amount)", "-   takes the money", "+   takes it"]);

        for changed in [goroutine, subtest, spec, lambda, bullet] {
            assert_eq!(names(&changed), [] as [&str; 0], "{:?}", changed.lines[0].text);
        }
    }

    /// The least time guessing `large` once took, and guessing `small` `repeats` times in a
    /// row, in three tries of each taken in turn.
    fn least_times(large: &Hunk, small: &Hunk, repeats: u32) -> (Duration, Duration) {
        let time = |hunk: &Hunk, runs: u32| {
            let started = Instant::now();
            for _ in 0..runs {
                std::hint::black_box(changed_functions(std::slice::from_ref(hunk)));
            }
            started.elapsed()
        };
        let (mut large_time, mut small_time) = (Duration::MAX, Duration::MAX);
        for _ in 0..3 {
            large_time = large_time.min(time(large, 1));
            small_time = small_time.min(time(small, repeats));
        }
        (large_time, small_time)
    }

    /// `count` declarations of `words` words each, such as `a a a(`, with a changed line in
    /// each.
    fn long_declarations(count: usize, words: usize) -> Hunk {
        let declaration = format!(" {}a(", "a ".repeat(words));
        let raw: Vec<&str> = [declaration.as_str(), "+  work();"].repeat(count);
        hunk(&raw)
    }

    /// A function whose body has `lines` lines, every other one added.
    fn alternating(lines: usize) -> Hunk {
        let mut raw = vec![" def pay(amount)"];
        for i in 0..lines {
            raw.push(if i % 2 == 0 { "+  work()" } else { "   rest()" });
        }
        raw.push(" end");
        hunk(&raw)
    }

    #[test]
    fn long_lines_cost_time_in_proportion_to_their_count_not_their_length() {
        let (large, small) =
            least_times(&long_declarations(4, 16_384), &long_declarations(4, 1_024), 16);

        assert!(
            large < small * 3,
            "lines 16 times as long took {large:?}, 16 short hunks {small:?}"
        );
    }

    #[test]
    fn many_runs_of_changes_cost_time_in_proportion_to_the_hunk() {
        let (large, small) = least_times(&alternating(4_000), &alternating(250), 16);

        assert!(
            large < small * 3,
            "a hunk 16 times as long took {large:?}, 16 short ones {small:?}"
        );
    }

    #[test]
    fn a_declaration_is_read_from_the_start_of_a_line_too_long_to_read_whole() {
        let long = format!(" int pay(int amount) {{ /* {} */", "x".repeat(1_000));
        let changed = hunk(&[&long, "-  return amount;", "+  return amount - 1;", " }"]);

        assert_eq!(names(&changed), ["pay"]);
    }

    #[test]
    fn hunks_past_the_lines_read_are_counted_and_not_read() {
        let hunks = [alternating(2), alternating(MAX_LINES_READ), alternating(2)];

        let guessed = changed_functions(&hunks);

        let names: Vec<&str> = guessed.functions.iter().map(|function| function.name).collect();
        assert_eq!((names, guessed.hunks_not_read), (vec!["pay"], 2));
    }

    #[test]
    fn a_function_named_in_several_hunks_is_given_once_with_its_lines_from_any() {
        let hunks = [
            hunk(&["-def pay(amount)", "-  work()", "-end"]),
            hunk(&[" def pay(amount)", "+  work()", " end"]),
        ];

        let guessed = changed_functions(&hunks);

        assert_eq!(guessed.functions, [GuessedFunction { name: "pay", own_lines: Some(1..=2) }]);
    }

    #[test]
    fn only_programming_languages_are_guessed_at() {
        assert!(guessed_in("lib/shop.rb"));
        assert!(guessed_in("src/Main.JAVA"));
        assert!(!guessed_in("README.md"));
        assert!(!guessed_in("config/app.yaml"));
        assert!(!guessed_in("Cargo.lock"));
        assert!(!guessed_in("Makefile"));
    }
}
