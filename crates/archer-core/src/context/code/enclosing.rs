//! Which functions a hunk changes, in a file the code index did not parse, guessed from the
//! hunk's text alone.
//!
//! Git's own name for a hunk, the text after its second `@@`, is the last function line
//! before the hunk starts. Archer's diffs show whole functions, so each hunk starts at the
//! changed function and that name is the function before it. The hunk's lines are read
//! instead: a function holds the lines indented under it. A wrong guess sends the reviewer
//! to unrelated code, which costs more than a missing caller, so whatever is unclear is
//! left out.

use std::ops::RangeInclusive;
use std::path::Path;

use crate::diff::{Hunk, Line, LineKind};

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
    /// deeper, when the hunk shows its declaration there.
    pub(super) own_lines: Option<RangeInclusive<u32>>,
}

/// Whether changed functions are guessed in the file at `path`, judged by its extension.
pub(super) fn guessed_in(path: &str) -> bool {
    Path::new(path).extension().and_then(|extension| extension.to_str()).is_some_and(|extension| {
        GUESSED_EXTENSIONS.iter().any(|known| known.eq_ignore_ascii_case(extension))
    })
}

/// The functions `hunk` changes, in the order found: for each run of changed lines, the
/// function around it, and each function line the hunk removes. A function the hunk adds
/// has no callers yet, so it is left out.
pub(super) fn changed_functions(hunk: &Hunk) -> Vec<GuessedFunction<'_>> {
    let mut names = Vec::new();
    for side in [LineKind::Removed, LineKind::Added] {
        let lines: Vec<&Line> = hunk.lines.iter().filter(|line| line.kind != other(side)).collect();
        for (at, line) in lines.iter().enumerate() {
            if line.kind != side {
                continue;
            }
            let removed_function = (side == LineKind::Removed && opens_block(&lines, at))
                .then(|| function_name(&line.text))
                .flatten();
            let starts_run = at == 0 || lines[at - 1].kind != side;
            let around = if starts_run { enclosing_function(&lines, at) } else { None };
            for name in [removed_function, around].into_iter().flatten() {
                if !names.contains(&name) {
                    names.push(name);
                }
            }
        }
    }
    let new_side: Vec<&Line> =
        hunk.lines.iter().filter(|line| line.kind != LineKind::Removed).collect();
    names
        .into_iter()
        .map(|name| GuessedFunction { name, own_lines: own_lines(&new_side, name) })
        .collect()
}

fn other(side: LineKind) -> LineKind {
    match side {
        LineKind::Removed => LineKind::Added,
        LineKind::Added | LineKind::Context => LineKind::Removed,
    }
}

/// The lines of the function `name` declared on the new side: its declaration, and every
/// line up to the next one with a word in it that is indented no deeper.
fn own_lines(new_side: &[&Line], name: &str) -> Option<RangeInclusive<u32>> {
    let at = new_side.iter().position(|line| function_name(&line.text) == Some(name))?;
    let depth = indentation(&new_side[at].text);
    let first = new_side[at].new_no?;
    let last = new_side[at + 1..]
        .iter()
        .find(|line| has_word(&line.text) && indentation(&line.text) <= depth)
        .and_then(|next| next.new_no)
        .map_or_else(|| new_side.last().and_then(|line| line.new_no), |next| Some(next - 1))?;
    Some(first..=last.max(first))
}

/// Whether the next line with a word in it is indented deeper than line `at`.
fn opens_block(lines: &[&Line], at: usize) -> bool {
    let depth = indentation(&lines[at].text);
    lines[at + 1..]
        .iter()
        .find(|line| has_word(&line.text))
        .is_some_and(|next| indentation(&next.text) > depth)
}

/// The function whose body holds line `at`: walking up, each line indented less than all
/// below it opens a block around `at`, and the innermost that names a function wins. Lines
/// with no word in them, such as a lone `{`, are passed over.
fn enclosing_function<'a>(lines: &[&'a Line], at: usize) -> Option<&'a str> {
    let mut depth = indentation(&lines[at].text);
    for line in lines[..at].iter().rev() {
        if depth == 0 {
            return None;
        }
        if !has_word(&line.text) || indentation(&line.text) >= depth {
            continue;
        }
        if let Some(name) = function_name(&line.text) {
            return Some(name);
        }
        depth = indentation(&line.text);
    }
    None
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
    for &(start, end) in &words {
        if marks_call(&text[..start]) {
            break;
        }
        if DECLARING_WORDS.contains(&&text[start..end]) {
            return declared_after(text, end);
        }
    }
    if CONTROL_WORDS.contains(&&text[first_start..first_end]) {
        return None;
    }
    let &(start, end) = words.iter().skip(1).find(|(_, end)| text[*end..].starts_with('('))?;
    let name = &text[start..end];
    (!marks_call(&text[..start]) && is_name(name)).then_some(name)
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
        changed_functions(hunk).iter().map(|function| function.name).collect()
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
            changed_functions(&changed),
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
