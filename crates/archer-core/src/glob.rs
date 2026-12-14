//! Patterns in `.gitignore` syntax, matched against repository-relative paths.
//!
//! [`Glob`] is one pattern and [`GlobList`] an ordered list of them, as in a `.gitignore`
//! file. Both follow `gitignore(5)` and git's `wildmatch` byte for byte, with matching
//! always case-sensitive, whatever `core.ignorecase` says. A pattern git would accept and
//! silently never match, such as one with an unclosed `[`, is an error here instead.
//!
//! One documented difference: `**` that is not a whole path component acts as `*`, as
//! `gitignore(5)` says. Git itself lets it cross folders when it is the pattern's first
//! wildcard, so that `a/x**/b` matches `a/xy/z/b` and `/x**/y` matches `xy`, because it
//! matches the literal text before the first wildcard separately.
//!
//! Paths use `/`, have no leading `/`, and name files: a path matches when it, or one of the
//! folders it is in, matches.

use std::fmt;

use crate::escape;

/// A `.gitignore` pattern, matched against repository-relative file paths.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Glob {
    matcher: Matcher,
    folders_only: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Matcher {
    /// A pattern with no `/` before its end, compared with each file and folder name.
    Name(Vec<Token>),
    /// A pattern anchored at the root, compared with a path one folder at a time.
    Path(Vec<Segment>),
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Segment {
    Name(Vec<Token>),
    AnyFolders,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Token {
    Byte(u8),
    AnyByte,
    AnyBytes,
    Class(Class),
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Class {
    negated: bool,
    items: Vec<ClassItem>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum ClassItem {
    Byte(u8),
    Range(u8, u8),
    Named(NamedClass),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum NamedClass {
    Alnum,
    Alpha,
    Blank,
    Cntrl,
    Digit,
    Graph,
    Lower,
    Print,
    Punct,
    Space,
    Upper,
    Xdigit,
}

const CLASS_NAMES: &str =
    "alnum, alpha, blank, cntrl, digit, graph, lower, print, punct, space, upper or xdigit";

/// A pattern that is not a valid glob.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("glob pattern \"{}\" {problem}", escape::for_display(.pattern))]
pub(crate) struct GlobError {
    pattern: String,
    problem: Problem,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Problem {
    Empty,
    Nul,
    UnclosedClass,
    UnknownClassName(String),
    TrailingBackslash,
}

impl fmt::Display for Problem {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Problem::Empty => f.write_str("is empty; write a path or pattern such as \"docs/**\""),
            Problem::Nul => f.write_str("contains a NUL character; remove it"),
            Problem::UnclosedClass => f.write_str(
                "has a \"[\" that is never closed; close it with \"]\", or write \"\\[\" for a \
                 literal \"[\"",
            ),
            Problem::UnknownClassName(name) => write!(
                f,
                "names the unknown character class \"[:{}:]\"; use one of {CLASS_NAMES}",
                escape::for_display(name)
            ),
            Problem::TrailingBackslash => f.write_str(
                "ends with a lone \"\\\"; remove it, or write \"\\\\\" for a literal backslash",
            ),
        }
    }
}

impl Glob {
    /// Parses one pattern. Trailing spaces are dropped unless escaped with `\`, as in a
    /// `.gitignore` file; `!` and `#` have no special meaning here.
    ///
    /// # Errors
    ///
    /// When the pattern is empty, contains NUL, ends with a lone `\`, or has an unclosed `[`
    /// or an unknown `[:class:]`.
    pub(crate) fn new(pattern: &str) -> Result<Glob, GlobError> {
        Self::parse(pattern).map_err(|problem| GlobError { pattern: pattern.to_owned(), problem })
    }

    fn parse(pattern: &str) -> Result<Glob, Problem> {
        if pattern.contains('\0') {
            return Err(Problem::Nul);
        }
        let pattern = without_trailing_spaces(pattern.as_bytes());
        let (body, folders_only) = match pattern.strip_suffix(b"/") {
            Some(body) => (body, true),
            None => (pattern, false),
        };
        let anchored = body.contains(&b'/');
        let body = if anchored { body.strip_prefix(b"/").unwrap_or(body) } else { body };
        if body.is_empty() {
            return Err(Problem::Empty);
        }
        let mut parts = tokenize(body)?;
        let matcher = if anchored {
            Matcher::Path(segments(parts))
        } else {
            Matcher::Name(parts.pop().unwrap_or_default())
        };
        Ok(Glob { matcher, folders_only })
    }

    /// How many characters of the pattern match only themselves: none for `**`, more the
    /// more narrowly it names files.
    #[must_use]
    pub(crate) fn literal_bytes(&self) -> usize {
        let literal = |tokens: &[Token]| {
            tokens.iter().filter(|token| matches!(token, Token::Byte(_))).count()
        };
        match &self.matcher {
            Matcher::Name(tokens) => literal(tokens),
            Matcher::Path(segments) => segments
                .iter()
                .map(|segment| match segment {
                    Segment::Name(tokens) => literal(tokens),
                    Segment::AnyFolders => 0,
                })
                .sum(),
        }
    }

    /// Whether the file at `path`, or a folder it is in, matches.
    #[must_use]
    pub(crate) fn matches(&self, path: &str) -> bool {
        let components = components(path);
        (1..=components.len())
            .any(|depth| self.matches_entry(&components[..depth], depth < components.len()))
    }

    fn matches_entry(&self, components: &[&[u8]], is_folder: bool) -> bool {
        if self.folders_only && !is_folder {
            return false;
        }
        match &self.matcher {
            Matcher::Name(tokens) => {
                components.last().is_some_and(|name| name_matches(tokens, name))
            }
            Matcher::Path(segments) => path_matches(segments, components),
        }
    }
}

/// An ordered list of patterns, as in a `.gitignore` file: `!` before a pattern negates it,
/// and the last pattern that matches decides.
///
/// As in git, a file in a folder that matches cannot be brought back by negating the file.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct GlobList {
    rules: Vec<Rule>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Rule {
    glob: Glob,
    negated: bool,
}

/// A line of a [`GlobList`] that is not a valid pattern.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("line {line}: {source}")]
pub(crate) struct GlobListError {
    line: usize,
    source: GlobError,
}

impl GlobList {
    /// Parses the text of a `.gitignore`-style file. Blank lines and lines starting with `#`
    /// are skipped; `\#` and `\!` start a pattern with a literal `#` or `!`. CRLF line ends
    /// and a UTF-8 byte order mark are accepted.
    ///
    /// # Errors
    ///
    /// When a line is not a valid [`Glob`], naming the first such line.
    pub(crate) fn parse(text: &str) -> Result<GlobList, GlobListError> {
        let text = text.strip_prefix('\u{feff}').unwrap_or(text);
        let mut rules = Vec::new();
        for (index, line) in text.lines().enumerate() {
            if line.starts_with('#') || without_trailing_spaces(line.as_bytes()).is_empty() {
                continue;
            }
            let (pattern, negated) = match line.strip_prefix('!') {
                Some(pattern) => (pattern, true),
                None => (line, false),
            };
            let glob =
                Glob::new(pattern).map_err(|source| GlobListError { line: index + 1, source })?;
            rules.push(Rule { glob, negated });
        }
        Ok(GlobList { rules })
    }

    /// Whether the file at `path` is matched, by the last pattern that matches it or one of
    /// the folders it is in.
    #[must_use]
    pub(crate) fn matches(&self, path: &str) -> bool {
        let components = components(path);
        (1..=components.len()).any(|depth| {
            let entry = &components[..depth];
            let is_folder = depth < components.len();
            self.rules
                .iter()
                .rev()
                .find(|rule| rule.glob.matches_entry(entry, is_folder))
                .is_some_and(|rule| !rule.negated)
        })
    }
}

fn components(path: &str) -> Vec<&[u8]> {
    path.as_bytes().split(|&byte| byte == b'/').collect()
}

/// Git's `trim_trailing_spaces`: only spaces, and not one escaped with `\`.
fn without_trailing_spaces(pattern: &[u8]) -> &[u8] {
    let mut end = 0;
    let mut i = 0;
    while let Some(&byte) = pattern.get(i) {
        i += match byte {
            b' ' => 1,
            b'\\' => {
                end = (i + 2).min(pattern.len());
                2
            }
            _ => {
                end = i + 1;
                1
            }
        };
    }
    &pattern[..end]
}

/// The tokens of `body`, split at every `/`, escaped or not, outside a `[...]` class.
fn tokenize(body: &[u8]) -> Result<Vec<Vec<Token>>, Problem> {
    let mut parts = vec![Vec::new()];
    let mut i = 0;
    while let Some(&byte) = body.get(i) {
        i += 1;
        let token = match byte {
            b'\\' => {
                let Some(&escaped) = body.get(i) else {
                    return Err(Problem::TrailingBackslash);
                };
                i += 1;
                if escaped == b'/' {
                    parts.push(Vec::new());
                    continue;
                }
                Token::Byte(escaped)
            }
            b'/' => {
                parts.push(Vec::new());
                continue;
            }
            b'?' => Token::AnyByte,
            b'*' => Token::AnyBytes,
            b'[' => {
                let (class, next) = parse_class(body, i)?;
                i = next;
                Token::Class(class)
            }
            other => Token::Byte(other),
        };
        if let Some(part) = parts.last_mut() {
            part.push(token);
        }
    }
    Ok(parts)
}

/// Wildmatch's `[...]`, from just after the `[`: `]` first is literal, `!` or `^` negates,
/// `\` escapes, `a-z` is a range and `[:name:]` a named class. Returns the class and the
/// index just after its `]`.
fn parse_class(pattern: &[u8], start: usize) -> Result<(Class, usize), Problem> {
    let mut i = start;
    let negated = matches!(pattern.get(i), Some(b'!' | b'^'));
    if negated {
        i += 1;
    }
    let mut items = Vec::new();
    let mut previous: Option<u8> = None;
    loop {
        let Some(&byte) = pattern.get(i) else {
            return Err(Problem::UnclosedClass);
        };
        previous = match byte {
            b'\\' => {
                i += 1;
                let Some(&escaped) = pattern.get(i) else {
                    return Err(Problem::UnclosedClass);
                };
                items.push(ClassItem::Byte(escaped));
                Some(escaped)
            }
            b'-' => match (previous, pattern.get(i + 1)) {
                (Some(low), Some(&high)) if high != b']' => {
                    i += 1;
                    let high = if high == b'\\' {
                        i += 1;
                        *pattern.get(i).ok_or(Problem::UnclosedClass)?
                    } else {
                        high
                    };
                    items.push(ClassItem::Range(low, high));
                    None
                }
                _ => {
                    items.push(ClassItem::Byte(b'-'));
                    Some(b'-')
                }
            },
            b'[' if pattern.get(i + 1) == Some(&b':') => {
                let name_start = i + 2;
                let close = pattern[name_start..]
                    .iter()
                    .position(|&byte| byte == b']')
                    .map(|offset| name_start + offset)
                    .ok_or(Problem::UnclosedClass)?;
                if close > name_start && pattern[close - 1] == b':' {
                    let name = &pattern[name_start..close - 1];
                    let named = NamedClass::from_name(name).ok_or_else(|| {
                        Problem::UnknownClassName(String::from_utf8_lossy(name).into_owned())
                    })?;
                    items.push(ClassItem::Named(named));
                    i = close;
                    None
                } else {
                    items.push(ClassItem::Byte(b'['));
                    Some(b'[')
                }
            }
            other => {
                items.push(ClassItem::Byte(other));
                Some(other)
            }
        };
        i += 1;
        match pattern.get(i) {
            Some(b']') => return Ok((Class { negated, items }, i + 1)),
            Some(_) => {}
            None => return Err(Problem::UnclosedClass),
        }
    }
}

/// A part made only of two or more `*` is `**`: any number of folders. At the end it must
/// match at least one name, so `abc/**` matches what is inside `abc` but not `abc` itself.
fn segments(parts: Vec<Vec<Token>>) -> Vec<Segment> {
    let last = parts.len().saturating_sub(1);
    let mut segments = Vec::with_capacity(parts.len() + 1);
    for (index, part) in parts.into_iter().enumerate() {
        if part.len() >= 2 && part.iter().all(|token| *token == Token::AnyBytes) {
            if index == last {
                segments.push(Segment::Name(vec![Token::AnyBytes]));
            }
            segments.push(Segment::AnyFolders);
        } else {
            segments.push(Segment::Name(part));
        }
    }
    segments
}

/// Matching with backtracking only to the latest `*`, so time is at most the product of the
/// lengths, never exponential.
fn name_matches(tokens: &[Token], name: &[u8]) -> bool {
    let (mut t, mut n) = (0, 0);
    let mut retry: Option<(usize, usize)> = None;
    while let Some(&byte) = name.get(n) {
        match tokens.get(t) {
            Some(Token::AnyBytes) => {
                retry = Some((t + 1, n));
                t += 1;
            }
            Some(token) if token.matches_byte(byte) => {
                t += 1;
                n += 1;
            }
            _ => match retry {
                Some((after_star, from)) => {
                    retry = Some((after_star, from + 1));
                    t = after_star;
                    n = from + 1;
                }
                None => return false,
            },
        }
    }
    tokens[t..].iter().all(|token| *token == Token::AnyBytes)
}

/// [`name_matches`] one level up: `**` stands for any number of path components.
fn path_matches(segments: &[Segment], components: &[&[u8]]) -> bool {
    let (mut s, mut c) = (0, 0);
    let mut retry: Option<(usize, usize)> = None;
    while let Some(component) = components.get(c) {
        match segments.get(s) {
            Some(Segment::AnyFolders) => {
                retry = Some((s + 1, c));
                s += 1;
            }
            Some(Segment::Name(tokens)) if name_matches(tokens, component) => {
                s += 1;
                c += 1;
            }
            _ => match retry {
                Some((after_folders, from)) => {
                    retry = Some((after_folders, from + 1));
                    s = after_folders;
                    c = from + 1;
                }
                None => return false,
            },
        }
    }
    segments[s..].iter().all(|segment| *segment == Segment::AnyFolders)
}

impl Token {
    fn matches_byte(&self, byte: u8) -> bool {
        match self {
            Token::Byte(expected) => *expected == byte,
            Token::AnyByte => true,
            Token::AnyBytes => false,
            Token::Class(class) => class.matches(byte),
        }
    }
}

impl Class {
    fn matches(&self, byte: u8) -> bool {
        let listed = self.items.iter().any(|item| match *item {
            ClassItem::Byte(expected) => expected == byte,
            ClassItem::Range(low, high) => (low..=high).contains(&byte),
            ClassItem::Named(named) => named.matches(byte),
        });
        listed != self.negated
    }
}

impl NamedClass {
    fn from_name(name: &[u8]) -> Option<NamedClass> {
        Some(match name {
            b"alnum" => NamedClass::Alnum,
            b"alpha" => NamedClass::Alpha,
            b"blank" => NamedClass::Blank,
            b"cntrl" => NamedClass::Cntrl,
            b"digit" => NamedClass::Digit,
            b"graph" => NamedClass::Graph,
            b"lower" => NamedClass::Lower,
            b"print" => NamedClass::Print,
            b"punct" => NamedClass::Punct,
            b"space" => NamedClass::Space,
            b"upper" => NamedClass::Upper,
            b"xdigit" => NamedClass::Xdigit,
            _ => return None,
        })
    }

    /// Git's own ASCII-only character types, in which a space is one of ` \t\n\r`.
    fn matches(self, byte: u8) -> bool {
        match self {
            NamedClass::Alnum => byte.is_ascii_alphanumeric(),
            NamedClass::Alpha => byte.is_ascii_alphabetic(),
            NamedClass::Blank => matches!(byte, b' ' | b'\t'),
            NamedClass::Cntrl => byte.is_ascii_control(),
            NamedClass::Digit => byte.is_ascii_digit(),
            NamedClass::Graph => byte.is_ascii_graphic(),
            NamedClass::Lower => byte.is_ascii_lowercase(),
            NamedClass::Print => matches!(byte, b' '..=b'~'),
            NamedClass::Punct => byte.is_ascii_punctuation(),
            NamedClass::Space => matches!(byte, b' ' | b'\t' | b'\n' | b'\r'),
            NamedClass::Upper => byte.is_ascii_uppercase(),
            NamedClass::Xdigit => byte.is_ascii_hexdigit(),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::Path;
    use std::process::Command;

    use tempfile::TempDir;

    use super::{Glob, GlobList};

    /// `(pattern, file path, matches)`. Every case is also checked against git.
    const CASES: &[(&str, &str, bool)] = &[
        ("*.md", "README.md", true),
        ("*.md", "docs/guide/intro.md", true),
        ("*.md", "docs/guide/intro.mdx", false),
        ("*.MD", "README.md", false),
        ("docs", "docs", true),
        ("docs", "docs/a/b.md", true),
        ("docs", "src/docs/x.rs", true),
        ("docs", "documents/x.md", false),
        ("docs/", "docs/a/b.md", true),
        ("docs/", "docs", false),
        ("docs/", "src/docs/x.rs", true),
        ("?.rs", "a.rs", true),
        ("?.rs", "ab.rs", false),
        ("a?b", "a/b", false),
        ("*", "a/b/c", true),
        ("**", "a/b/c", true),
        ("a**b", "axxb", true),
        ("[abc].rs", "b.rs", true),
        ("[abc].rs", "d.rs", false),
        ("[a-c][x-z].md", "cz.md", true),
        ("[z-a]", "m", false),
        ("[!a]x", "ax", false),
        ("[!a]x", "bx", true),
        ("[^a]x", "bx", true),
        ("[]a]", "]", true),
        ("[a-]", "-", true),
        ("[\\]]", "]", true),
        ("[[:digit:]]*", "9lives", true),
        ("[[:upper:]]*", "readme", false),
        ("[[:alpha]", "h", true),
        ("[[:alpha]", "b", false),
        ("\\*.md", "*.md", true),
        ("\\*.md", "a.md", false),
        ("\\[a]", "[a]", true),
        ("\\#notes", "#notes", true),
        ("\\!important", "!important", true),
        ("foo   ", "foo", true),
        ("foo\\ ", "foo ", true),
        ("foo\\ ", "foo", false),
        ("/README.md", "README.md", true),
        ("/README.md", "docs/README.md", false),
        ("//foo", "foo", false),
        ("doc/frotz", "doc/frotz", true),
        ("doc/frotz", "a/doc/frotz", false),
        ("doc/*.md", "doc/a.md", true),
        ("doc/*.md", "doc/sub/a.md", false),
        ("doc/?", "doc/a", true),
        ("src/*", "src/a/b.rs", true),
        ("docs/*/", "docs/a/b.md", true),
        ("docs/*/", "docs/a.md", false),
        ("x[/y]", "xy", true),
        ("x[/y]", "dir/xy", false),
        ("**/foo", "foo", true),
        ("**/foo", "a/b/foo", true),
        ("**/foo", "a/foo/c.rs", true),
        ("**/foo/bar", "x/foo/bar", true),
        ("**/foo/bar", "foo/x/bar", false),
        ("abc/**", "abc/x/y.rs", true),
        ("abc/**", "abc", false),
        ("/**", "a/b", true),
        ("foo/**/", "foo/a/b", true),
        ("foo/**/", "foo/a", false),
        ("a/**/b", "a/b", true),
        ("a/**/b", "a/x/y/b", true),
        ("a/**/b", "a/xb", false),
        ("a/x**/b", "a/xy/b", true),
        ("a/*/x**/b", "a/b/xy/z/b", false),
        ("payments/**", "payments/refund.py", true),
        ("payments/**", "api/payments/refund.py", false),
        ("crates/**/*.rs", "crates/core/src/lib.rs", true),
        ("crates/**/*.rs", "crates/lib.rs", true),
        ("crates/**/*.rs", "crates/README.md", false),
    ];

    /// `(pattern, file path, matches)` where git disagrees, as the module documentation says.
    const GIT_DIFFERS: &[(&str, &str, bool)] =
        &[("a/x**/b", "a/xy/z/b", false), ("/x**/y", "xy", false)];

    /// `(file lines, file path, matches)`. Every case is also checked against git.
    const LIST_CASES: &[(&str, &str, bool)] = &[
        ("*.log\n!keep.log\n", "keep.log", false),
        ("*.log\n!keep.log\n", "logs/a.log", true),
        ("!keep.log\n*.log\n", "keep.log", true),
        ("build/\n!build/keep.txt\n", "build/keep.txt", true),
        ("docs\n!docs\n", "docs/a.md", false),
        ("docs/**\n!docs/keep.md\n", "docs/keep.md", false),
        ("docs/**\n!docs/keep.md\n", "docs/other.md", true),
        ("/*\n!/foo\n/foo/*\n!/foo/bar\n", "foo/bar/x", false),
        ("/*\n!/foo\n/foo/*\n!/foo/bar\n", "foo/baz", true),
        ("/*\n!/foo\n/foo/*\n!/foo/bar\n", "other", true),
        ("*.rs\n!src/*.rs\n", "src/a.rs", false),
        ("*.rs\n!src/*.rs\n", "lib/a.rs", true),
        ("# a.txt\n\n   \nb.txt\n", "a.txt", false),
        ("# a.txt\n\n   \nb.txt\n", "# a.txt", false),
        ("\\#a\n", "#a", true),
        ("\\!a\n", "!a", true),
        ("a.txt\r\nb.txt\r\n", "a.txt", true),
        ("a.txt   \n", "a.txt", true),
        ("\u{feff}a.txt\n", "a.txt", true),
    ];

    #[test]
    fn glob_matches_every_case_in_the_table() {
        for &(pattern, path, expected) in CASES {
            let glob = Glob::new(pattern).unwrap();
            assert_eq!(glob.matches(path), expected, "pattern {pattern:?} on path {path:?}");
        }
    }

    #[test]
    fn double_star_inside_a_component_acts_as_one_star_unlike_git() {
        for &(pattern, path, expected) in GIT_DIFFERS {
            let glob = Glob::new(pattern).unwrap();
            assert_eq!(glob.matches(path), expected, "pattern {pattern:?} on path {path:?}");
        }
    }

    #[test]
    fn glob_list_matches_every_case_in_the_table() {
        for &(text, path, expected) in LIST_CASES {
            let list = GlobList::parse(text).unwrap();
            assert_eq!(list.matches(path), expected, "list {text:?} on path {path:?}");
        }
    }

    #[test]
    fn git_agrees_with_every_case() {
        let home = TempDir::new().unwrap();
        let repo = TempDir::new().unwrap();
        git(repo.path(), home.path(), &["init", "-q"]);
        let single =
            CASES.iter().map(|&(pattern, path, expected)| (format!("{pattern}\n"), path, expected));
        let lists =
            LIST_CASES.iter().map(|&(text, path, expected)| (text.to_owned(), path, expected));
        for (ignore_file, path, expected) in single.chain(lists) {
            fs::write(repo.path().join(".gitignore"), &ignore_file).unwrap();
            let ignored = git_ignores(repo.path(), home.path(), path);
            assert_eq!(ignored, expected, "git on .gitignore {ignore_file:?} and path {path:?}");
        }
    }

    fn git_command(repo: &Path, home: &Path) -> Command {
        let mut command = Command::new("git");
        command
            .current_dir(repo)
            .env("HOME", home)
            .env("XDG_CONFIG_HOME", home)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .args(["-c", "core.ignorecase=false"]);
        command
    }

    fn git(repo: &Path, home: &Path, args: &[&str]) {
        let status = git_command(repo, home).args(args).status().unwrap();
        assert!(status.success(), "git {args:?} failed");
    }

    fn git_ignores(repo: &Path, home: &Path, path: &str) -> bool {
        let output = git_command(repo, home)
            .args(["check-ignore", "--no-index", "-q", "--", path])
            .output()
            .unwrap();
        match output.status.code() {
            Some(0) => true,
            Some(1) => false,
            _ => panic!("git check-ignore failed: {}", String::from_utf8_lossy(&output.stderr)),
        }
    }

    #[test]
    fn a_pathological_pattern_finishes_fast() {
        let name = "a".repeat(10_000);
        assert!(!Glob::new("a*a*a*a*a*b").unwrap().matches(&name));
        let deep = vec!["a"; 300].join("/");
        assert!(!Glob::new("**/a/**/a/**/a/**/a/**/b").unwrap().matches(&deep));
    }

    #[test]
    fn an_empty_pattern_is_an_error() {
        for pattern in ["", "   ", "/", "//"] {
            let error = Glob::new(pattern).unwrap_err();
            assert!(error.to_string().contains("is empty"), "{pattern:?}: {error}");
        }
    }

    #[test]
    fn an_unclosed_class_is_an_error() {
        for pattern in ["[abc", "a[!", "[]", "[a\\", "[[:alpha:"] {
            let error = Glob::new(pattern).unwrap_err();
            assert!(error.to_string().contains("never closed"), "{pattern:?}: {error}");
        }
    }

    #[test]
    fn a_nul_is_an_error() {
        let error = Glob::new("a\0b").unwrap_err();
        assert_eq!(
            error.to_string(),
            "glob pattern \"a\\u{0000}b\" contains a NUL character; remove it"
        );
    }

    #[test]
    fn a_trailing_backslash_is_an_error() {
        let error = Glob::new("foo\\").unwrap_err();
        assert!(error.to_string().contains("lone \"\\\""), "{error}");
    }

    #[test]
    fn an_unknown_class_name_is_an_error() {
        let error = Glob::new("[[:vowel:]]").unwrap_err();
        assert!(error.to_string().contains("\"[:vowel:]\""), "{error}");
    }

    #[test]
    fn an_error_escapes_the_pattern() {
        let error = Glob::new("\u{1b}[31m[").unwrap_err();
        assert!(error.to_string().starts_with("glob pattern \"\\u{001B}[31m[\" "), "{error}");
    }

    #[test]
    fn a_glob_list_error_names_the_line() {
        let error = GlobList::parse("ok\n# fine\n[bad\n").unwrap_err();
        assert!(error.to_string().starts_with("line 3: glob pattern \"[bad\""), "{error}");
    }

    #[test]
    fn a_lone_negation_is_an_empty_pattern() {
        let error = GlobList::parse("!\n").unwrap_err();
        assert!(error.to_string().contains("is empty"), "{error}");
    }
}
