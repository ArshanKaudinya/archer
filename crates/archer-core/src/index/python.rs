//! How the code index reads Python.

use tree_sitter::Node;

use super::extract::{Deadline, TimedOut, compact_text, push_import};
use super::language::Grammar;
use super::{DefinitionKind, Import, ReferenceKind};

pub(crate) static GRAMMAR: Grammar = Grammar {
    name: "python",
    indexer_version: 1,
    extensions: &["py", "pyi"],
    tree_sitter: || tree_sitter_python::LANGUAGE.into(),
    queries: &[CORRECTIONS, tree_sitter_python::TAGS_QUERY, ADDITIONS, IMPORTS],
    definitions: &[
        ("definition.function", DefinitionKind::Function),
        ("definition.method", DefinitionKind::Method),
        ("definition.class", DefinitionKind::Class),
        ("definition.type", DefinitionKind::Type),
        ("definition.constant", DefinitionKind::Constant),
    ],
    references: &[("reference.call", ReferenceKind::Call), ("reference.type", ReferenceKind::Type)],
    body_field: "body",
    imports,
};

/// Patterns that take precedence over the published tags query, which calls a method a
/// function, leaves a definition's decorators out of its lines, and takes any assignment at
/// module level for a constant, where only an upper-case name is one.
const CORRECTIONS: &str = r#"
(class_definition
    body: (block
        (decorated_definition
            definition: (function_definition
                name: (identifier) @name) @definition.method) @span))

(class_definition
    body: (block
        (function_definition
            name: (identifier) @name) @definition.method))

(decorated_definition
    definition: (function_definition
        name: (identifier) @name) @definition.function) @span

(decorated_definition
    definition: (class_definition
        name: (identifier) @name) @definition.class) @span

((module
    (expression_statement
        (assignment
            left: (identifier) @name) @not_a_definition))
    (#not-match? @name "^_*[A-Z][A-Z0-9_]*$"))
"#;

/// What the published tags query leaves out: type aliases, decorators, which call what they
/// decorate, and the names in base classes and annotations. The grammar parses a generic
/// named by a dotted path, such as `typing.Optional[Foo]`, as an expression rather than a
/// type, so only the names directly inside its brackets are found.
const ADDITIONS: &str = r"
(type_alias_statement
    left: (type
        [
            (identifier) @name
            (generic_type
                (identifier) @name)
        ])) @definition.type

(decorator
    [
        (identifier) @name
        (attribute
            attribute: (identifier) @name)
    ]) @reference.call

(class_definition
    superclasses: (argument_list
        [
            (identifier) @name
            (attribute
                attribute: (identifier) @name)
            (subscript
                value: [
                    (identifier) @name
                    (attribute
                        attribute: (identifier) @name)
                ])
        ]) @reference.type)

(type
    [
        (identifier) @name
        (attribute
            attribute: (identifier) @name)
    ]) @reference.type

(generic_type
    (identifier) @name) @reference.type

(type
    (subscript
        value: (attribute
            attribute: (identifier) @name))) @reference.type

(type
    (subscript
        subscript: [
            (identifier) @name
            (attribute
                attribute: (identifier) @name)
        ])) @reference.type
";

const IMPORTS: &str = r"
(import_statement) @import

(import_from_statement) @import

(future_import_statement) @import
";

/// Each name an import statement brings in, joined to the module it comes from:
/// `from a.b import c, d as e` imports `a.b.c` and `a.b.d`, and `from a import *` imports
/// `a`.
fn imports(
    node: Node<'_>,
    source: &[u8],
    deadline: Deadline,
    imports: &mut Vec<Import>,
) -> Result<(), TimedOut> {
    let module = if node.kind() == "future_import_statement" {
        Some("__future__".to_owned())
    } else {
        node.child_by_field_name("module_name").map(|module| compact_text(module, source))
    };
    let mut cursor = node.walk();
    let mut more = cursor.goto_first_child();
    while more {
        deadline.check()?;
        let child = cursor.node();
        let imported = match (cursor.field_name(), child.kind()) {
            (Some("name"), "aliased_import") => child.child_by_field_name("name"),
            (Some("name"), _) => Some(child),
            _ => None,
        };
        if let Some(name) = imported {
            let name = compact_text(name, source);
            push_import(imports, child, &joined(module.as_deref(), &name));
        } else if let ("wildcard_import", Some(module)) = (child.kind(), &module) {
            push_import(imports, child, module);
        }
        more = cursor.goto_next_sibling();
    }
    Ok(())
}

/// `module.name`, where a relative module of dots alone takes the name straight after them.
fn joined(module: Option<&str>, name: &str) -> String {
    match module {
        None => name.to_owned(),
        Some(module) if module.ends_with('.') => format!("{module}{name}"),
        Some(module) => format!("{module}.{name}"),
    }
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use super::super::extract::{Extraction, Extractor, Symbols, TIME_LIMIT};
    use super::super::language::Language;
    use super::super::{Definition, Reference};
    use super::*;

    fn symbols(source: &str) -> Symbols {
        match Extractor::new()
            .extract(Language::Python, source.as_bytes(), TIME_LIMIT)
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
    fn a_function_spans_its_body_and_its_signature_stops_at_the_colon() {
        let source = "\
def add(
    a: int,
    b: int = 0,
) -> int:  # noqa: E501
    # Sums.
    return a + b
";

        let found = symbols(source);

        assert_eq!(
            found.definitions,
            [definition(
                "add",
                DefinitionKind::Function,
                (1, 6),
                "def add( a: int, b: int = 0, ) -> int:",
            )]
        );
    }

    #[test]
    fn methods_are_functions_directly_in_a_class_body_including_async_and_decorated_ones() {
        let source = "\
@dataclass(frozen=True)
class Point(Base, abc.ABC):
    x: int

    def norm(self) -> float:
        return math.sqrt(self.x)

    @staticmethod
    @functools.cache
    async def origin() -> \"Point\":
        ...

    class Inner:
        def deep(self): pass
";

        let found = symbols(source);

        assert_eq!(
            found.definitions,
            [
                definition("Point", DefinitionKind::Class, (1, 14), "class Point(Base, abc.ABC):"),
                definition("norm", DefinitionKind::Method, (5, 6), "def norm(self) -> float:"),
                definition(
                    "origin",
                    DefinitionKind::Method,
                    (8, 11),
                    "async def origin() -> \"Point\":"
                ),
                definition("Inner", DefinitionKind::Class, (13, 14), "class Inner:"),
                definition("deep", DefinitionKind::Method, (14, 14), "def deep(self):"),
            ]
        );
        assert_eq!(
            found.references,
            [
                reference(1, "dataclass", ReferenceKind::Call),
                reference(2, "ABC", ReferenceKind::Type),
                reference(2, "Base", ReferenceKind::Type),
                reference(3, "int", ReferenceKind::Type),
                reference(5, "float", ReferenceKind::Type),
                reference(6, "sqrt", ReferenceKind::Call),
                reference(8, "staticmethod", ReferenceKind::Call),
                reference(9, "cache", ReferenceKind::Call),
            ]
        );
    }

    #[test]
    fn a_decorated_function_spans_its_decorators_and_its_signature_starts_at_def() {
        let source = "\
@app.route(\"/\")
@login_required
def index() -> Response:
    return render()
";

        let found = symbols(source);

        assert_eq!(
            found.definitions,
            [definition("index", DefinitionKind::Function, (1, 4), "def index() -> Response:")]
        );
        assert_eq!(
            found.references,
            [
                reference(1, "route", ReferenceKind::Call),
                reference(2, "login_required", ReferenceKind::Call),
                reference(3, "Response", ReferenceKind::Type),
                reference(4, "render", ReferenceKind::Call),
            ]
        );
    }

    #[test]
    fn functions_and_classes_nested_in_a_function_are_functions_and_classes() {
        let source = "\
def outer():
    def inner():
        def innermost():
            pass
    class Local:
        def method(self): pass
    return inner
";

        let found = symbols(source);

        assert_eq!(
            found.definitions,
            [
                definition("outer", DefinitionKind::Function, (1, 7), "def outer():"),
                definition("inner", DefinitionKind::Function, (2, 4), "def inner():"),
                definition("innermost", DefinitionKind::Function, (3, 4), "def innermost():"),
                definition("Local", DefinitionKind::Class, (5, 6), "class Local:"),
                definition("method", DefinitionKind::Method, (6, 6), "def method(self):"),
            ]
        );
    }

    #[test]
    fn only_an_upper_case_name_assigned_at_module_level_is_a_constant() {
        let source = "\
MAX_RETRIES = 3
_DEFAULT_TIMEOUT: float = 2.5
TIMEOUTS = (
    1,
    2,
)
logger = get_logger()
__all__ = [\"f\"]
Mixed_Case = 1
if DEBUG:
    LEVEL = 1
def f():
    LOCAL = 1
class C:
    LIMIT = 1
A = B = 0
";

        let found = symbols(source);

        assert_eq!(
            found.definitions,
            [
                definition("MAX_RETRIES", DefinitionKind::Constant, (1, 1), "MAX_RETRIES = 3"),
                definition(
                    "_DEFAULT_TIMEOUT",
                    DefinitionKind::Constant,
                    (2, 2),
                    "_DEFAULT_TIMEOUT: float = 2.5"
                ),
                definition("TIMEOUTS", DefinitionKind::Constant, (3, 6), "TIMEOUTS = ( 1, 2, )"),
                definition("f", DefinitionKind::Function, (12, 13), "def f():"),
                definition("C", DefinitionKind::Class, (14, 15), "class C:"),
                definition("A", DefinitionKind::Constant, (16, 16), "A = B = 0"),
            ]
        );
        assert_eq!(
            found.references,
            [
                reference(2, "float", ReferenceKind::Type),
                reference(7, "get_logger", ReferenceKind::Call),
            ]
        );
    }

    #[test]
    fn a_type_alias_is_a_type_definition_not_a_reference() {
        let source = "\
type Pair[T] = tuple[T, T]
type Id = int
";

        let found = symbols(source);

        assert_eq!(
            found.definitions,
            [
                definition("Pair", DefinitionKind::Type, (1, 1), "type Pair[T] = tuple[T, T]"),
                definition("Id", DefinitionKind::Type, (2, 2), "type Id = int"),
            ]
        );
        assert_eq!(
            found.references,
            [
                reference(1, "T", ReferenceKind::Type),
                reference(1, "tuple", ReferenceKind::Type),
                reference(2, "int", ReferenceKind::Type),
            ]
        );
    }

    #[test]
    fn names_in_parameter_return_and_variable_annotations_are_type_references() {
        let source = "\
def handle(
    request: Request,
    items: list[Item] | None,
    *args: typing.Any,
    retries: Optional[int] = None,
) -> typing.Dict[str, api.Response]:
    result: Mapping[str, \"Result\"] = {}
    return result
";

        let found = symbols(source);

        assert_eq!(
            found.references,
            [
                reference(2, "Request", ReferenceKind::Type),
                reference(3, "Item", ReferenceKind::Type),
                reference(3, "list", ReferenceKind::Type),
                reference(4, "Any", ReferenceKind::Type),
                reference(5, "Optional", ReferenceKind::Type),
                reference(5, "int", ReferenceKind::Type),
                reference(6, "Dict", ReferenceKind::Type),
                reference(6, "Response", ReferenceKind::Type),
                reference(6, "str", ReferenceKind::Type),
                reference(7, "Mapping", ReferenceKind::Type),
                reference(7, "str", ReferenceKind::Type),
            ]
        );
    }

    #[test]
    fn calls_and_method_calls_are_references_by_their_last_name() {
        let source = "\
def run(store):
    helper()
    store.flush()
    a.b.c.deep(x)
    Store.open(path)(again)
    print(len(items))
    return Thing()
";

        let found = symbols(source);

        assert_eq!(
            found.references,
            [
                reference(2, "helper", ReferenceKind::Call),
                reference(3, "flush", ReferenceKind::Call),
                reference(4, "deep", ReferenceKind::Call),
                reference(5, "open", ReferenceKind::Call),
                reference(6, "len", ReferenceKind::Call),
                reference(6, "print", ReferenceKind::Call),
                reference(7, "Thing", ReferenceKind::Call),
            ]
        );
    }

    #[test]
    fn a_base_class_is_a_type_reference() {
        let source = "\
class Point:
    pass
class Sub(Point, models.Model, Generic[T], typing.Generic[U], metaclass=Meta):
    pass
";

        let found = symbols(source);

        assert_eq!(
            found.references,
            [
                reference(3, "Generic", ReferenceKind::Type),
                reference(3, "Model", ReferenceKind::Type),
                reference(3, "Point", ReferenceKind::Type),
            ]
        );
    }

    #[test]
    fn a_name_used_twice_on_one_line_is_one_reference_and_a_call_wins() {
        let source = "def wrap(m: Meters) -> Meters: return Meters(m)\n";

        let found = symbols(source);

        assert_eq!(found.references, [reference(1, "Meters", ReferenceKind::Call)]);
    }

    #[test]
    fn imports_are_each_name_joined_to_its_module_as_written() {
        let source = "\
import os
import a.b
import a.b as c, d
from x.y import (
    p,
    q as r,
)
from . import sibling
from .pkg import mod
from ..pkg import y
from a import *
from . import *
from __future__ import annotations
def lazy():
    import json
";

        let found = symbols(source);

        assert_eq!(
            found.imports,
            [
                import(1, "os"),
                import(2, "a.b"),
                import(3, "a.b"),
                import(3, "d"),
                import(5, "x.y.p"),
                import(6, "x.y.q"),
                import(8, ".sibling"),
                import(9, ".pkg.mod"),
                import(10, "..pkg.y"),
                import(11, "a"),
                import(12, "."),
                import(13, "__future__.annotations"),
                import(15, "json"),
            ]
        );
    }

    #[test]
    fn a_file_with_a_syntax_error_part_way_is_indexed_around_it() {
        let source = "\
def before():
    return 1

def broken(x)
    return x +

class After:
    def method(self):
        before()
";

        let found = symbols(source);

        assert_eq!(
            found.definitions,
            [
                definition("before", DefinitionKind::Function, (1, 2), "def before():"),
                definition("After", DefinitionKind::Class, (7, 9), "class After:"),
                definition("method", DefinitionKind::Method, (8, 9), "def method(self):"),
            ]
        );
        assert_eq!(found.references, [reference(9, "before", ReferenceKind::Call)]);
    }

    /// `LIMIT = f(f(…f(x)…))`, with `depth` calls inside the outermost.
    fn nested_calls(depth: usize) -> String {
        format!("LIMIT = f({}x{}\n", "f(".repeat(depth), ")".repeat(depth + 1))
    }

    #[test]
    fn calls_nested_very_deep_cost_time_in_proportion_to_their_depth() {
        let source = nested_calls(30_000);
        let started = Instant::now();

        // Generous, so the test measures the work rather than the deadline.
        let extraction =
            Extractor::new().extract(Language::Python, source.as_bytes(), Duration::from_secs(120));

        let elapsed = started.elapsed();
        let Ok(Extraction::Indexed(found)) = extraction else { panic!("{extraction:?}") };
        let signature = format!("LIMIT = {}", "f(".repeat(252));
        assert_eq!(signature.len(), 512);
        assert_eq!(
            found.definitions,
            [definition("LIMIT", DefinitionKind::Constant, (1, 1), &signature)]
        );
        assert_eq!(found.references, [reference(1, "f", ReferenceKind::Call)]);
        assert!(elapsed < Duration::from_secs(30), "took {elapsed:?}");
    }

    #[test]
    fn calls_nested_deeper_than_tree_sitter_queries_handle_stop_soon_after_the_time_limit() {
        let source = nested_calls(300_000);
        assert!(source.len() < 1024 * 1024);
        let started = Instant::now();

        let extraction = Extractor::new().extract(Language::Python, source.as_bytes(), TIME_LIMIT);

        let elapsed = started.elapsed();
        assert!(elapsed < TIME_LIMIT + Duration::from_secs(5), "took {elapsed:?}");
        assert!(matches!(extraction, Ok(Extraction::Indexed(_) | Extraction::TimedOut)));
    }
}
