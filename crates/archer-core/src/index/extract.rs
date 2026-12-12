//! What one file defines, references and imports: a pure function of its bytes and language.

use std::collections::hash_map::Entry;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::ops::ControlFlow;
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use tree_sitter::{
    Node, ParseOptions, ParseState, Parser, Query, QueryCapture, QueryCursor, QueryCursorOptions,
    QueryCursorState, QueryPredicateArg, StreamingIterator, Tree,
};

use super::language::{Grammar, Language};
use super::{Definition, DefinitionKind, Import, IndexError, Reference, ReferenceKind};

/// Larger files are recorded as too large without being parsed.
pub(crate) const MAX_FILE_BYTES: u64 = 1 << 20;

/// How long parsing and querying one file may take.
pub(crate) const TIME_LIMIT: Duration = Duration::from_secs(1);

pub(crate) const MAX_NAME_BYTES: usize = 256;
const MAX_SIGNATURE_BYTES: usize = 512;

/// What indexing one file found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Extraction {
    Indexed(Symbols),
    TooLarge,
    /// The time limit passed. That depends on the machine's load as well as the file, so a
    /// file is given a second try before it is recorded as too slow.
    TimedOut,
}

/// The rows one file contributes to the index, each sorted by line.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Symbols {
    pub(crate) definitions: Vec<Definition>,
    pub(crate) references: Vec<Reference>,
    pub(crate) imports: Vec<Import>,
}

impl Symbols {
    pub(crate) fn rows(&self) -> usize {
        self.definitions.len() + self.references.len() + self.imports.len()
    }
}

/// When the work on one file, or one update, must stop.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Deadline {
    started: Instant,
    limit: Duration,
}

impl Deadline {
    pub(super) fn after(limit: Duration) -> Deadline {
        Deadline { started: Instant::now(), limit }
    }

    pub(super) fn passed(self) -> bool {
        self.started.elapsed() > self.limit
    }

    /// `Err` once the deadline has passed, for loops over untrusted input to stop with `?`.
    pub(crate) fn check(self) -> Result<(), TimedOut> {
        if self.passed() { Err(TimedOut) } else { Ok(()) }
    }

    fn progress(self) -> ControlFlow<()> {
        if self.passed() { ControlFlow::Break(()) } else { ControlFlow::Continue(()) }
    }
}

/// The deadline passed before the work was done.
#[derive(Debug)]
pub(crate) struct TimedOut;

#[derive(Debug, Clone, Copy)]
enum Role {
    Name,
    Definition(DefinitionKind),
    NotDefinition,
    Span,
    Body,
    Reference(ReferenceKind),
    Import,
    Unused,
}

/// A language's queries, compiled once and shared by every thread that parses it.
pub(crate) struct Rules {
    grammar: &'static Grammar,
    language: tree_sitter::Language,
    query: Query,
    /// Indexed by capture index.
    roles: Vec<Role>,
    /// Indexed by pattern index.
    adjacencies: Vec<Vec<Adjacent>>,
}

impl Rules {
    /// The rules for `language`, compiled the first time they are asked for.
    pub(crate) fn of(language: Language) -> Result<&'static Rules, IndexError> {
        static GO: OnceLock<Result<Rules, String>> = OnceLock::new();
        static PYTHON: OnceLock<Result<Rules, String>> = OnceLock::new();
        static RUST: OnceLock<Result<Rules, String>> = OnceLock::new();
        static JAVASCRIPT: OnceLock<Result<Rules, String>> = OnceLock::new();
        static TYPESCRIPT: OnceLock<Result<Rules, String>> = OnceLock::new();
        static TSX: OnceLock<Result<Rules, String>> = OnceLock::new();
        let compiled = match language {
            Language::Go => &GO,
            Language::Python => &PYTHON,
            Language::Rust => &RUST,
            Language::JavaScript => &JAVASCRIPT,
            Language::TypeScript => &TYPESCRIPT,
            Language::Tsx => &TSX,
        };
        compiled.get_or_init(|| Rules::compile(language.grammar())).as_ref().map_err(|detail| {
            IndexError::Grammar { language: language.as_str(), detail: detail.clone() }
        })
    }

    fn compile(grammar: &'static Grammar) -> Result<Rules, String> {
        let tree_sitter = (grammar.tree_sitter)();
        let query =
            Query::new(&tree_sitter, &grammar.queries.join("\n")).map_err(|e| e.to_string())?;
        let roles = query.capture_names().iter().map(|name| role(grammar, name)).collect();
        let adjacencies = (0..query.pattern_count())
            .map(|pattern| Adjacent::parse_all(&query, pattern))
            .collect::<Result<_, _>>()?;
        Ok(Rules { grammar, language: tree_sitter, query, roles, adjacencies })
    }

    fn adjacencies_hold(
        &self,
        pattern: usize,
        captures: &[QueryCapture<'_>],
        source: &[u8],
    ) -> bool {
        self.adjacencies
            .get(pattern)
            .is_none_or(|adjacencies| adjacencies.iter().all(|a| a.holds(captures, source)))
    }
}

/// `(#adjacent? @first @second)`: only whitespace separates the two captured nodes. A `.`
/// anchor after a named node skips anonymous ones, such as the `,` in a macro's tokens, so
/// it cannot say on its own that a token directly follows a name.
#[derive(Debug, Clone, Copy)]
struct Adjacent {
    first: u32,
    second: u32,
}

impl Adjacent {
    const OPERATOR: &str = "adjacent?";

    fn parse_all(query: &Query, pattern: usize) -> Result<Vec<Adjacent>, String> {
        query
            .general_predicates(pattern)
            .iter()
            .filter(|predicate| &*predicate.operator == Adjacent::OPERATOR)
            .map(|predicate| match *predicate.args {
                [QueryPredicateArg::Capture(first), QueryPredicateArg::Capture(second)] => {
                    Ok(Adjacent { first, second })
                }
                _ => {
                    Err(format!("#{} takes two captures, in pattern {pattern}", Adjacent::OPERATOR))
                }
            })
            .collect()
    }

    fn holds(self, captures: &[QueryCapture<'_>], source: &[u8]) -> bool {
        let node = |index| captures.iter().find(|capture| capture.index == index);
        let (Some(first), Some(second)) = (node(self.first), node(self.second)) else {
            return false;
        };
        source
            .get(first.node.end_byte()..second.node.start_byte())
            .is_some_and(|between| between.iter().all(u8::is_ascii_whitespace))
    }
}

fn role(grammar: &Grammar, capture: &str) -> Role {
    match capture {
        "name" => Role::Name,
        "import" => Role::Import,
        "not_a_definition" => Role::NotDefinition,
        "span" => Role::Span,
        "body" => Role::Body,
        _ => kind_of(grammar.definitions, capture)
            .map(Role::Definition)
            .or_else(|| kind_of(grammar.references, capture).map(Role::Reference))
            .unwrap_or(Role::Unused),
    }
}

fn kind_of<K: Copy>(table: &[(&str, K)], capture: &str) -> Option<K> {
    table.iter().find(|(name, _)| *name == capture).map(|(_, kind)| *kind)
}

/// A parser and query cursor, reused across files by one thread.
pub(crate) struct Extractor {
    parser: Parser,
    cursor: QueryCursor,
    language: Option<Language>,
}

enum Tagged<'tree> {
    /// `None` when a correction says the node is not a definition.
    Definition(Option<DefinitionKind>, Node<'tree>),
    Reference(ReferenceKind),
}

struct Candidate<'tree> {
    pattern: usize,
    kind: Option<DefinitionKind>,
    name: Node<'tree>,
    node: Node<'tree>,
    span: Option<Node<'tree>>,
    body: Option<Node<'tree>>,
}

impl Extractor {
    pub(crate) fn new() -> Extractor {
        Extractor { parser: Parser::new(), cursor: QueryCursor::new(), language: None }
    }

    /// Indexes `source`, giving up once `time_limit` has passed. A file with syntax errors
    /// is still indexed, from whatever the query finds in it.
    pub(crate) fn extract(
        &mut self,
        language: Language,
        source: &[u8],
        time_limit: Duration,
    ) -> Result<Extraction, IndexError> {
        if u64::try_from(source.len()).map_or(true, |len| len > MAX_FILE_BYTES) {
            return Ok(Extraction::TooLarge);
        }
        let rules = Rules::of(language)?;
        self.use_language(language, rules)?;
        let deadline = Deadline::after(time_limit);
        let Some(tree) = self.parse(source, deadline) else { return Ok(Extraction::TimedOut) };
        match self.query(rules, &tree, source, deadline) {
            Ok(symbols) => Ok(Extraction::Indexed(symbols)),
            Err(TimedOut) => Ok(Extraction::TimedOut),
        }
    }

    fn use_language(&mut self, language: Language, rules: &Rules) -> Result<(), IndexError> {
        if self.language != Some(language) {
            self.parser.set_language(&rules.language).map_err(|error| IndexError::Grammar {
                language: language.as_str(),
                detail: error.to_string(),
            })?;
            self.language = Some(language);
        }
        Ok(())
    }

    fn parse(&mut self, source: &[u8], deadline: Deadline) -> Option<Tree> {
        let mut progress = |_: &ParseState| deadline.progress();
        let tree = self.parser.parse_with_options(
            &mut |offset, _| source.get(offset..).unwrap_or_default(),
            None,
            Some(ParseOptions::new().progress_callback(&mut progress)),
        );
        if tree.is_none() {
            // A cancelled parse would otherwise resume, on the next file's bytes.
            self.parser.reset();
        }
        tree
    }

    fn query(
        &mut self,
        rules: &Rules,
        tree: &Tree,
        source: &[u8],
        deadline: Deadline,
    ) -> Result<Symbols, TimedOut> {
        let mut progress = |_: &QueryCursorState| deadline.progress();
        let options = QueryCursorOptions::new().progress_callback(&mut progress);
        let mut matches =
            self.cursor.matches_with_options(&rules.query, tree.root_node(), source, options);

        let mut candidates: HashMap<usize, Candidate<'_>> = HashMap::new();
        let mut references = Vec::new();
        let mut imports = Vec::new();
        while let Some(found) = matches.next() {
            if !rules.adjacencies_hold(found.pattern_index, found.captures, source) {
                continue;
            }
            let mut name = None;
            let mut tagged = None;
            let mut span = None;
            let mut body = None;
            for capture in found.captures {
                match rules.roles.get(capture.index as usize) {
                    Some(Role::Name) => name = Some(capture.node),
                    Some(Role::Definition(kind)) => {
                        tagged = Some(Tagged::Definition(Some(*kind), capture.node));
                    }
                    Some(Role::NotDefinition) => {
                        tagged = Some(Tagged::Definition(None, capture.node));
                    }
                    Some(Role::Span) => span = Some(capture.node),
                    Some(Role::Body) => body = Some(capture.node),
                    Some(Role::Reference(kind)) => tagged = Some(Tagged::Reference(*kind)),
                    Some(Role::Import) => {
                        (rules.grammar.imports)(capture.node, source, deadline, &mut imports)?;
                    }
                    Some(Role::Unused) | None => {}
                }
            }
            match (name, tagged) {
                (Some(name), Some(Tagged::Definition(kind, node))) => {
                    let candidate =
                        Candidate { pattern: found.pattern_index, kind, name, node, span, body };
                    match candidates.entry(node.id()) {
                        Entry::Occupied(mut kept) => {
                            if candidate.pattern < kept.get().pattern {
                                kept.insert(candidate);
                            }
                        }
                        Entry::Vacant(slot) => {
                            slot.insert(candidate);
                        }
                    }
                }
                (Some(name), Some(Tagged::Reference(kind))) => references.push((name, kind)),
                _ => {}
            }
        }
        drop(matches);
        // The query stops early, without saying so, when its progress callback cancels it.
        deadline.check()?;

        let kept: Vec<(DefinitionKind, Candidate<'_>)> = candidates
            .into_values()
            .filter_map(|candidate| candidate.kind.map(|kind| (kind, candidate)))
            .collect();
        let definition_names: HashSet<usize> =
            kept.iter().map(|(_, candidate)| candidate.name.id()).collect();
        let mut definitions = Vec::with_capacity(kept.len());
        for (kind, candidate) in kept {
            deadline.check()?;
            let span = candidate.span.unwrap_or(candidate.node);
            definitions.push(Definition {
                name: node_text(candidate.name, source, Spaces::Keep, MAX_NAME_BYTES),
                kind,
                lines: first_line(span)..=last_line(span),
                signature: signature(&candidate, rules.grammar.body_field, source),
            });
        }
        definitions.sort_by(Definition::reading_order);
        imports.sort_by(|a, b| (a.line, &a.module).cmp(&(b.line, &b.module)));
        imports.dedup();

        Ok(Symbols {
            definitions,
            references: deduplicated(references, &definition_names, source, deadline)?,
            imports,
        })
    }
}

/// One reference per name and line, preferring a call to a type to anything else. A
/// definition's own name is not a reference.
fn deduplicated(
    references: Vec<(Node<'_>, ReferenceKind)>,
    definition_names: &HashSet<usize>,
    source: &[u8],
    deadline: Deadline,
) -> Result<Vec<Reference>, TimedOut> {
    let mut kept: BTreeMap<(u32, String), ReferenceKind> = BTreeMap::new();
    for (node, kind) in references {
        deadline.check()?;
        if definition_names.contains(&node.id()) {
            continue;
        }
        let key = (first_line(node), node_text(node, source, Spaces::Keep, MAX_NAME_BYTES));
        kept.entry(key).and_modify(|kept| *kept = (*kept).min(kind)).or_insert(kind);
    }
    Ok(kept.into_iter().map(|((line, name), kind)| Reference { line, name, kind }).collect())
}

/// Adds an import found at `node`.
pub(crate) fn push_import(imports: &mut Vec<Import>, node: Node<'_>, module: &str) {
    imports.push(Import { module: capped(module, MAX_NAME_BYTES), line: first_line(node) });
}

/// The node's text without whitespace, for paths written across lines, cut to the length
/// of a name.
pub(crate) fn compact_text(node: Node<'_>, source: &[u8]) -> String {
    node_text(node, source, Spaces::Remove, MAX_NAME_BYTES)
}

/// `text`, cut to at most `max_bytes` on a character boundary.
pub(crate) fn capped(text: &str, max_bytes: usize) -> String {
    let mut end = text.len().min(max_bytes);
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    text.get(..end).unwrap_or_default().to_owned()
}

/// From the start of the definition to its body, or the whole definition when it has no
/// body, on one line.
fn signature(candidate: &Candidate<'_>, body_field: &str, source: &[u8]) -> String {
    let node = candidate.node;
    let end = match candidate.body {
        Some(body) => end_before(node, body),
        None => declaration_end(node, body_field),
    };
    let declaration = source.get(node.start_byte()..end).unwrap_or_default();
    decoded(declaration, Spaces::Collapse, MAX_SIGNATURE_BYTES)
}

/// Where the declaration ends when its body is `body`, a node inside it: at its last token
/// before `body`, so a comment between the two is left out. Only the path from `node` down
/// to `body` is walked, because asking a node for its parent costs its depth.
fn end_before(node: Node<'_>, body: Node<'_>) -> usize {
    let mut cursor = node.walk();
    let mut end = node.start_byte();
    let mut more = cursor.goto_first_child();
    while more {
        let child = cursor.node();
        if child.id() == body.id() {
            return end;
        }
        if child.start_byte() <= body.start_byte() && body.end_byte() <= child.end_byte() {
            more = cursor.goto_first_child();
            continue;
        }
        if !child.is_extra() {
            end = child.end_byte();
        }
        more = cursor.goto_next_sibling();
    }
    body.start_byte()
}

/// Where the declaration ends: at its last token before the body, so a comment between the
/// two is left out, or at the end of the node when it has no body.
fn declaration_end(node: Node<'_>, body_field: &str) -> usize {
    let mut cursor = node.walk();
    if !cursor.goto_first_child() {
        return node.end_byte();
    }
    let mut end = node.start_byte();
    loop {
        if cursor.field_name() == Some(body_field) {
            return end;
        }
        let child = cursor.node();
        if !child.is_extra() {
            end = child.end_byte();
        }
        if !cursor.goto_next_sibling() {
            return node.end_byte();
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Spaces {
    Keep,
    /// Each run becomes one space, and none is kept at either end.
    Collapse,
    Remove,
}

fn node_text(node: Node<'_>, source: &[u8], spaces: Spaces, max_bytes: usize) -> String {
    decoded(source.get(node.byte_range()).unwrap_or_default(), spaces, max_bytes)
}

/// `bytes` as text, invalid UTF-8 replaced, cut to at most `max_bytes` on a character
/// boundary. It reads only as far as it needs, a window at a time, because a definition's
/// text can be most of a file, and a file can hold thousands of nested definitions.
fn decoded(bytes: &[u8], spaces: Spaces, max_bytes: usize) -> String {
    const WINDOW: usize = 256;
    let mut text = Decoded { text: String::new(), gap: false, spaces, max_bytes };
    let mut rest = bytes;
    while !rest.is_empty() {
        let window = rest.get(..WINDOW).unwrap_or(rest);
        let (valid, consumed, invalid) = match std::str::from_utf8(window) {
            Ok(valid) => (valid, window.len(), false),
            Err(error) => {
                let valid =
                    std::str::from_utf8(window.get(..error.valid_up_to()).unwrap_or_default())
                        .unwrap_or_default();
                match error.error_len() {
                    Some(len) => (valid, valid.len() + len, true),
                    // A character cut by the window: the next window starts with it.
                    None if window.len() < rest.len() => (valid, valid.len(), false),
                    None => (valid, rest.len(), true),
                }
            }
        };
        let replacement = invalid.then_some(char::REPLACEMENT_CHARACTER);
        for c in valid.chars().chain(replacement) {
            if text.push(c).is_break() {
                return text.text;
            }
        }
        rest = rest.get(consumed..).unwrap_or_default();
    }
    text.text
}

struct Decoded {
    text: String,
    gap: bool,
    spaces: Spaces,
    max_bytes: usize,
}

impl Decoded {
    /// Breaks once the text is full.
    fn push(&mut self, c: char) -> ControlFlow<()> {
        if c.is_whitespace() && self.spaces != Spaces::Keep {
            self.gap = self.spaces == Spaces::Collapse && !self.text.is_empty();
            return ControlFlow::Continue(());
        }
        let separator = usize::from(self.gap);
        if self.text.len() + separator + c.len_utf8() > self.max_bytes {
            return ControlFlow::Break(());
        }
        if self.gap {
            self.text.push(' ');
            self.gap = false;
        }
        self.text.push(c);
        if self.text.len() == self.max_bytes {
            ControlFlow::Break(())
        } else {
            ControlFlow::Continue(())
        }
    }
}

fn first_line(node: Node<'_>) -> u32 {
    line_number(node.start_position().row)
}

/// The line of the node's last character: a node that ends at the start of a line ends on
/// the line before.
fn last_line(node: Node<'_>) -> u32 {
    let (start, end) = (node.start_position(), node.end_position());
    if end.column == 0 && end.row > start.row {
        line_number(end.row - 1)
    } else {
        line_number(end.row)
    }
}

fn line_number(row: usize) -> u32 {
    u32::try_from(row).map_or(u32::MAX, |row| row.saturating_add(1))
}

/// The least time extracting `large` once took, and extracting `small` `repeats` times in a
/// row, in three tries of each taken in turn, with no time limit to stop them. Taken in turn
/// and each about as long, the two meet the same load, so a busy machine slows both alike.
#[cfg(test)]
pub(super) fn least_times(
    language: Language,
    large: &str,
    small: &str,
    repeats: u32,
) -> (Duration, Duration) {
    let mut extractor = Extractor::new();
    let mut time = |source: &str, runs: u32| {
        let started = Instant::now();
        for _ in 0..runs {
            extractor
                .extract(language, source.as_bytes(), Duration::from_secs(600))
                .expect("extract");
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

#[cfg(test)]
mod tests {
    use std::fmt::Write as _;

    use super::*;

    const RUST: Language = Language::Rust;
    /// Longer than any test needs, so a loaded machine cannot time a file out.
    const LONG_ENOUGH: Duration = Duration::from_secs(600);

    fn definitions(extraction: Extraction) -> Vec<Definition> {
        match extraction {
            Extraction::Indexed(symbols) => symbols.definitions,
            other => panic!("expected the file to be indexed, got {other:?}"),
        }
    }

    #[test]
    fn a_file_over_1_mib_is_too_large_and_a_file_of_1_mib_is_not() {
        let at_limit = format!("//{}", "x".repeat(1024 * 1024 - 2));
        let over_limit = format!("{at_limit}x");
        let mut extractor = Extractor::new();

        let large = extractor.extract(RUST, over_limit.as_bytes(), LONG_ENOUGH).expect("extract");
        let fits = extractor.extract(RUST, at_limit.as_bytes(), LONG_ENOUGH).expect("extract");

        assert_eq!(large, Extraction::TooLarge);
        assert_eq!(fits, Extraction::Indexed(Symbols::default()));
    }

    #[test]
    fn a_file_past_the_time_limit_times_out_and_the_next_file_parses_from_scratch() {
        let slow = "fn f() { g(); }\n".repeat(20_000);
        let mut extractor = Extractor::new();

        let cancelled = extractor.extract(RUST, slow.as_bytes(), Duration::ZERO).expect("extract");
        let next = extractor.extract(RUST, b"fn next() {}\n", LONG_ENOUGH).expect("extract");

        assert_eq!(cancelled, Extraction::TimedOut);
        assert_eq!(
            definitions(next),
            [Definition {
                name: "next".to_owned(),
                kind: DefinitionKind::Function,
                lines: 1..=1,
                signature: "fn next()".to_owned(),
            }]
        );
    }

    #[test]
    fn a_long_name_is_cut_to_256_bytes_on_a_character_boundary() {
        let name = format!("a{}", "é".repeat(200));
        let source = format!("fn {name}() {{}}\n");

        let found = definitions(
            Extractor::new().extract(RUST, source.as_bytes(), LONG_ENOUGH).expect("extract"),
        );

        let expected = format!("a{}", "é".repeat(127));
        assert_eq!(expected.len(), 255);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].name, expected);
    }

    #[test]
    fn a_long_signature_is_cut_to_512_bytes() {
        let parameters: Vec<_> = (0..100).map(|i| format!("p{i}: u32")).collect();
        let source = format!("fn long({}) {{}}\n", parameters.join(", "));

        let found = definitions(
            Extractor::new().extract(RUST, source.as_bytes(), LONG_ENOUGH).expect("extract"),
        );

        assert_eq!(found.len(), 1);
        assert_eq!(found[0].signature.len(), 512);
        assert!(source.starts_with(&found[0].signature));
    }

    #[test]
    fn a_comment_between_a_signature_and_its_body_is_left_out_of_the_signature() {
        let source =
            "fn f() -> u32 // one\n/* two */ { 1 }\nmacro_rules! m { () => {} } // after\n";

        let found = definitions(
            Extractor::new().extract(RUST, source.as_bytes(), LONG_ENOUGH).expect("extract"),
        );

        assert_eq!(
            found,
            [
                Definition {
                    name: "f".to_owned(),
                    kind: DefinitionKind::Function,
                    lines: 1..=2,
                    signature: "fn f() -> u32".to_owned(),
                },
                Definition {
                    name: "m".to_owned(),
                    kind: DefinitionKind::Macro,
                    lines: 3..=3,
                    signature: "macro_rules! m { () => {} }".to_owned(),
                },
            ]
        );
    }

    #[test]
    fn bytes_that_are_not_utf8_do_not_stop_a_file_being_indexed() {
        let source = b"// caf\xe9\nfn ok() {}\n";

        let found =
            definitions(Extractor::new().extract(RUST, source, LONG_ENOUGH).expect("extract"));

        assert_eq!(
            found,
            [Definition {
                name: "ok".to_owned(),
                kind: DefinitionKind::Function,
                lines: 2..=2,
                signature: "fn ok()".to_owned(),
            }]
        );
    }

    #[test]
    fn decoding_keeps_characters_that_a_window_cuts_in_two() {
        let text = format!("a{}", "é".repeat(300));

        let kept = decoded(text.as_bytes(), Spaces::Keep, 10_000);

        assert_eq!(kept, text);
    }

    #[test]
    fn decoding_replaces_invalid_bytes_anywhere_including_a_cut_character_at_the_end() {
        let mut bytes = b"ab\xffcd".to_vec();
        bytes.extend(std::iter::repeat_n(b'x', 300));
        bytes.extend_from_slice(b"\xc3");

        let kept = decoded(&bytes, Spaces::Keep, 10_000);

        assert_eq!(kept, format!("ab\u{FFFD}cd{}\u{FFFD}", "x".repeat(300)));
    }

    #[test]
    fn decoding_collapses_or_removes_whitespace_across_windows_and_trims_the_ends() {
        let bytes = format!("  a{}b \n\t c  ", " ".repeat(1000));

        let collapsed = decoded(bytes.as_bytes(), Spaces::Collapse, 10_000);
        let removed = decoded(bytes.as_bytes(), Spaces::Remove, 10_000);

        assert_eq!(collapsed, "a b c");
        assert_eq!(removed, "abc");
    }

    /// `const A0: () = { const A1: () = { … }; };`, nested `depth` deep on one line: each
    /// definition's text holds all those inside it.
    fn nested_constants(depth: usize) -> String {
        let mut source = String::new();
        for i in 0..depth {
            write!(source, "const A{i}: () = {{ ").expect("writing to a String succeeds");
        }
        source.push_str(&" };".repeat(depth));
        source.push('\n');
        source
    }

    #[test]
    fn nested_definitions_on_one_line_cost_time_in_proportion_to_the_file() {
        let source = nested_constants(20_000);

        let extraction = Extractor::new().extract(RUST, source.as_bytes(), LONG_ENOUGH);
        let (large, small) = least_times(RUST, &source, &nested_constants(2_500), 8);

        let definitions = definitions(extraction.expect("extract"));
        assert_eq!(definitions.len(), 20_000);
        let outermost = &definitions[0].signature;
        assert!(outermost.starts_with("const A0: () = { const A1: () = {"), "{outermost}");
        assert!((500..=512).contains(&outermost.len()), "{}", outermost.len());
        assert!(
            large < small * 3,
            "one file 8 times as deep took {large:?}, 8 shallow ones {small:?}"
        );
    }

    #[test]
    fn a_file_of_deeply_nested_definitions_stops_soon_after_the_time_limit() {
        let source = nested_constants(40_000);
        assert!(source.len() < 1024 * 1024);
        let limit = Duration::from_secs(1);
        let started = Instant::now();

        let extraction = Extractor::new().extract(RUST, source.as_bytes(), limit);

        let elapsed = started.elapsed();
        assert_eq!(extraction.expect("extract"), Extraction::TimedOut);
        assert!(elapsed < limit + Duration::from_secs(10), "took {elapsed:?}");
    }
}
