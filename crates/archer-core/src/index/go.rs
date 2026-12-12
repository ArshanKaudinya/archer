//! How the code index reads Go.

use tree_sitter::Node;

use super::extract::{Deadline, TimedOut, compact_text, push_import};
use super::language::Grammar;
use super::{DefinitionKind, Import, ReferenceKind};

pub(crate) static GRAMMAR: Grammar = Grammar {
    name: "go",
    indexer_version: 1,
    extensions: &["go"],
    tree_sitter: || tree_sitter_go::LANGUAGE.into(),
    queries: &[CORRECTIONS, tree_sitter_go::TAGS_QUERY, ADDITIONS, IMPORTS],
    definitions: &[
        ("definition.function", DefinitionKind::Function),
        ("definition.method", DefinitionKind::Method),
        ("definition.class", DefinitionKind::Class),
        ("definition.interface", DefinitionKind::Interface),
        ("definition.type", DefinitionKind::Type),
        ("definition.constant", DefinitionKind::Constant),
    ],
    references: &[("reference.call", ReferenceKind::Call), ("reference.type", ReferenceKind::Type)],
    body_field: "body",
    imports,
};

/// Patterns that take precedence over the published tags query, which calls every type
/// declaration a type, where a struct is a class and an interface an interface. Their
/// bodies are not a field of the declaration, so `@body` marks where their signatures stop.
const CORRECTIONS: &str = r#"
(type_spec
    name: (type_identifier) @name
    type: (struct_type
        (field_declaration_list) @body)) @definition.class

(type_spec
    name: (type_identifier) @name
    type: (interface_type
        "{" @body)) @definition.interface
"#;

/// What the published tags query leaves out: aliases, the methods an interface declares,
/// and package-level constants and variables. A variable is recorded as a constant, like a
/// Rust `static`, since both are named values at package level. A spec that declares
/// several names, `var a, b = 1, 2`, is one definition, named by its first.
const ADDITIONS: &str = r"
(type_alias
    name: (type_identifier) @name) @definition.type

(type_spec
    type: (interface_type
        (method_elem
            name: (field_identifier) @name) @definition.method))

(source_file
    (const_declaration
        (const_spec
            name: (identifier) @name) @definition.constant))

(source_file
    (var_declaration
        (var_spec
            name: (identifier) @name) @definition.constant))

(source_file
    (var_declaration
        (var_spec_list
            (var_spec
                name: (identifier) @name) @definition.constant)))
";

const IMPORTS: &str = r"
(import_spec
    path: (_) @import)
";

/// The import path as written, without its quotes: `import h "net/http"` imports
/// `net/http`.
#[expect(clippy::unnecessary_wraps, reason = "every language's import reader has this signature")]
fn imports(
    node: Node<'_>,
    source: &[u8],
    _deadline: Deadline,
    imports: &mut Vec<Import>,
) -> Result<(), TimedOut> {
    let written = compact_text(node, source);
    let unquoted = written.strip_prefix(['"', '`']).unwrap_or(&written);
    let unquoted = unquoted.strip_suffix(['"', '`']).unwrap_or(unquoted);
    if !unquoted.is_empty() {
        push_import(imports, node, unquoted);
    }
    Ok(())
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
            .extract(Language::Go, source.as_bytes(), TIME_LIMIT)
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
    fn a_function_spans_its_body_and_its_signature_stops_before_it() {
        let source = "\
package main

// Add sums.
func Add[T int | float64](
	a T,
	b T,
) (sum T, err error) {
	return a + b, nil
}
";

        let found = symbols(source);

        assert_eq!(
            found.definitions,
            [definition(
                "Add",
                DefinitionKind::Function,
                (4, 9),
                "func Add[T int | float64]( a T, b T, ) (sum T, err error)",
            )]
        );
    }

    #[test]
    fn a_method_is_named_by_itself_and_its_signature_includes_the_receiver() {
        let source = "\
package http

func (s *Server) Serve(l net.Listener) error {
	return nil
}

func (List[T]) Len() int { return 0 }
";

        let found = symbols(source);

        assert_eq!(
            found.definitions,
            [
                definition(
                    "Serve",
                    DefinitionKind::Method,
                    (3, 5),
                    "func (s *Server) Serve(l net.Listener) error"
                ),
                definition("Len", DefinitionKind::Method, (7, 7), "func (List[T]) Len() int"),
            ]
        );
        assert_eq!(
            found.references,
            [
                reference(3, "Listener", ReferenceKind::Type),
                reference(3, "Server", ReferenceKind::Type),
                reference(3, "error", ReferenceKind::Type),
                reference(7, "List", ReferenceKind::Type),
                reference(7, "T", ReferenceKind::Type),
                reference(7, "int", ReferenceKind::Type),
            ]
        );
    }

    #[test]
    fn a_struct_is_a_class_an_interface_an_interface_and_anything_else_a_type() {
        let source = "\
package shapes

type Point[T any] struct {
	X, Y T `json:\"x\"`
}

type Shape interface {
	Area() float64
	Scale(
		by float64,
	) Shape
	fmt.Stringer
}

type Number interface{ ~int | ~float64 }

type Celsius float64

type Handler = func(int) error
";

        let found = symbols(source);

        assert_eq!(
            found.definitions,
            [
                definition("Point", DefinitionKind::Class, (3, 5), "Point[T any] struct"),
                definition("Shape", DefinitionKind::Interface, (7, 13), "Shape interface"),
                definition("Area", DefinitionKind::Method, (8, 8), "Area() float64"),
                definition("Scale", DefinitionKind::Method, (9, 11), "Scale( by float64, ) Shape"),
                definition("Number", DefinitionKind::Interface, (15, 15), "Number interface"),
                definition("Celsius", DefinitionKind::Type, (17, 17), "Celsius float64"),
                definition("Handler", DefinitionKind::Type, (19, 19), "Handler = func(int) error"),
            ]
        );
        assert_eq!(
            found.references,
            [
                reference(3, "any", ReferenceKind::Type),
                reference(4, "T", ReferenceKind::Type),
                reference(8, "float64", ReferenceKind::Type),
                reference(10, "float64", ReferenceKind::Type),
                reference(11, "Shape", ReferenceKind::Type),
                reference(12, "Stringer", ReferenceKind::Type),
                reference(15, "float64", ReferenceKind::Type),
                reference(15, "int", ReferenceKind::Type),
                reference(17, "float64", ReferenceKind::Type),
                reference(19, "error", ReferenceKind::Type),
                reference(19, "int", ReferenceKind::Type),
            ]
        );
    }

    #[test]
    fn grouped_type_declarations_are_each_a_definition() {
        let source = "\
package store

type (
	Store struct{ path string }
	Reader interface {
		Read() error
	}
	ID   int64
	Name = string
)
";

        let found = symbols(source);

        assert_eq!(
            found.definitions,
            [
                definition("Store", DefinitionKind::Class, (4, 4), "Store struct"),
                definition("Reader", DefinitionKind::Interface, (5, 7), "Reader interface"),
                definition("Read", DefinitionKind::Method, (6, 6), "Read() error"),
                definition("ID", DefinitionKind::Type, (8, 8), "ID int64"),
                definition("Name", DefinitionKind::Type, (9, 9), "Name = string"),
            ]
        );
    }

    #[test]
    fn package_level_constants_and_variables_are_constants_and_local_ones_are_not() {
        let source = "\
package limits

const MaxRetries = 3

const (
	KB = 1 << (10 * (iota + 1))
	MB
)

var ErrClosed = errors.New(
	\"closed\",
)

var (
	mu      sync.Mutex
	a, b    = 1, 2
)

func f() {
	const local = 1
	var counter int
	type inner struct{}
}
";

        let found = symbols(source);

        assert_eq!(
            found.definitions,
            [
                definition("MaxRetries", DefinitionKind::Constant, (3, 3), "MaxRetries = 3"),
                definition("KB", DefinitionKind::Constant, (6, 6), "KB = 1 << (10 * (iota + 1))"),
                definition("MB", DefinitionKind::Constant, (7, 7), "MB"),
                definition(
                    "ErrClosed",
                    DefinitionKind::Constant,
                    (10, 12),
                    "ErrClosed = errors.New( \"closed\", )"
                ),
                definition("mu", DefinitionKind::Constant, (15, 15), "mu sync.Mutex"),
                definition("a", DefinitionKind::Constant, (16, 16), "a, b = 1, 2"),
                definition("f", DefinitionKind::Function, (19, 23), "func f()"),
                definition("inner", DefinitionKind::Class, (22, 22), "inner struct"),
            ]
        );
    }

    #[test]
    fn a_function_without_a_body_takes_its_whole_text_on_one_line() {
        let source = "\
package math

func archSqrt(
	x float64,
) float64
";

        let found = symbols(source);

        assert_eq!(
            found.definitions,
            [definition(
                "archSqrt",
                DefinitionKind::Function,
                (3, 5),
                "func archSqrt( x float64, ) float64"
            )]
        );
    }

    #[test]
    fn calls_method_calls_and_package_calls_are_references_by_their_last_name() {
        let source = "\
package main

func run(s *Server) {
	helper()
	s.Flush()
	fmt.Println(len(items))
	a.b.c.Deep()
	(handler)(x)
	func() {}()
}
";

        let found = symbols(source);

        assert_eq!(
            found.references,
            [
                reference(3, "Server", ReferenceKind::Type),
                reference(4, "helper", ReferenceKind::Call),
                reference(5, "Flush", ReferenceKind::Call),
                reference(6, "Println", ReferenceKind::Call),
                reference(6, "len", ReferenceKind::Call),
                reference(7, "Deep", ReferenceKind::Call),
                reference(8, "handler", ReferenceKind::Call),
            ]
        );
    }

    #[test]
    fn types_in_parameters_results_fields_literals_assertions_and_conversions_are_type_references()
    {
        let source = "\
package main

type Config struct {
	Addr    net.Addr
	Retries []Retry
	Store
}

func build(opts map[string]Option, ch <-chan *Event) (Config, error) {
	c := Config{Addr: &net.TCPAddr{}}
	b := []byte(name)
	v, ok := x.(Visitor)
	ids := Set[ID](m)
	return c, nil
}
";

        let found = symbols(source);

        assert_eq!(
            found.references,
            [
                reference(4, "Addr", ReferenceKind::Type),
                reference(5, "Retry", ReferenceKind::Type),
                reference(6, "Store", ReferenceKind::Type),
                reference(9, "Config", ReferenceKind::Type),
                reference(9, "Event", ReferenceKind::Type),
                reference(9, "Option", ReferenceKind::Type),
                reference(9, "error", ReferenceKind::Type),
                reference(9, "string", ReferenceKind::Type),
                reference(10, "Config", ReferenceKind::Type),
                reference(10, "TCPAddr", ReferenceKind::Type),
                reference(11, "byte", ReferenceKind::Type),
                reference(12, "Visitor", ReferenceKind::Type),
                reference(13, "ID", ReferenceKind::Type),
                reference(13, "Set", ReferenceKind::Type),
            ]
        );
    }

    #[test]
    fn a_name_used_twice_on_one_line_is_one_reference_and_a_call_wins() {
        let source = "package m\nfunc wrap(m Meters) Meters { return Meters(m) }\n";

        let found = symbols(source);

        assert_eq!(found.references, [reference(2, "Meters", ReferenceKind::Call)]);
    }

    #[test]
    fn imports_are_each_path_as_written_without_its_quotes() {
        let source = "\
package main

import \"fmt\"
import h \"net/http\"

import (
	\"context\"
	_ \"embed\"
	. \"math\"
	yaml `gopkg.in/yaml.v3`

	\"github.com/acme/app/internal/store\"
)
";

        let found = symbols(source);

        assert_eq!(
            found.imports,
            [
                import(3, "fmt"),
                import(4, "net/http"),
                import(7, "context"),
                import(8, "embed"),
                import(9, "math"),
                import(10, "gopkg.in/yaml.v3"),
                import(12, "github.com/acme/app/internal/store"),
            ]
        );
        assert_eq!(found.definitions, []);
        assert_eq!(found.references, []);
    }

    #[test]
    fn a_file_with_a_syntax_error_part_way_is_indexed_around_it() {
        let source = "\
package main

func before() int { return 1 }

func broken(a int {
\treturn a
}

type After struct{ n int }

func after() { before() }
";

        let found = symbols(source);

        assert_eq!(
            found.definitions,
            [
                definition("before", DefinitionKind::Function, (3, 3), "func before() int"),
                definition("broken", DefinitionKind::Function, (5, 7), "func broken(a int"),
                definition("After", DefinitionKind::Class, (9, 9), "After struct"),
                definition("after", DefinitionKind::Function, (11, 11), "func after()"),
            ]
        );
        assert_eq!(
            found.references,
            [
                reference(3, "int", ReferenceKind::Type),
                reference(5, "int", ReferenceKind::Type),
                reference(9, "int", ReferenceKind::Type),
                reference(11, "before", ReferenceKind::Call),
            ]
        );
    }

    /// `var Limit = f(f(…f(x)…))`, with `depth` calls inside the outermost.
    fn nested_calls(depth: usize) -> String {
        format!("package p\nvar Limit = f({}x{}\n", "f(".repeat(depth), ")".repeat(depth + 1))
    }

    #[test]
    fn calls_nested_very_deep_cost_time_in_proportion_to_their_depth() {
        let source = nested_calls(30_000);
        let started = Instant::now();

        // Generous, so the test measures the work rather than the deadline.
        let extraction =
            Extractor::new().extract(Language::Go, source.as_bytes(), Duration::from_secs(120));

        let elapsed = started.elapsed();
        let Ok(Extraction::Indexed(found)) = extraction else { panic!("{extraction:?}") };
        let signature = format!("Limit = {}", "f(".repeat(252));
        assert_eq!(signature.len(), 512);
        assert_eq!(
            found.definitions,
            [definition("Limit", DefinitionKind::Constant, (2, 2), &signature)]
        );
        assert_eq!(found.references, [reference(2, "f", ReferenceKind::Call)]);
        assert!(elapsed < Duration::from_secs(30), "took {elapsed:?}");
    }

    #[test]
    fn calls_nested_deeper_than_tree_sitter_queries_handle_stop_soon_after_the_time_limit() {
        let source = nested_calls(300_000);
        assert!(source.len() < 1024 * 1024);
        let started = Instant::now();

        let extraction = Extractor::new().extract(Language::Go, source.as_bytes(), TIME_LIMIT);

        let elapsed = started.elapsed();
        assert!(elapsed < TIME_LIMIT + Duration::from_secs(5), "took {elapsed:?}");
        assert!(matches!(extraction, Ok(Extraction::Indexed(_) | Extraction::TimedOut)));
    }
}
