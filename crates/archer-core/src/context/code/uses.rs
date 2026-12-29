//! Judging from the text of a line that holds a changed symbol's name how likely it is to
//! mean that symbol.
//!
//! The index and `git grep` find uses by name alone. Text cannot settle which symbol a name
//! means, because of aliases, re-exports and traits, so a line is only ranked by it. Lines
//! that do nothing but import the name are the exception: they are no uses, and left out.

use std::borrow::Cow;
use std::collections::BTreeMap;

use super::ChangedSymbol;
use super::sites::{Site, SiteReader};
use crate::index::{DefinitionKind, Import, IndexError, IndexedTree, Language};
use crate::store::Store;

const RUST_STANDARD_CRATES: [&str; 3] = ["alloc", "core", "std"];
/// Objects of JavaScript itself, whose members are functions.
const JAVASCRIPT_GLOBALS: [&str; 10] = [
    "Array", "Date", "JSON", "Math", "Number", "Object", "Promise", "Reflect", "String", "console",
];

/// What the text of a line says about whether it means the changed symbol, best first.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum Meaning {
    /// It qualifies the name with the symbol's own type or module.
    TheSymbol,
    Unknown,
    /// It qualifies the name with what seems to be another type or module.
    SeemsAnother,
}

/// A changed symbol, as the lines that hold its name are compared with it.
pub(super) struct Named<'a> {
    name: &'a str,
    language: Language,
    place: Place<'a>,
}

/// Where a symbol is defined, which decides what qualifies its name.
enum Place<'a> {
    RustModule(&'a str),
    RustImpl {
        implemented: String,
        of_trait: Option<String>,
    },
    /// In the Go package of this folder, the root's being empty.
    GoPackage(&'a str),
    PythonModule {
        name: &'a str,
        path: &'a str,
    },
    JavaScriptModule(&'a str),
    Unknown,
}

impl<'a> Named<'a> {
    /// `symbol`, defined in the file at `path` of the tree of `reader`. `None` in a language
    /// the index does not read.
    pub(super) fn new(
        symbol: &'a ChangedSymbol,
        path: &'a str,
        reader: &mut SiteReader<'_>,
    ) -> Option<Self> {
        let language = family(Language::of_path(path)?);
        let name = module_name(path);
        let place = match language {
            Language::Rust => rust_place(symbol, path, reader),
            Language::Go => Place::GoPackage(super::folder_of(path)),
            Language::Python => Place::PythonModule { name, path },
            _ => Place::JavaScriptModule(name),
        };
        Some(Named { name: &symbol.name, language, place })
    }

    fn meaning(&self, content: &[Cow<'_, str>], number: u32, imports: &[Import]) -> Meaning {
        let Some(line) = line_at(content, number) else { return Meaning::Unknown };
        let judged = before_each_mention(line, self.name).map(|before| match &self.place {
            Place::RustModule(module) => {
                rust_path(before).map_or(Meaning::Unknown, |path| path.of_module(module, imports))
            }
            Place::RustImpl { implemented, of_trait } => {
                rust_path(before).map_or(Meaning::Unknown, |path| {
                    let here = impl_around(content, number).map(|around| around.implemented);
                    path.of_type(implemented, of_trait.as_deref(), here, imports)
                })
            }
            Place::GoPackage(folder) => go_meaning(before, folder, imports),
            Place::PythonModule { name, path } => python_meaning(before, name, path, imports),
            Place::JavaScriptModule(module) => javascript_meaning(before, module),
            Place::Unknown => Meaning::Unknown,
        });
        judged.min().unwrap_or(Meaning::Unknown)
    }
}

fn rust_place<'a>(symbol: &ChangedSymbol, path: &'a str, reader: &mut SiteReader<'_>) -> Place<'a> {
    // A constant or a type alias may also be an item of an `impl` or a trait.
    let may_be_associated = matches!(
        symbol.kind,
        DefinitionKind::Method | DefinitionKind::Constant | DefinitionKind::Type
    );
    if !may_be_associated {
        return Place::RustModule(module_name(path));
    }
    let first = *symbol.lines.start();
    let Some(content) = reader.text_lines(path) else { return Place::Unknown };
    match impl_around(&content, first) {
        Some(Impl { implemented, of_trait }) => Place::RustImpl {
            implemented: implemented.to_owned(),
            of_trait: of_trait.map(str::to_owned),
        },
        None if line_at(&content, first).is_some_and(|line| indentation(line) == 0) => {
            Place::RustModule(module_name(path))
        }
        None => Place::Unknown,
    }
}

/// `sites` with what their lines say of the symbol `named`, or `None` for one the index knows
/// too little of. With `leaving_out_imports`, without the lines that only import the name.
pub(super) fn judged(
    store: &Store,
    head: &IndexedTree,
    reader: &mut SiteReader<'_>,
    named: Option<&Named<'_>>,
    sites: Vec<Site>,
    leaving_out_imports: bool,
) -> Result<Vec<Site>, IndexError> {
    if named.is_none() && !leaving_out_imports {
        return Ok(sites);
    }
    let mut by_path: BTreeMap<String, Vec<Site>> = BTreeMap::new();
    for site in sites {
        by_path.entry(site.path.clone()).or_default().push(site);
    }
    let mut judged = Vec::new();
    for (path, mut sites) in by_path {
        if let Some(language) = Language::of_path(&path)
            && let Some(content) = reader.text_lines(&path)
        {
            let imports = head.imports_of(store, &path)?;
            if leaving_out_imports {
                sites.retain(|site| !only_imports(&content, site.line, &imports));
            }
            if let Some(named) = named.filter(|named| named.language == family(language)) {
                for site in &mut sites {
                    site.meaning = named.meaning(&content, site.line, &imports);
                }
            }
        }
        judged.append(&mut sites);
    }
    Ok(judged)
}

/// Whether the line `number` does nothing but import names, giving none of them another.
fn only_imports(content: &[Cow<'_, str>], number: u32, imports: &[Import]) -> bool {
    let Some(line) = line_at(content, number) else { return false };
    let line = line.trim().trim_end_matches(';');
    if line.contains(" as ") || line.contains(';') {
        return false;
    }
    let lists_names = line.chars().all(|c| is_word(c) || " ,:{}".contains(c));
    if imports.iter().any(|import| import.line == number) {
        return lists_names || is_import_statement(line);
    }
    // JavaScript's `import {`, its names on lines of their own, and `} from "module"`, which
    // is the line the index records.
    let Some(end) = imports.iter().map(|import| import.line).find(|line| *line > number) else {
        return false;
    };
    let closes = line_at(content, end)
        .and_then(|line| line.trim_start().strip_prefix('}'))
        .is_some_and(|rest| rest.trim_start().starts_with("from"));
    lists_names
        && closes
        && (number..end)
            .filter_map(|between| line_at(content, between))
            .all(|between| !between.contains(['{', '}']))
}

fn is_import_statement(line: &str) -> bool {
    let requires = |line: &str| {
        let bound = ["const ", "let ", "var "].iter().find_map(|word| line.strip_prefix(word));
        bound
            .filter(|bound| bound.starts_with('{'))
            .and_then(|bound| bound.split_once("} = require("))
            .is_some_and(|(_, module)| module.find(')') == Some(module.len() - 1))
    };
    ["import ", "import{", "from ", "use "].iter().any(|word| line.starts_with(word))
        || (line.starts_with("pub") && line.contains(" use "))
        || (line.starts_with("export") && line.contains(" from "))
        || requires(line)
}

/// The path that ends with `::` before a name, as in `http::Server::new`.
struct RustPath<'l> {
    root: &'l str,
    /// The last name before the one it leads to.
    qualifier: &'l str,
}

fn rust_path(before: &str) -> Option<RustPath<'_>> {
    let path = before.strip_suffix("::")?;
    let start = path.trim_end_matches(|c| is_word(c) || c == ':').len();
    let path = path[start..].trim_start_matches(':');
    let (root, qualifier) = (path.split("::").next()?, path.rsplit("::").next()?);
    (!qualifier.is_empty()).then_some(RustPath { root, qualifier })
}

impl RustPath<'_> {
    fn of_module(&self, module: &str, imports: &[Import]) -> Meaning {
        if self.is_standard(imports) || self.qualifier.starts_with(char::is_uppercase) {
            Meaning::SeemsAnother
        } else if self.qualifier == module {
            Meaning::TheSymbol
        } else {
            Meaning::Unknown
        }
    }

    /// For an item of an `impl` of `implemented`, on a line in an `impl` of `here`.
    fn of_type(
        &self,
        implemented: &str,
        of_trait: Option<&str>,
        here: Option<&str>,
        imports: &[Import],
    ) -> Meaning {
        if of_trait == Some(self.qualifier) {
            return Meaning::Unknown;
        }
        let qualifier = if self.qualifier == "Self" { here } else { Some(self.qualifier) };
        match qualifier {
            None => Meaning::Unknown,
            Some(name) if name == implemented && !self.is_standard(imports) => Meaning::TheSymbol,
            Some(_) => Meaning::SeemsAnother,
        }
    }

    /// Whether it starts at a crate of the standard library, or at a name imported from one.
    fn is_standard(&self, imports: &[Import]) -> bool {
        RUST_STANDARD_CRATES.contains(&self.root)
            || imports.iter().any(|import| {
                let path = import.module.trim_start_matches(':');
                path.split("::").next().is_some_and(|root| RUST_STANDARD_CRATES.contains(&root))
                    && path.rsplit("::").next() == Some(self.root)
            })
    }
}

/// `folder` holds the package that defines the name, which other packages name by the last
/// part of its import path, usually that of its folder.
fn go_meaning(before: &str, folder: &str, imports: &[Import]) -> Meaning {
    let last = |path: &str| path.rsplit('/').next().map(str::to_owned);
    let Some(package) = receiver(before) else { return Meaning::Unknown };
    let Some(import) =
        imports.iter().find(|import| last(&import.module).as_deref() == Some(package))
    else {
        return Meaning::Unknown;
    };
    if last(folder).as_deref() == Some(package) {
        Meaning::TheSymbol
    } else if folder.is_empty() && import.module.contains('.') {
        // The package at the root is named by the module, which no folder names.
        Meaning::Unknown
    } else {
        Meaning::SeemsAnother
    }
}

fn python_meaning(before: &str, module: &str, path: &str, imports: &[Import]) -> Meaning {
    let Some(name) = receiver(before) else { return Meaning::Unknown };
    if name == module {
        return Meaning::TheSymbol;
    }
    // A module of the same package may re-export the name.
    let is_of_another_package =
        |import: &Import| {
            import.module.rsplit('.').next() == Some(name)
                && import.module.split('.').next().is_some_and(|root| {
                    !root.is_empty() && !path.split('/').any(|part| part == root)
                })
        };
    let may_rename_the_module =
        imports.iter().any(|import| import.module.rsplit('.').next() == Some(module));
    if !may_rename_the_module && imports.iter().any(is_of_another_package) {
        Meaning::SeemsAnother
    } else {
        Meaning::Unknown
    }
}

fn javascript_meaning(before: &str, module: &str) -> Meaning {
    match receiver(before) {
        Some(name) if name == module => Meaning::TheSymbol,
        Some(name) if JAVASCRIPT_GLOBALS.contains(&name) => Meaning::SeemsAnother,
        _ => Meaning::Unknown,
    }
}

/// The language whose rules for qualifying names a file follows.
fn family(language: Language) -> Language {
    match language {
        Language::TypeScript | Language::Tsx => Language::JavaScript,
        other => other,
    }
}

/// The name of the module in the file at `path`: that of the file, or of its folder for the
/// file that stands for the folder.
fn module_name(path: &str) -> &str {
    let file = path.rsplit('/').next().unwrap_or(path);
    let name = file.split('.').next().unwrap_or(file);
    if ["__init__", "index", "mod"].contains(&name) {
        let folder = super::folder_of(path);
        folder.rsplit('/').next().unwrap_or(folder)
    } else {
        name
    }
}

/// What stands on `line` before each mention of `name` as a whole word.
fn before_each_mention<'l>(line: &'l str, name: &str) -> impl Iterator<Item = &'l str> {
    line.match_indices(name)
        .filter(|(at, found)| {
            !line[..*at].ends_with(is_word) && !line[at + found.len()..].starts_with(is_word)
        })
        .map(|(at, _)| &line[..at])
}

/// The name before the dot that `before` ends with, when nothing qualifies it in turn.
fn receiver(before: &str) -> Option<&str> {
    let before = before.strip_suffix('.')?;
    let start = before.trim_end_matches(is_word).len();
    let name = &before[start..];
    (!name.is_empty() && !before[..start].ends_with(['.', '$', '#'])).then_some(name)
}

fn is_word(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

fn line_at<'c>(content: &'c [Cow<'_, str>], number: u32) -> Option<&'c str> {
    content.get(usize::try_from(number.checked_sub(1)?).ok()?).map(AsRef::as_ref)
}

fn indentation(line: &str) -> usize {
    line.len() - line.trim_start().len()
}

/// The header of a Rust `impl` block.
#[derive(Debug, PartialEq, Eq)]
struct Impl<'c> {
    /// The name of the type.
    implemented: &'c str,
    /// The name of the trait, if it is of one.
    of_trait: Option<&'c str>,
}

/// The `impl` block on or around the line `number`, by indentation, or `None` when the line
/// that opens the block does not hold the whole header of one.
fn impl_around<'c>(content: &'c [Cow<'_, str>], number: u32) -> Option<Impl<'c>> {
    let line = line_at(content, number)?;
    if let Some(found) = line.split_inclusive('{').next().and_then(impl_header) {
        return Some(found);
    }
    let mut depth = indentation(line);
    for above in (1..number).rev() {
        if depth == 0 {
            return None;
        }
        let line = line_at(content, above)?;
        if indentation(line) >= depth || !line.contains(char::is_alphanumeric) {
            continue;
        }
        if let Some(found) = impl_header(line) {
            return Some(found);
        }
        depth = indentation(line);
    }
    None
}

/// The `impl` of `Server` in `impl<T> Handler<T> for http::Server<T> {`. `None` for one of a
/// type parameter, which stands for many types, or of a trait object.
fn impl_header(line: &str) -> Option<Impl<'_>> {
    let line = line.trim();
    let header = line.strip_prefix("unsafe ").unwrap_or(line);
    let header = header.strip_prefix("impl")?.strip_suffix('{')?;
    let (generics, after_generics) = if header.starts_with('<') {
        let mut open = 0_usize;
        let end = header.char_indices().find_map(|(at, c)| {
            match c {
                '<' => open += 1,
                '>' if !header[..at].ends_with('-') => open -= 1,
                _ => {}
            }
            (open == 0).then_some(at + 1)
        })?;
        header.split_at(end)
    } else {
        ("", header)
    };
    if !after_generics.starts_with(' ') {
        return None;
    }
    let (of_trait, implemented) = match after_generics.split_once(" for ") {
        Some((of_trait, implemented)) => (last_name(of_trait), last_name(implemented)?),
        None => (None, last_name(after_generics)?),
    };
    let names_one_type =
        implemented != "dyn" && before_each_mention(generics, implemented).next().is_none();
    names_one_type.then_some(Impl { implemented, of_trait })
}

/// `Server` in `http::Server<T>`.
fn last_name(path: &str) -> Option<&str> {
    let path = path.trim_start().split(['<', ' ']).next()?;
    path.rsplit("::").next().filter(|name| !name.is_empty() && name.chars().all(is_word))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_type_of_an_impl_block_is_read_from_its_one_line_header() {
        for (header, found) in [
            ("impl Server {", Some(("Server", None))),
            ("unsafe impl Send for Server {", Some(("Server", Some("Send")))),
            ("impl<T: Fn() -> u32> Handler<T> for http::Server<T> {", {
                Some(("Server", Some("Handler")))
            }),
            ("impl<'a> Iterator for Lines<'a> {", Some(("Lines", Some("Iterator")))),
            ("impl<T: Job> Run for T {", None),
            ("impl dyn Handler {", None),
            ("impl Handler", None),
            ("trait Handler {", None),
            ("implement(Server) {", None),
        ] {
            let expected = found.map(|(implemented, of_trait)| Impl { implemented, of_trait });
            assert_eq!(impl_header(header), expected, "{header}");
        }
    }

    #[test]
    fn only_a_whole_word_is_a_mention() {
        let before: Vec<&str> = before_each_mention("a::new(renew, new_x, new)", "new").collect();

        assert_eq!(before, ["a::", "a::new(renew, new_x, "]);
    }

    #[test]
    fn a_line_only_imports_when_it_can_use_nothing() {
        for (line, only_imports_it) in [
            ("import { verify } from './auth';", true),
            ("from auth import verify", true),
            ("use crate::auth::{verify, sign};", true),
            ("pub(crate) use auth::verify;", true),
            ("export { verify } from './auth';", true),
            ("const { verify } = require('./auth');", true),
            ("    verify,", true),
            ("from auth import verify as check", false),
            ("module.exports.handler = require('./auth').verify;", false),
            ("const { handler } = require('./auth').verify;", false),
            ("export const lazy = () => import('./auth').then((m) => m.verify);", false),
            ("import('./auth').then((m) => m.verify);", false),
            ("import auth; auth.verify(1)", false),
        ] {
            let import = Import { module: "auth".to_owned(), line: 1 };

            assert_eq!(only_imports(&[line.into()], 1, &[import]), only_imports_it, "{line}");
        }
    }
}
