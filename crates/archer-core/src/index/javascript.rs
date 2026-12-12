//! How the code index reads JavaScript, TypeScript and TSX. TypeScript's published tags query
//! only adds to JavaScript's, so the TypeScript grammars run both, its own first, as
//! tree-sitter-typescript's `tree-sitter.json` lists them.

use tree_sitter::Node;

use super::extract::{Deadline, TimedOut, push_import};
use super::language::Grammar;
use super::{DefinitionKind, Import, ReferenceKind};

pub(crate) static JAVASCRIPT: Grammar = Grammar {
    name: "javascript",
    indexer_version: 1,
    extensions: &["js", "mjs", "cjs", "jsx"],
    tree_sitter: || tree_sitter_javascript::LANGUAGE.into(),
    queries: &[
        CORRECTIONS,
        tree_sitter_javascript::TAGS_QUERY,
        ADDITIONS,
        JAVASCRIPT_ADDITIONS,
        IMPORTS,
    ],
    definitions: DEFINITIONS,
    references: REFERENCES,
    body_field: "body",
    imports,
};

pub(crate) static TYPESCRIPT: Grammar = Grammar {
    name: "typescript",
    indexer_version: 1,
    extensions: &["ts", "mts", "cts"],
    tree_sitter: || tree_sitter_typescript::LANGUAGE_TYPESCRIPT.into(),
    queries: TYPESCRIPT_QUERIES,
    definitions: DEFINITIONS,
    references: REFERENCES,
    body_field: "body",
    imports,
};

pub(crate) static TSX: Grammar = Grammar {
    name: "tsx",
    indexer_version: 1,
    extensions: &["tsx"],
    tree_sitter: || tree_sitter_typescript::LANGUAGE_TSX.into(),
    queries: TYPESCRIPT_QUERIES,
    definitions: DEFINITIONS,
    references: REFERENCES,
    body_field: "body",
    imports,
};

const TYPESCRIPT_QUERIES: &[&str] = &[
    CORRECTIONS,
    TYPESCRIPT_CORRECTIONS,
    tree_sitter_typescript::TAGS_QUERY,
    tree_sitter_javascript::TAGS_QUERY,
    ADDITIONS,
    TYPESCRIPT_ADDITIONS,
    IMPORTS,
    TYPESCRIPT_IMPORTS,
];

/// `@definition.constant` is left out: the published pattern takes `export default x = 1`
/// for a constant.
const DEFINITIONS: &[(&str, DefinitionKind)] = &[
    ("definition.function", DefinitionKind::Function),
    ("definition.method", DefinitionKind::Method),
    ("definition.class", DefinitionKind::Class),
    ("definition.interface", DefinitionKind::Interface),
    ("definition.type", DefinitionKind::Type),
    ("definition.module", DefinitionKind::Module),
];

/// `@reference.class` is left out: the published pattern names `new ns.X()` `ns.X`.
/// [`ADDITIONS`] names it `X`, as a call.
const REFERENCES: &[(&str, ReferenceKind)] =
    &[("reference.call", ReferenceKind::Call), ("reference.type", ReferenceKind::Type)];

/// Patterns that take precedence over the published tags queries. A function assigned to a
/// name has its body in the function, not in the assignment, so `@body` marks where its
/// signature stops: after `=>`, for an arrow function. A named function expression assigned to a name is defined once, by that
/// name. An exported class's lines include the decorators written before `export`.
const CORRECTIONS: &str = r"
(variable_declarator
    name: (identifier) @name
    value: [
        (arrow_function body: (_) @body)
        (function_expression body: (_) @body)
    ]) @definition.function

(assignment_expression
    left: [
        (identifier) @name
        (member_expression
            property: (property_identifier) @name)
    ]
    right: [
        (arrow_function body: (_) @body)
        (function_expression body: (_) @body)
    ]) @definition.function

(pair
    key: (property_identifier) @name
    value: [
        (arrow_function body: (_) @body)
        (function_expression body: (_) @body)
    ]) @definition.function

(variable_declarator
    value: (function_expression
        name: (identifier) @name) @not_a_definition)

(assignment_expression
    right: (function_expression
        name: (identifier) @name) @not_a_definition)

(pair
    value: (function_expression
        name: (identifier) @name) @not_a_definition)

(export_statement
    declaration: (class_declaration
        name: (_) @name) @definition.class) @span
";

/// An exported abstract class's lines include the decorators written before `export`.
const TYPESCRIPT_CORRECTIONS: &str = r"
(export_statement
    declaration: (abstract_class_declaration
        name: (_) @name) @definition.class) @span
";

/// What the published tags queries leave out, in every grammar: private methods, calls to
/// them, and `new X()` and `new ns.X()` as calls to `X`.
const ADDITIONS: &str = r"
(method_definition
    name: (private_property_identifier) @name) @definition.method

(call_expression
    function: (member_expression
        property: (private_property_identifier) @name)) @reference.call

(new_expression
    constructor: [
        (identifier) @name
        (member_expression
            property: (property_identifier) @name)
    ]) @reference.call
";

/// The class a JavaScript class extends, as a type.
const JAVASCRIPT_ADDITIONS: &str = r"
(class_heritage
    [
        (identifier) @name
        (member_expression
            property: (property_identifier) @name)
    ]) @reference.type
";

/// What TypeScript's published tags query leaves out: type aliases, enums and namespaces,
/// and type uses beyond a bare name in an annotation, including the class a class extends.
const TYPESCRIPT_ADDITIONS: &str = r"
(type_alias_declaration
    name: (type_identifier) @name) @definition.type

(enum_declaration
    name: (identifier) @name) @definition.type

(internal_module
    name: (identifier) @name) @definition.module

(extends_clause
    value: [
        (identifier) @name
        (member_expression
            property: (property_identifier) @name)
    ]) @reference.type

(type_identifier) @name @reference.type
";

/// `import … from "m"`, `import "m"`, `export … from "m"`, `require("m")` and `import("m")`.
const IMPORTS: &str = r#"
(import_statement
    source: (string) @import)

(export_statement
    source: (string) @import)

(call_expression
    function: (identifier) @_require
    arguments: (arguments
        .
        (string) @import)
    (#eq? @_require "require"))

(call_expression
    function: (import)
    arguments: (arguments
        .
        (string) @import))
"#;

/// `import x = require("m")`.
const TYPESCRIPT_IMPORTS: &str = r"
(import_require_clause
    source: (string) @import)
";

/// The module a string literal names, as written between its quotes.
fn imports(
    node: Node<'_>,
    source: &[u8],
    deadline: Deadline,
    imports: &mut Vec<Import>,
) -> Result<(), TimedOut> {
    deadline.check()?;
    let written = source.get(node.byte_range()).unwrap_or_default();
    let unquoted = match written {
        [open @ (b'"' | b'\''), inner @ .., close] if open == close => inner,
        other => other,
    };
    if !unquoted.is_empty() {
        push_import(imports, node, &String::from_utf8_lossy(unquoted));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use super::super::extract::{Extraction, Extractor, Rules, Symbols, least_times};
    use super::super::language::Language;
    use super::super::{Definition, Reference};
    use super::*;

    /// Longer than any test needs, so a loaded machine cannot time a file out.
    const LONG_ENOUGH: Duration = Duration::from_secs(600);

    fn symbols(language: Language, source: &str) -> Symbols {
        match Extractor::new().extract(language, source.as_bytes(), LONG_ENOUGH).expect("extract") {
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
    fn the_typescript_and_javascript_tags_queries_compile_together_for_each_grammar() {
        for language in [Language::JavaScript, Language::TypeScript, Language::Tsx] {
            assert!(Rules::of(language).is_ok(), "{language:?}");
        }
    }

    #[test]
    fn function_declarations_plain_async_generator_and_exported_are_functions() {
        let source = "\
function plain(a, b) {
  return a + b;
}
async function load(url) {}
function* ids() {}
async function* pages() {}
export function shared() {}
export default function main() {}
";

        let found = symbols(Language::JavaScript, source);

        assert_eq!(
            found.definitions,
            [
                definition("plain", DefinitionKind::Function, (1, 3), "function plain(a, b)"),
                definition("load", DefinitionKind::Function, (4, 4), "async function load(url)"),
                definition("ids", DefinitionKind::Function, (5, 5), "function* ids()"),
                definition("pages", DefinitionKind::Function, (6, 6), "async function* pages()"),
                definition("shared", DefinitionKind::Function, (7, 7), "function shared()"),
                definition("main", DefinitionKind::Function, (8, 8), "function main()"),
            ]
        );
    }

    #[test]
    fn a_function_assigned_to_a_name_is_a_function_whose_signature_stops_at_its_body() {
        let source = "\
export const handle = async (request, response) => {
  respond(response);
};
const double = (x) =>
  x * 2;
var legacy = function (x) { return x; };
let first = () => 1, second = function () {};
module.exports.run = function (event) {
  return event;
};
exports.other = async () => {};
const api = {
  get: (id) => fetch(id),
  post(id) {},
};
const notAFunction = 42;
";

        let found = symbols(Language::JavaScript, source);

        assert_eq!(
            found.definitions,
            [
                definition(
                    "handle",
                    DefinitionKind::Function,
                    (1, 3),
                    "handle = async (request, response) =>"
                ),
                definition("double", DefinitionKind::Function, (4, 5), "double = (x) =>"),
                definition("legacy", DefinitionKind::Function, (6, 6), "legacy = function (x)"),
                definition("first", DefinitionKind::Function, (7, 7), "first = () =>"),
                definition("second", DefinitionKind::Function, (7, 7), "second = function ()"),
                definition(
                    "run",
                    DefinitionKind::Function,
                    (8, 10),
                    "module.exports.run = function (event)"
                ),
                definition(
                    "other",
                    DefinitionKind::Function,
                    (11, 11),
                    "exports.other = async () =>"
                ),
                definition("get", DefinitionKind::Function, (13, 13), "get: (id) =>"),
                definition("post", DefinitionKind::Method, (14, 14), "post(id)"),
            ]
        );
    }

    #[test]
    fn a_comment_before_an_assigned_functions_body_is_left_out_of_its_signature() {
        let source = "const f = (a) => // why\n  a;\nconst g = function () /* why */ {};\n";

        let found = symbols(Language::JavaScript, source);

        assert_eq!(
            found.definitions,
            [
                definition("f", DefinitionKind::Function, (1, 2), "f = (a) =>"),
                definition("g", DefinitionKind::Function, (3, 3), "g = function ()"),
            ]
        );
    }

    #[test]
    fn a_named_function_expression_assigned_to_a_name_is_defined_once_by_that_name() {
        let source = "\
const outer = function inner() {};
exports.run = function run() {};
const api = { get: function fetch() {} };
";

        let found = symbols(Language::JavaScript, source);

        assert_eq!(
            found.definitions,
            [
                definition("outer", DefinitionKind::Function, (1, 1), "outer = function inner()"),
                definition("run", DefinitionKind::Function, (2, 2), "exports.run = function run()"),
                definition("get", DefinitionKind::Function, (3, 3), "get: function fetch()"),
            ]
        );
    }

    #[test]
    fn classes_and_their_methods_getters_setters_static_and_private_are_definitions() {
        let source = "\
export default class Account extends Base {
  constructor(owner) {
    super(owner);
  }
  get balance() { return this.#total; }
  set balance(value) {}
  static open(owner) {}
  async #audit() {}
}
const Anonymous = class Named {};
";

        let found = symbols(Language::JavaScript, source);

        assert_eq!(
            found.definitions,
            [
                definition("Account", DefinitionKind::Class, (1, 9), "class Account extends Base"),
                definition("balance", DefinitionKind::Method, (5, 5), "get balance()"),
                definition("balance", DefinitionKind::Method, (6, 6), "set balance(value)"),
                definition("open", DefinitionKind::Method, (7, 7), "static open(owner)"),
                definition("#audit", DefinitionKind::Method, (8, 8), "async #audit()"),
                definition("Named", DefinitionKind::Class, (10, 10), "class Named"),
            ]
        );
        assert_eq!(found.references, [reference(1, "Base", ReferenceKind::Type)]);
    }

    #[test]
    fn definitions_nested_in_functions_classes_and_methods_are_all_found() {
        let source = "\
function outer(a) {
  const inner = (b) => {
    class Local {
      run() {
        return function named() {};
      }
    }
    return new Local();
  };
  return inner;
}
";

        let found = symbols(Language::JavaScript, source);

        assert_eq!(
            found.definitions,
            [
                definition("outer", DefinitionKind::Function, (1, 11), "function outer(a)"),
                definition("inner", DefinitionKind::Function, (2, 9), "inner = (b) =>"),
                definition("Local", DefinitionKind::Class, (3, 7), "class Local"),
                definition("run", DefinitionKind::Method, (4, 6), "run()"),
                definition("named", DefinitionKind::Function, (5, 5), "function named()"),
            ]
        );
        assert_eq!(found.references, [reference(8, "Local", ReferenceKind::Call)]);
    }

    #[test]
    fn calls_method_calls_and_new_are_calls_to_the_last_name() {
        let source = "\
function run(store) {
  helper();
  store.flush();
  a.b.c.deep(1);
  items.map(f).filter(g);
  maybe?.call();
  this.#secret();
  new Store();
  new pg.Pool();
  require(\"fs\");
}
";

        let found = symbols(Language::JavaScript, source);

        assert_eq!(
            found.references,
            [
                reference(2, "helper", ReferenceKind::Call),
                reference(3, "flush", ReferenceKind::Call),
                reference(4, "deep", ReferenceKind::Call),
                reference(5, "filter", ReferenceKind::Call),
                reference(5, "map", ReferenceKind::Call),
                reference(6, "call", ReferenceKind::Call),
                reference(7, "#secret", ReferenceKind::Call),
                reference(8, "Store", ReferenceKind::Call),
                reference(9, "Pool", ReferenceKind::Call),
            ]
        );
    }

    #[test]
    fn a_name_used_twice_on_one_line_is_one_reference_and_a_call_wins() {
        let source = "\
class Meters extends Unit {}
const m = new Meters(Meters(1));
";

        let found = symbols(Language::JavaScript, source);

        assert_eq!(
            found.references,
            [
                reference(1, "Unit", ReferenceKind::Type),
                reference(2, "Meters", ReferenceKind::Call)
            ]
        );
    }

    #[test]
    fn every_import_form_gives_the_module_as_written() {
        let source = "\
import fs from \"fs\";
import { a, b as c } from './local';
import * as all from \"../parent/mod.js\";
import \"./side-effect.css\";
export * from \"./reexport\";
export { d } from '@scope/pkg';
const lib = require(\"lib\");
const lazy = await import('./lazy');
require(name);
import(`./${name}`);
export { e };
";

        let found = symbols(Language::JavaScript, source);

        assert_eq!(
            found.imports,
            [
                import(1, "fs"),
                import(2, "./local"),
                import(3, "../parent/mod.js"),
                import(4, "./side-effect.css"),
                import(5, "./reexport"),
                import(6, "@scope/pkg"),
                import(7, "lib"),
                import(8, "./lazy"),
            ]
        );
    }

    #[test]
    fn a_javascript_file_with_a_syntax_error_part_way_is_indexed_around_it() {
        let source = "\
function before() { return 1; }

function broken( {
  let x = ;

class After { method() {} }

function after() { before(); }
";

        let found = symbols(Language::JavaScript, source);

        assert_eq!(
            found.definitions,
            [
                definition("before", DefinitionKind::Function, (1, 1), "function before()"),
                definition("After", DefinitionKind::Class, (6, 6), "class After"),
                definition("method", DefinitionKind::Method, (6, 6), "method()"),
                definition("after", DefinitionKind::Function, (8, 8), "function after()"),
            ]
        );
        assert_eq!(found.references, [reference(8, "before", ReferenceKind::Call)]);
    }

    #[test]
    fn interfaces_type_aliases_enums_namespaces_and_their_members_are_definitions() {
        let source = "\
export interface Shape extends Named<string> {
  area(): number;
  readonly sides: number;
}
type Id = string | number;
export enum Color { Red, Green }
const enum Flag { On }
namespace Geometry {
  export function scale(s: Shape): Shape { return s; }
}
";

        let found = symbols(Language::TypeScript, source);

        assert_eq!(
            found.definitions,
            [
                definition(
                    "Shape",
                    DefinitionKind::Interface,
                    (1, 4),
                    "interface Shape extends Named<string>"
                ),
                definition("area", DefinitionKind::Method, (2, 2), "area(): number"),
                definition("Id", DefinitionKind::Type, (5, 5), "type Id = string | number;"),
                definition("Color", DefinitionKind::Type, (6, 6), "enum Color"),
                definition("Flag", DefinitionKind::Type, (7, 7), "const enum Flag"),
                definition("Geometry", DefinitionKind::Module, (8, 10), "namespace Geometry"),
                definition(
                    "scale",
                    DefinitionKind::Function,
                    (9, 9),
                    "function scale(s: Shape): Shape"
                ),
            ]
        );
    }

    #[test]
    fn a_typescript_declaration_without_a_body_takes_its_whole_text_on_one_line() {
        let source = "\
declare function parse(
  text: string,
): Node;
function overload(a: string): void;
function overload(a: unknown) {}
export type Handler =
  (event: Event) => void;
abstract class Base {
  protected abstract draw(
    ctx: Context,
  ): void;
}
";

        let found = symbols(Language::TypeScript, source);

        assert_eq!(
            found.definitions,
            [
                definition(
                    "parse",
                    DefinitionKind::Function,
                    (1, 3),
                    "function parse( text: string, ): Node;"
                ),
                definition(
                    "overload",
                    DefinitionKind::Function,
                    (4, 4),
                    "function overload(a: string): void;"
                ),
                definition(
                    "overload",
                    DefinitionKind::Function,
                    (5, 5),
                    "function overload(a: unknown)"
                ),
                definition(
                    "Handler",
                    DefinitionKind::Type,
                    (6, 7),
                    "type Handler = (event: Event) => void;"
                ),
                definition("Base", DefinitionKind::Class, (8, 12), "abstract class Base"),
                definition(
                    "draw",
                    DefinitionKind::Method,
                    (9, 11),
                    "protected abstract draw( ctx: Context, ): void"
                ),
            ]
        );
    }

    #[test]
    fn a_decorated_exported_generic_class_and_its_type_uses_are_indexed() {
        let source = "\
@Component({ selector: \"app\" })
export class Panel<T> extends Base<T> implements Shape, ui.Widget<Props> {
  @Input() title: string;
  @Get(\":id\")
  async load(id: Id): Promise<Item[]> {
    return fetchAll<Item>(id);
  }
}
export const make = <T,>(value: T): Box<T> => new Box(value);
@Injectable()
export abstract class Repository {
  abstract find(id: Id): Item;
}
";

        let found = symbols(Language::TypeScript, source);

        assert_eq!(
            found.definitions,
            [
                definition(
                    "Panel",
                    DefinitionKind::Class,
                    (1, 8),
                    "class Panel<T> extends Base<T> implements Shape, ui.Widget<Props>"
                ),
                definition(
                    "load",
                    DefinitionKind::Method,
                    (5, 7),
                    "async load(id: Id): Promise<Item[]>"
                ),
                definition(
                    "make",
                    DefinitionKind::Function,
                    (9, 9),
                    "make = <T,>(value: T): Box<T> =>"
                ),
                definition(
                    "Repository",
                    DefinitionKind::Class,
                    (10, 13),
                    "abstract class Repository"
                ),
                definition("find", DefinitionKind::Method, (12, 12), "abstract find(id: Id): Item"),
            ]
        );
        assert_eq!(
            found.references,
            [
                reference(1, "Component", ReferenceKind::Call),
                reference(2, "Base", ReferenceKind::Type),
                reference(2, "Props", ReferenceKind::Type),
                reference(2, "Shape", ReferenceKind::Type),
                reference(2, "T", ReferenceKind::Type),
                reference(2, "Widget", ReferenceKind::Type),
                reference(3, "Input", ReferenceKind::Call),
                reference(4, "Get", ReferenceKind::Call),
                reference(5, "Id", ReferenceKind::Type),
                reference(5, "Item", ReferenceKind::Type),
                reference(5, "Promise", ReferenceKind::Type),
                reference(6, "Item", ReferenceKind::Type),
                reference(6, "fetchAll", ReferenceKind::Call),
                reference(9, "Box", ReferenceKind::Call),
                reference(9, "T", ReferenceKind::Type),
                reference(10, "Injectable", ReferenceKind::Call),
                reference(12, "Id", ReferenceKind::Type),
                reference(12, "Item", ReferenceKind::Type),
            ]
        );
    }

    #[test]
    fn typescript_import_forms_include_import_equals_require_and_type_only_imports() {
        let source = "\
import type { Config } from \"./config\";
import fs = require(\"fs\");
import { type A, b } from '../shared';
export type { C } from \"./types\";
import \"reflect-metadata\";
const lazy = import(\"./lazy\");
";

        let found = symbols(Language::TypeScript, source);

        assert_eq!(
            found.imports,
            [
                import(1, "./config"),
                import(2, "fs"),
                import(3, "../shared"),
                import(4, "./types"),
                import(5, "reflect-metadata"),
                import(6, "./lazy"),
            ]
        );
    }

    #[test]
    fn a_typescript_file_with_a_syntax_error_part_way_is_indexed_around_it() {
        let source = "\
interface Before { id: number }

function broken(a: number {
  let x: = ;

type After = Before[];

export function after(): After { return []; }
";

        let found = symbols(Language::TypeScript, source);

        assert_eq!(
            found.definitions,
            [
                definition("Before", DefinitionKind::Interface, (1, 1), "interface Before"),
                definition("broken", DefinitionKind::Function, (3, 8), "function broken(a: number"),
                definition("After", DefinitionKind::Type, (6, 6), "type After = Before[];"),
                definition("after", DefinitionKind::Function, (8, 8), "function after(): After"),
            ]
        );
    }

    #[test]
    fn tsx_shares_the_typescript_rules_and_parses_jsx() {
        let source = "\
import { useState } from \"react\";
interface Props { label: string }
export function Button({ label }: Props): JSX.Element {
  const [count, setCount] = useState<number>(0);
  const onClick = () => setCount(count + 1);
  return <button onClick={onClick}>{label}</button>;
}
";

        let found = symbols(Language::Tsx, source);

        assert_eq!(
            found.definitions,
            [
                definition("Props", DefinitionKind::Interface, (2, 2), "interface Props"),
                definition(
                    "Button",
                    DefinitionKind::Function,
                    (3, 7),
                    "function Button({ label }: Props): JSX.Element"
                ),
                definition("onClick", DefinitionKind::Function, (5, 5), "onClick = () =>"),
            ]
        );
        assert_eq!(
            found.references,
            [
                reference(3, "Element", ReferenceKind::Type),
                reference(3, "Props", ReferenceKind::Type),
                reference(4, "useState", ReferenceKind::Call),
                reference(5, "setCount", ReferenceKind::Call),
            ]
        );
        assert_eq!(found.imports, [import(1, "react")]);
    }

    /// `function f() { function f() { … } }`, `depth` functions deep.
    fn nested_functions(depth: usize) -> String {
        format!("{}{}\n", "function f() { ".repeat(depth), "}".repeat(depth))
    }

    #[test]
    fn functions_nested_very_deep_cost_time_in_proportion_to_their_depth() {
        let source = nested_functions(20_000);

        let found = symbols(Language::JavaScript, &source);
        let (large, small) =
            least_times(Language::JavaScript, &source, &nested_functions(2_500), 8);

        assert_eq!(found.definitions.len(), 20_000);
        assert_eq!(
            found.definitions[0],
            definition("f", DefinitionKind::Function, (1, 1), "function f()")
        );
        assert!(
            large < small * 3,
            "one file 8 times as deep took {large:?}, 8 shallow ones {small:?}"
        );
    }

    /// The published pattern for a function assigned in a `const` keeps a query state open for
    /// every enclosing `const`, so this costs time in the square of the depth. The deadline
    /// bounds it.
    #[test]
    fn arrow_functions_nested_very_deep_in_consts_stop_soon_after_the_time_limit() {
        let depth = 40_000;
        let source = format!("{}{}\n", "const f = () => { ".repeat(depth), "};".repeat(depth));
        assert!(source.len() < 1024 * 1024);
        let limit = Duration::from_secs(1);
        let started = Instant::now();

        let extraction = Extractor::new().extract(Language::TypeScript, source.as_bytes(), limit);

        let elapsed = started.elapsed();
        assert_eq!(extraction.expect("extract"), Extraction::TimedOut);
        assert!(elapsed < limit + Duration::from_secs(10), "took {elapsed:?}");
    }
}
