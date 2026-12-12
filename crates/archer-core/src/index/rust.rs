//! How the code index reads Rust.

use std::rc::Rc;

use tree_sitter::Node;

use super::extract::{Deadline, MAX_NAME_BYTES, TimedOut, capped, compact_text, push_import};
use super::language::Grammar;
use super::{DefinitionKind, Import, ReferenceKind};

pub(crate) static GRAMMAR: Grammar = Grammar {
    name: "rust",
    indexer_version: 3,
    extensions: &["rs"],
    tree_sitter: || tree_sitter_rust::LANGUAGE.into(),
    queries: &[CORRECTIONS, tree_sitter_rust::TAGS_QUERY, ADDITIONS, MACRO_CALLS, IMPORTS],
    definitions: &[
        ("definition.function", DefinitionKind::Function),
        ("definition.method", DefinitionKind::Method),
        ("definition.class", DefinitionKind::Class),
        ("definition.interface", DefinitionKind::Interface),
        ("definition.type", DefinitionKind::Type),
        ("definition.module", DefinitionKind::Module),
        ("definition.constant", DefinitionKind::Constant),
        ("definition.macro", DefinitionKind::Macro),
    ],
    references: &[
        ("reference.call", ReferenceKind::Call),
        ("reference.implementation", ReferenceKind::Type),
        ("reference.type", ReferenceKind::Type),
    ],
    body_field: "body",
    imports,
};

/// Patterns that take precedence over the published tags query, which calls a function in
/// an inline module a method, and a type alias a class.
const CORRECTIONS: &str = r"
(mod_item
    body: (declaration_list
        (function_item
            name: (identifier) @name) @definition.function))

(type_item
    name: (type_identifier) @name) @definition.type
";

/// What the published tags query leaves out.
const ADDITIONS: &str = r#"
(trait_item
    body: (declaration_list
        (function_signature_item
            name: (identifier) @name) @definition.method))

(trait_item
    body: (declaration_list
        (associated_type
            name: (type_identifier) @name) @definition.type))

(foreign_mod_item
    body: (declaration_list
        (function_signature_item
            name: (identifier) @name) @definition.function))

(const_item
    name: (identifier) @name) @definition.constant

(static_item
    name: (identifier) @name) @definition.constant

(call_expression
    function: (scoped_identifier
        name: (identifier) @name)) @reference.call

(call_expression
    function: (generic_function
        function: [
            (identifier) @name
            (scoped_identifier
                name: (identifier) @name)
            (field_expression
                field: (field_identifier) @name)
        ])) @reference.call

(macro_invocation
    macro: (scoped_identifier
        name: (identifier) @name)) @reference.call

((type_identifier) @name @reference.type
    (#not-eq? @name "_"))
"#;

/// A macro's arguments are a token tree, which the patterns above do not look into. In a
/// macro call's tokens, a name directly followed by `(` or `!` is a call, unless it is the
/// name of a function being defined, a `$` fragment, or inside an attribute. Each pattern
/// starts at a macro call, so the templates in a `macro_rules!` body are never read, and
/// there is one pattern per depth, down to four nested token trees, which holds nearly
/// every assertion. Patterns cannot recurse, and a false call is worse than a missed one.
const MACRO_CALLS: &str = r##"
(macro_invocation
    (token_tree
        _ @before . (identifier) @name @reference.call . _ @next)
    (#adjacent? @name @next)
    (#not-any-of? @before "fn" "$")
    (#not-eq? @name "macro_rules")
    (#match? @next "^(\\(|!$)"))

(macro_invocation
    (token_tree
        _ @opener . (token_tree
            _ @before . (identifier) @name @reference.call . _ @next))
    (#not-eq? @opener "#")
    (#adjacent? @name @next)
    (#not-any-of? @before "fn" "$")
    (#not-eq? @name "macro_rules")
    (#match? @next "^(\\(|!$)"))

(macro_invocation
    (token_tree
        (token_tree
            _ @opener . (token_tree
                _ @before . (identifier) @name @reference.call . _ @next)))
    (#not-eq? @opener "#")
    (#adjacent? @name @next)
    (#not-any-of? @before "fn" "$")
    (#not-eq? @name "macro_rules")
    (#match? @next "^(\\(|!$)"))

(macro_invocation
    (token_tree
        (token_tree
            (token_tree
                _ @opener . (token_tree
                    _ @before . (identifier) @name @reference.call . _ @next))))
    (#not-eq? @opener "#")
    (#adjacent? @name @next)
    (#not-any-of? @before "fn" "$")
    (#not-eq? @name "macro_rules")
    (#match? @next "^(\\(|!$)"))
"##;

const IMPORTS: &str = r"
(use_declaration
    argument: (_) @import)

(mod_item
    !body
    name: (identifier) @import)

(extern_crate_declaration
    name: (identifier) @import)
";

/// Each leaf of a `use` tree, joined to its prefix: `use a::{b, c::d as e}` imports `a::b`
/// and `a::c::d`.
fn imports(
    node: Node<'_>,
    source: &[u8],
    deadline: Deadline,
    imports: &mut Vec<Import>,
) -> Result<(), TimedOut> {
    // A stack rather than recursion, because a file can nest `use` lists arbitrarily deep.
    let mut pending: Vec<(Node<'_>, Rc<str>)> = vec![(node, Rc::from(""))];
    while let Some((node, prefix)) = pending.pop() {
        deadline.check()?;
        match node.kind() {
            "use_list" => {
                let mut cursor = node.walk();
                for child in node.named_children(&mut cursor) {
                    pending.push((child, Rc::clone(&prefix)));
                }
            }
            "scoped_use_list" => {
                if let Some(list) = node.child_by_field_name("list") {
                    let prefix = match node.child_by_field_name("path") {
                        Some(path) => joined(&prefix, path, source),
                        None => prefix,
                    };
                    pending.push((list, prefix));
                }
            }
            "use_as_clause" => {
                if let Some(path) = node.child_by_field_name("path") {
                    pending.push((path, prefix));
                }
            }
            "self" if !prefix.is_empty() => push_import(imports, node, &prefix),
            "identifier" | "scoped_identifier" | "use_wildcard" | "crate" | "self" | "super"
            | "metavariable" => push_import(imports, node, &joined(&prefix, node, source)),
            _ => {}
        }
    }
    Ok(())
}

/// `prefix::path`, cut to the length of a name. Once the prefix is full it is shared rather
/// than copied, so deep nesting costs time and memory in proportion to its depth.
fn joined(prefix: &Rc<str>, path: Node<'_>, source: &[u8]) -> Rc<str> {
    if prefix.len() >= MAX_NAME_BYTES {
        return Rc::clone(prefix);
    }
    let path = compact_text(path, source);
    if prefix.is_empty() {
        return Rc::from(path);
    }
    let joined = capped(&format!("{prefix}::{path}"), MAX_NAME_BYTES);
    if *joined == **prefix { Rc::clone(prefix) } else { Rc::from(joined) }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::super::extract::{Extraction, Extractor, Symbols, least_times};
    use super::super::language::Language;
    use super::super::{Definition, Reference};
    use super::*;

    /// Longer than any test needs, so a loaded machine cannot time a file out.
    const LONG_ENOUGH: Duration = Duration::from_secs(600);

    fn symbols(source: &str) -> Symbols {
        match Extractor::new()
            .extract(Language::Rust, source.as_bytes(), LONG_ENOUGH)
            .expect("extract")
        {
            Extraction::Indexed(symbols) => symbols,
            other => panic!("expected the file to be indexed, got {other:?}"),
        }
    }

    fn definition(
        name: &str,
        kind: DefinitionKind,
        lines: (u32, u32),
        signature: &str,
    ) -> Definition {
        Definition {
            name: name.to_owned(),
            kind,
            lines: lines.0..=lines.1,
            signature: signature.to_owned(),
        }
    }

    fn reference(line: u32, name: &str, kind: ReferenceKind) -> Reference {
        Reference { line, name: name.to_owned(), kind }
    }

    fn import(line: u32, module: &str) -> Import {
        Import { module: module.to_owned(), line }
    }

    #[test]
    fn a_free_function_spans_its_body_and_its_signature_stops_before_it() {
        let source = "\
/// Adds.
#[inline]
pub(crate) fn add<T: Copy>(
    a: T,
    b: T,
) -> T
where
    T: std::ops::Add<Output = T>,
{
    a + b
}
";

        let found = symbols(source);

        assert_eq!(
            found.definitions,
            [definition(
                "add",
                DefinitionKind::Function,
                (3, 11),
                "pub(crate) fn add<T: Copy>( a: T, b: T, ) -> T where T: std::ops::Add<Output = T>,",
            )]
        );
    }

    #[test]
    fn methods_of_a_trait_impl_an_inherent_impl_and_a_trait_are_methods() {
        let source = "\
trait Shape {
    fn area(&self) -> f64;
    fn name(&self) -> String {
        String::new()
    }
}

impl Shape for Square {
    fn area(&self) -> f64 { self.0 * self.0 }
}

impl Square {
    pub fn new(side: f64) -> Self { Self(side) }
}
";

        let found = symbols(source);

        assert_eq!(
            found.definitions,
            [
                definition("Shape", DefinitionKind::Interface, (1, 6), "trait Shape"),
                definition("area", DefinitionKind::Method, (2, 2), "fn area(&self) -> f64;"),
                definition("name", DefinitionKind::Method, (3, 5), "fn name(&self) -> String"),
                definition("area", DefinitionKind::Method, (9, 9), "fn area(&self) -> f64"),
                definition(
                    "new",
                    DefinitionKind::Method,
                    (13, 13),
                    "pub fn new(side: f64) -> Self"
                ),
            ]
        );
    }

    #[test]
    fn structs_enums_unions_aliases_constants_and_statics_are_definitions() {
        let source = "\
pub struct Point<T> where T: Copy {
    x: T,
}
struct Meters(f64);
enum Kind { A, B }
union Bits { i: u32, f: f32 }
type Points = Vec<Point<i32>>;
const LIMIT: usize = 3;
static mut COUNT: u32 = 0;
";

        let found = symbols(source);

        assert_eq!(
            found.definitions,
            [
                definition(
                    "Point",
                    DefinitionKind::Class,
                    (1, 3),
                    "pub struct Point<T> where T: Copy"
                ),
                definition("Meters", DefinitionKind::Class, (4, 4), "struct Meters"),
                definition("Kind", DefinitionKind::Class, (5, 5), "enum Kind"),
                definition("Bits", DefinitionKind::Class, (6, 6), "union Bits"),
                definition(
                    "Points",
                    DefinitionKind::Type,
                    (7, 7),
                    "type Points = Vec<Point<i32>>;"
                ),
                definition("LIMIT", DefinitionKind::Constant, (8, 8), "const LIMIT: usize = 3;"),
                definition("COUNT", DefinitionKind::Constant, (9, 9), "static mut COUNT: u32 = 0;"),
            ]
        );
    }

    #[test]
    fn a_definition_without_a_body_takes_its_whole_text_on_one_line() {
        let source = "\
trait Wide {
    fn long(
        &self,
        x: u32,
    ) -> u32;
}
type Handler =
    Box<dyn Fn(u32) -> u32>;
const LIMITS: [u32; 2] =
    [1, 2];
struct Unit;
";

        let found = symbols(source);

        assert_eq!(
            found.definitions,
            [
                definition("Wide", DefinitionKind::Interface, (1, 6), "trait Wide"),
                definition(
                    "long",
                    DefinitionKind::Method,
                    (2, 5),
                    "fn long( &self, x: u32, ) -> u32;"
                ),
                definition(
                    "Handler",
                    DefinitionKind::Type,
                    (7, 8),
                    "type Handler = Box<dyn Fn(u32) -> u32>;"
                ),
                definition(
                    "LIMITS",
                    DefinitionKind::Constant,
                    (9, 10),
                    "const LIMITS: [u32; 2] = [1, 2];"
                ),
                definition("Unit", DefinitionKind::Class, (11, 11), "struct Unit;"),
            ]
        );
    }

    #[test]
    fn an_associated_type_of_a_trait_is_a_type_definition_not_a_reference() {
        let source = "\
trait Parse {
    type Out: Clone;
}
impl Parse for Text {
    type Out = String;
}
";

        let found = symbols(source);

        assert_eq!(
            found.definitions,
            [
                definition("Parse", DefinitionKind::Interface, (1, 3), "trait Parse"),
                definition("Out", DefinitionKind::Type, (2, 2), "type Out: Clone;"),
                definition("Out", DefinitionKind::Type, (5, 5), "type Out = String;"),
            ]
        );
        assert_eq!(
            found.references,
            [
                reference(2, "Clone", ReferenceKind::Type),
                reference(4, "Parse", ReferenceKind::Type),
                reference(4, "Text", ReferenceKind::Type),
                reference(5, "String", ReferenceKind::Type),
            ]
        );
    }

    #[test]
    fn a_function_declared_in_an_extern_block_is_a_function() {
        let source = "\
extern \"C\" {
    fn abs(input: i32) -> i32;
    static ERRNO: i32;
}
";

        let found = symbols(source);

        assert_eq!(
            found.definitions,
            [
                definition("abs", DefinitionKind::Function, (2, 2), "fn abs(input: i32) -> i32;"),
                definition("ERRNO", DefinitionKind::Constant, (3, 3), "static ERRNO: i32;"),
            ]
        );
    }

    #[test]
    fn a_function_in_a_nested_module_is_a_function_not_a_method() {
        let source = "\
mod tests;

pub mod outer {
    mod inner {
        fn deep() {}
    }
    pub fn shallow() {}
}
";

        let found = symbols(source);

        assert_eq!(
            found.definitions,
            [
                definition("tests", DefinitionKind::Module, (1, 1), "mod tests;"),
                definition("outer", DefinitionKind::Module, (3, 8), "pub mod outer"),
                definition("inner", DefinitionKind::Module, (4, 6), "mod inner"),
                definition("deep", DefinitionKind::Function, (5, 5), "fn deep()"),
                definition("shallow", DefinitionKind::Function, (7, 7), "pub fn shallow()"),
            ]
        );
    }

    #[test]
    fn a_macro_definition_is_a_macro_and_its_invocations_are_calls() {
        let source = "\
macro_rules! square {
    ($x:expr) => {
        $x * $x
    };
}

fn main() {
    square!(2);
    std::println!(\"{}\", square!(3));
}
";

        let found = symbols(source);

        assert_eq!(
            found.definitions,
            [
                definition(
                    "square",
                    DefinitionKind::Macro,
                    (1, 5),
                    "macro_rules! square { ($x:expr) => { $x * $x }; }",
                ),
                definition("main", DefinitionKind::Function, (7, 10), "fn main()"),
            ]
        );
        assert_eq!(
            found.references,
            [
                reference(8, "square", ReferenceKind::Call),
                reference(9, "println", ReferenceKind::Call),
                reference(9, "square", ReferenceKind::Call),
            ]
        );
    }

    #[test]
    fn calls_method_calls_path_calls_and_type_uses_are_references() {
        let source = "\
fn run(store: &mut Store) -> Result<(), Error> {
    helper();
    store.flush();
    Store::open(path);
    parse::<u8>(text);
    items.iter().collect::<Vec<_>>();
    Ok(())
}
";

        let found = symbols(source);

        assert_eq!(
            found.references,
            [
                reference(1, "Error", ReferenceKind::Type),
                reference(1, "Result", ReferenceKind::Type),
                reference(1, "Store", ReferenceKind::Type),
                reference(2, "helper", ReferenceKind::Call),
                reference(3, "flush", ReferenceKind::Call),
                reference(4, "open", ReferenceKind::Call),
                reference(5, "parse", ReferenceKind::Call),
                reference(6, "Vec", ReferenceKind::Type),
                reference(6, "collect", ReferenceKind::Call),
                reference(6, "iter", ReferenceKind::Call),
                reference(7, "Ok", ReferenceKind::Call),
            ]
        );
    }

    #[test]
    fn a_call_inside_an_assertion_macro_is_a_call() {
        let source = "\
#[test]
fn refunds_in_full() {
    assert_eq!(refund(3), 3);
}
";

        let found = symbols(source);

        assert_eq!(
            found.references,
            [
                reference(3, "assert_eq", ReferenceKind::Call),
                reference(3, "refund", ReferenceKind::Call)
            ]
        );
    }

    #[test]
    fn calls_inside_println_vec_and_format_are_calls() {
        let source = "\
fn report(x: u32) {
    println!(\"{}\", total(x));
    let prices = vec![discounted(x), cart.price()];
    let text = format!(\"{x} {}\", render(&prices));
}
";

        let found = symbols(source);

        assert_eq!(
            found.references,
            [
                reference(2, "println", ReferenceKind::Call),
                reference(2, "total", ReferenceKind::Call),
                reference(3, "discounted", ReferenceKind::Call),
                reference(3, "price", ReferenceKind::Call),
                reference(3, "vec", ReferenceKind::Call),
                reference(4, "format", ReferenceKind::Call),
                reference(4, "render", ReferenceKind::Call),
            ]
        );
    }

    #[test]
    fn a_path_call_inside_a_macro_is_a_call_to_its_last_name() {
        let source = "\
fn prices() {
    let all = vec![Price::new(1), crate::price::parse(text)];
}
";

        let found = symbols(source);

        assert_eq!(
            found.references,
            [
                reference(2, "new", ReferenceKind::Call),
                reference(2, "parse", ReferenceKind::Call),
                reference(2, "vec", ReferenceKind::Call),
            ]
        );
    }

    #[test]
    fn calls_inside_macros_nested_four_deep_are_calls() {
        let source = "\
fn round_trip() {
    assert!(matches!(
        decode(vec![encode(1)]),
        Ok(_)
    ));
}
";

        let found = symbols(source);

        assert_eq!(
            found.references,
            [
                reference(2, "assert", ReferenceKind::Call),
                reference(2, "matches", ReferenceKind::Call),
                reference(3, "decode", ReferenceKind::Call),
                reference(3, "encode", ReferenceKind::Call),
                reference(3, "vec", ReferenceKind::Call),
                reference(4, "Ok", ReferenceKind::Call),
            ]
        );
    }

    #[test]
    fn a_call_nested_five_token_trees_deep_in_a_macro_is_not_read() {
        let source = "\
fn deep() {
    m!(a(b(c(d(e(1))))));
}
";

        let found = symbols(source);

        assert_eq!(
            found.references,
            [
                reference(2, "a", ReferenceKind::Call),
                reference(2, "b", ReferenceKind::Call),
                reference(2, "c", ReferenceKind::Call),
                reference(2, "d", ReferenceKind::Call),
                reference(2, "m", ReferenceKind::Call),
            ]
        );
    }

    /// `m!(a(b), a(b), …)`, with `calls` calls in one macro call's tokens.
    fn wide_macro(calls: usize) -> String {
        format!("fn t() {{\n    m!({});\n}}\n", "a(b), ".repeat(calls))
    }

    #[test]
    fn a_macro_call_with_many_tokens_costs_time_in_proportion_to_its_size() {
        let source = wide_macro(80_000);

        let found = symbols(&source);
        let (large, small) = least_times(Language::Rust, &source, &wide_macro(10_000), 8);

        assert_eq!(
            found.references,
            [reference(2, "a", ReferenceKind::Call), reference(2, "m", ReferenceKind::Call)]
        );
        assert!(
            large < small * 3,
            "one call 8 times as wide took {large:?}, 8 narrow ones {small:?}"
        );
    }

    #[test]
    fn a_macro_rules_body_has_no_references() {
        let source = "\
macro_rules! twice {
    ($x:expr) => {{
        helper($x);
        $x(1);
        println!(\"{}\", render($x))
    }};
}
";

        let found = symbols(source);

        assert_eq!(found.references, []);
    }

    #[test]
    fn a_call_written_inside_a_string_in_a_macro_is_not_a_call() {
        let source = "\
fn log() {
    println!(\"foo(1) {}\", r\"bar(\", b\"baz(\");
}
";

        let found = symbols(source);

        assert_eq!(found.references, [reference(2, "println", ReferenceKind::Call)]);
    }

    #[test]
    fn a_name_followed_by_a_parenthesis_after_other_tokens_in_a_macro_is_not_a_call() {
        let source = "\
fn compare() {
    assert_eq!(pair, (1, 2));
    assert!(left != (right));
    assert!(ready && !(done));
}
";

        let found = symbols(source);

        assert_eq!(
            found.references,
            [
                reference(2, "assert_eq", ReferenceKind::Call),
                reference(3, "assert", ReferenceKind::Call),
                reference(4, "assert", ReferenceKind::Call),
            ]
        );
    }

    #[test]
    fn functions_attributes_and_macro_definitions_inside_a_macro_are_not_calls() {
        let source = "\
proptest! {
    #[test]
    #[cfg(unix)]
    fn round_trips(x in any::<u8>()) {
        prop_assert_eq!(decode(encode(x)), x);
    }
}
wrap! {
    macro_rules! inner { ($f:ident) => { $f(1) } }
}
";

        let found = symbols(source);

        assert_eq!(
            found.references,
            [
                reference(1, "proptest", ReferenceKind::Call),
                reference(5, "decode", ReferenceKind::Call),
                reference(5, "encode", ReferenceKind::Call),
                reference(5, "prop_assert_eq", ReferenceKind::Call),
                reference(8, "wrap", ReferenceKind::Call),
            ]
        );
    }

    #[test]
    fn a_name_used_twice_on_one_line_is_one_reference_and_a_call_wins() {
        let source = "fn wrap(m: Meters) -> Meters { Meters(m.0) }\n";

        let found = symbols(source);

        assert_eq!(found.references, [reference(1, "Meters", ReferenceKind::Call)]);
    }

    #[test]
    fn a_definitions_own_name_is_not_a_reference_to_it() {
        let source = "struct Point;\nimpl Point {}\n";

        let found = symbols(source);

        assert_eq!(found.references, [reference(2, "Point", ReferenceKind::Type)]);
    }

    #[test]
    fn imports_are_each_leaf_of_a_use_tree_and_module_and_crate_declarations() {
        let source = "\
use std::fmt;
use std::collections::{
    HashMap,
    hash_map::{self, Entry as MapEntry},
};
use crate::store::*;
use ::serde :: Serialize;
pub use super::{a, b::{c, d}};
extern crate alloc as heap;
mod tests;
mod inline {}
";

        let found = symbols(source);

        assert_eq!(
            found.imports,
            [
                import(1, "std::fmt"),
                import(3, "std::collections::HashMap"),
                import(4, "std::collections::hash_map"),
                import(4, "std::collections::hash_map::Entry"),
                import(6, "crate::store::*"),
                import(7, "::serde::Serialize"),
                import(8, "super::a"),
                import(8, "super::b::c"),
                import(8, "super::b::d"),
                import(9, "alloc"),
                import(10, "tests"),
            ]
        );
    }

    /// `use a::{x::{x::…{b}…}}`, with `depth` lists inside the outermost.
    fn nested_use(depth: usize) -> String {
        format!("use a::{}b{};\n", "{x::".repeat(depth), "}".repeat(depth))
    }

    #[test]
    fn a_use_tree_nested_very_deep_costs_time_in_proportion_to_its_depth() {
        let source = nested_use(50_000);

        let found = symbols(&source);
        let (large, small) = least_times(Language::Rust, &source, &nested_use(6_250), 8);

        let expected = format!("a{}", "::x".repeat(85));
        assert_eq!(expected.len(), 256);
        assert_eq!(found.imports, [import(1, &expected)]);
        assert!(
            large < small * 3,
            "one file 8 times as deep took {large:?}, 8 shallow ones {small:?}"
        );
    }

    #[test]
    fn many_leaves_deeper_than_a_name_import_the_prefix_cut_to_a_name_once() {
        let depth = 20_000;
        let leaves = "b, ".repeat(30);
        let source = format!("use a::{}{leaves}{};\n", "{x::".repeat(depth), "}".repeat(depth));

        let found = symbols(&source);

        assert_eq!(found.imports, [import(1, &format!("a{}", "::x".repeat(85)))]);
    }

    #[test]
    fn a_file_with_a_syntax_error_part_way_is_indexed_around_it() {
        let source = "\
fn before() -> u32 { 1 }

fn broken( {
    let x = ;

struct After { field: u32 }

fn after() { before(); }
";

        let found = symbols(source);

        assert_eq!(
            found.definitions,
            [
                definition("before", DefinitionKind::Function, (1, 1), "fn before() -> u32"),
                definition("After", DefinitionKind::Class, (6, 6), "struct After"),
                definition("after", DefinitionKind::Function, (8, 8), "fn after()"),
            ]
        );
        assert_eq!(found.references, [reference(8, "before", ReferenceKind::Call)]);
    }
}
