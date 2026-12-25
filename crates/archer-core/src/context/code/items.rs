//! The items of the code sources, made for each model call from the piece of the diff it
//! reviews.
//!
//! A change can be split over several calls, so what a call needs depends on its piece: the
//! symbols, callers and definitions of that piece, and none of the code the piece already
//! shows. What the index and git say about the whole change is therefore kept as facts tied
//! to lines, and becomes items only once the pieces are known.

use std::collections::{BTreeMap, HashSet};
use std::fmt::Write as _;
use std::ops::RangeInclusive;

use super::sites::MAX_SITES;
use super::{LeftOut, MAX_DEFINITIONS_PER_FILE, MAX_DEFINITIONS_PER_NAME, Nearness};
use crate::context::item::{FIRST_CALLERS, Item, Source};
use crate::diff::{FileDiff, Hunk, LineKind, escape_for_prompt, escape_path};

/// What separates the number of a line of code from its content.
const NUMBER_SEPARATOR: &str = "  \t";

/// What the code sources say about a change.
#[derive(Debug, Clone, Default)]
pub(crate) struct CodeItems {
    /// In the order of the changed files, as are `callers` and `definitions`.
    pub(super) symbols: Vec<FileSymbols>,
    pub(super) callers: Vec<Callers>,
    pub(super) definitions: Vec<FileDefinitions>,
}

/// Lines of a changed file on one side of the change.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct ChangedLines {
    pub(super) side: Side,
    pub(super) lines: RangeInclusive<u32>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Side {
    Old,
    New,
}

/// The changed symbols of one changed file.
#[derive(Debug, Clone)]
pub(super) struct FileSymbols {
    /// The changed file.
    pub(super) path: String,
    /// Where each symbol listed is, and the lines that describe it.
    pub(super) listed: Vec<(ChangedLines, String)>,
    /// Where each symbol past the file's cap is.
    pub(super) unlisted: Vec<ChangedLines>,
}

/// The places that may use one changed symbol.
#[derive(Debug, Clone)]
pub(super) struct Callers {
    pub(super) name: String,
    /// The changed file that defines it.
    pub(super) home: String,
    /// Where it is there, or `None` when that is not known.
    pub(super) defined_on: Option<ChangedLines>,
    pub(super) found: FoundBy,
    /// The best first: every one in the diff, and as many outside it as a call can show.
    pub(super) sites: Vec<CallSite>,
    /// How many more there are, all outside the diff.
    pub(super) others: usize,
    /// Whether there may be more than `others`.
    pub(super) cut: bool,
}

/// What found the callers of a symbol.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum FoundBy {
    Index,
    /// The index, for a symbol the change removed, so the uses found are broken.
    IndexAfterRemoval,
    Grep,
}

/// A line of the new tree that may use a changed symbol.
#[derive(Debug, Clone)]
pub(super) struct CallSite {
    pub(super) path: String,
    pub(super) line: u32,
    /// The line itself and those around it. Empty when they were not read, and such a site
    /// is only counted.
    pub(super) around: Vec<NumberedLine>,
}

/// A line of code, escaped and cut to length.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct NumberedLine {
    pub(super) number: u32,
    pub(super) text: String,
}

/// What the lines a change adds to one file use.
#[derive(Debug, Clone)]
pub(super) struct FileDefinitions {
    /// The changed file.
    pub(super) path: String,
    /// The names used, in the order of their first use.
    pub(super) names: Vec<UsedName>,
}

/// A name that lines a change adds use.
#[derive(Debug, Clone)]
pub(super) struct UsedName {
    pub(super) name: String,
    /// The added lines that use it.
    pub(super) used_on: Vec<u32>,
    pub(super) defined: Defined,
}

#[derive(Debug, Clone)]
pub(super) enum Defined {
    /// Here, as near the file that uses it as any.
    At(Vec<FoundDefinition>),
    /// In too many places for any to help.
    InTooManyPlaces,
}

/// A definition in the new tree.
#[derive(Debug, Clone)]
pub(super) struct FoundDefinition {
    pub(super) nearness: Nearness,
    pub(super) path: String,
    pub(super) lines: RangeInclusive<u32>,
    pub(super) signature: String,
    /// Its lines, when it is short enough to be shown whole.
    pub(super) whole: Option<Vec<NumberedLine>>,
}

impl CodeItems {
    /// Whether `source` is one whose items this makes.
    pub(crate) fn makes(source: Source) -> bool {
        matches!(source, Source::ChangedSymbols | Source::Callers | Source::Definitions)
    }

    pub(crate) fn keep_only_symbols(&mut self) {
        self.callers.clear();
        self.definitions.clear();
    }

    /// The items about the piece `reviewed` of the change, for a prompt whose diff is
    /// `shown`: changed symbols, then callers, then definitions. Callers and definitions that
    /// `shown` already holds are left out.
    pub(crate) fn about(&self, reviewed: &[FileDiff], shown: &[FileDiff]) -> Vec<Item> {
        let symbols = self.symbols.iter().filter_map(|file| file.item(reviewed));
        let callers = self
            .callers
            .iter()
            .filter(|callers| callers.are_about(reviewed))
            .flat_map(|callers| callers.items(shown));
        let definitions = self.definitions.iter().filter_map(|file| file.item(reviewed, shown));
        symbols.chain(callers).chain(definitions).collect()
    }

    /// The definitions that the calls reviewing `pieces` leave out because each shows at most
    /// 10 per file.
    pub(crate) fn definitions_past_cap(&self, pieces: &[&[FileDiff]]) -> Vec<LeftOut> {
        self.definitions
            .iter()
            .filter_map(|file| {
                let names: HashSet<&str> =
                    pieces.iter().flat_map(|piece| file.selected(piece, piece).past_cap).collect();
                (!names.is_empty())
                    .then(|| LeftOut::Names { path: file.path.clone(), count: names.len() })
            })
            .collect()
    }

    /// Every run of code the items may show, without line numbers, after its path.
    pub(crate) fn code(&self) -> impl Iterator<Item = String> {
        let sites = self
            .callers
            .iter()
            .flat_map(|callers| &callers.sites)
            .map(|site| (&site.path, &site.around));
        let definitions = self
            .definitions
            .iter()
            .flat_map(|file| &file.names)
            .filter_map(|used| match &used.defined {
                Defined::At(found) => Some(found),
                Defined::InTooManyPlaces => None,
            })
            .flatten()
            .filter_map(|found| Some((&found.path, found.whole.as_ref()?)));
        sites.chain(definitions).map(|(path, lines)| {
            let mut text = escape_path(path).into_owned();
            for line in lines {
                text.push('\n');
                text.push_str(&line.text);
            }
            text
        })
    }
}

impl ChangedLines {
    /// Whether `files` show any of them in the changed file at `path`.
    fn overlap(&self, path: &str, files: &[FileDiff]) -> bool {
        let first_and_len = |hunk: &Hunk| match self.side {
            Side::Old => (hunk.old_start, hunk.old_len),
            Side::New => (hunk.new_start, hunk.new_len),
        };
        files.iter().filter(|file| file.path() == path).flat_map(|file| &file.hunks).any(|hunk| {
            let (first, len) = first_and_len(hunk);
            *self.lines.start() < first.saturating_add(len) && first <= *self.lines.end()
        })
    }
}

/// Whether a hunk of `files` shows every one of `lines` of the file at `path` after the
/// change.
pub(super) fn shows(files: &[FileDiff], path: &str, lines: &RangeInclusive<u32>) -> bool {
    files.iter().filter(|file| file.new_path.as_deref() == Some(path)).any(|file| {
        file.hunks.iter().any(|hunk| {
            hunk.new_start <= *lines.start()
                && *lines.end() < hunk.new_start.saturating_add(hunk.new_len)
        })
    })
}

impl FileSymbols {
    fn item(&self, reviewed: &[FileDiff]) -> Option<Item> {
        let mut lines: Vec<String> = self
            .listed
            .iter()
            .filter(|(at, _)| at.overlap(&self.path, reviewed))
            .map(|(_, described)| described.clone())
            .collect();
        if lines.is_empty() {
            return None;
        }
        let more = self.unlisted.iter().filter(|at| at.overlap(&self.path, reviewed)).count();
        if more > 0 {
            lines.push(format!("({more} more not shown)"));
        }
        Some(Item::new(
            Source::ChangedSymbols,
            format!("Symbols changed in {}", escape_path(&self.path)),
            vec![self.path.clone()],
            lines.join("\n"),
        ))
    }
}

impl Callers {
    fn are_about(&self, reviewed: &[FileDiff]) -> bool {
        match &self.defined_on {
            Some(at) => at.overlap(&self.home, reviewed),
            None => reviewed.iter().any(|file| file.path() == self.home),
        }
    }

    /// An item with the first 3 sites `shown` does not hold and, when there are more, one
    /// with the next 2.
    fn items(&self, shown: &[FileDiff]) -> Vec<Item> {
        let (mut sites, unread): (Vec<&CallSite>, Vec<&CallSite>) = self
            .sites
            .iter()
            .filter(|site| !shows(shown, &site.path, &(site.line..=site.line)))
            .partition(|site| !site.around.is_empty());
        let not_shown = self.others + unread.len() + sites.len().saturating_sub(MAX_SITES);
        if sites.is_empty() && not_shown == 0 {
            return Vec::new();
        }
        sites.truncate(MAX_SITES);
        let mut first = self.first_line(not_shown, sites.is_empty());
        let mut rest = String::new();
        let mut sites_first = 0;
        for excerpt in excerpts(&sites) {
            let text = if sites_first < FIRST_CALLERS { &mut first } else { &mut rest };
            sites_first += excerpt.sites.len();
            text.push('\n');
            text.push_str(&excerpt.render());
        }
        let name = escape_for_prompt(&self.name);
        let home = escape_path(&self.home);
        let paths = vec![self.home.clone()];
        let mut items = vec![Item::new(
            Source::Callers,
            format!("Callers of {name} ({home})"),
            paths.clone(),
            first,
        )];
        if !rest.is_empty() {
            items.push(Item::callers_beyond_first(
                format!("More callers of {name} ({home})"),
                paths,
                format!("More places that use the name {name}:{rest}"),
            ));
        }
        items
    }

    fn first_line(&self, not_shown: usize, none_shown: bool) -> String {
        let name = escape_for_prompt(&self.name);
        if none_shown {
            let or_more = if self.cut { " or more" } else { "" };
            let places = if not_shown == 1 && !self.cut { "place" } else { "places" };
            return format!(
                "The name {name} is also found in {not_shown}{or_more} other {places}, not shown, \
                 which may mean another {name}."
            );
        }
        let more = match (not_shown, self.cut) {
            (_, true) => format!(" ({not_shown} or more by name not shown)"),
            (0, false) => String::new(),
            (_, false) => format!(" ({not_shown} more by name not shown)"),
        };
        match self.found {
            FoundBy::Index => format!(
                "Places that use the name {name}, matched by name only, so some may mean another \
                 {name}{more}:"
            ),
            FoundBy::IndexAfterRemoval => format!(
                "Places that still use the name {name}, which this change removes, matched by \
                 name only{more}:"
            ),
            FoundBy::Grep => format!(
                "Lines that hold the word {name}, found with git grep, so some may mean another \
                 {name}{more}:"
            ),
        }
    }
}

/// Lines of one file around one or more sites.
struct Excerpt<'s> {
    path: &'s str,
    sites: Vec<u32>,
    lines: BTreeMap<u32, &'s str>,
}

/// The lines around `sites`. Sites whose lines overlap or touch share one excerpt, in the
/// place of the best of them.
fn excerpts<'s>(sites: &[&'s CallSite]) -> Vec<Excerpt<'s>> {
    let mut excerpts: Vec<Excerpt<'s>> = Vec::new();
    for site in sites {
        excerpts.push(Excerpt {
            path: &site.path,
            sites: vec![site.line],
            lines: site.around.iter().map(|line| (line.number, line.text.as_str())).collect(),
        });
        while let Some((into, from)) = touching_pair(&excerpts) {
            let from = excerpts.remove(from);
            excerpts[into].lines.extend(from.lines);
            excerpts[into].sites.extend(from.sites);
        }
    }
    excerpts
}

fn touching_pair(excerpts: &[Excerpt<'_>]) -> Option<(usize, usize)> {
    (0..excerpts.len()).find_map(|a| {
        (a + 1..excerpts.len()).find(|&b| excerpts[a].touches(&excerpts[b])).map(|b| (a, b))
    })
}

impl Excerpt<'_> {
    fn touches(&self, other: &Excerpt<'_>) -> bool {
        let (Some((first, last)), Some((other_first, other_last))) = (self.span(), other.span())
        else {
            return false;
        };
        self.path == other.path
            && first <= other_last.saturating_add(1)
            && other_first <= last.saturating_add(1)
    }

    /// The numbers of its first and last lines.
    fn span(&self) -> Option<(u32, u32)> {
        Some((*self.lines.first_key_value()?.0, *self.lines.last_key_value()?.0))
    }

    /// The path and the sites' lines, then the lines around them, numbered as in the diff.
    fn render(&self) -> String {
        let mut sites = self.sites.clone();
        sites.sort_unstable();
        let sites: Vec<String> = sites.iter().map(ToString::to_string).collect();
        let mut text = format!("{}:{}", escape_path(self.path), sites.join(", "));
        push_numbered(&mut text, self.lines.iter().map(|(number, text)| (*number, *text)));
        text
    }
}

/// Adds each of `lines` to `text` on a line of its own, after its number.
fn push_numbered<'l>(
    text: &mut String,
    lines: impl DoubleEndedIterator<Item = (u32, &'l str)> + Clone,
) {
    let width = lines.clone().next_back().map_or(1, |(number, _)| number.to_string().len());
    for (number, line) in lines {
        let _ = write!(text, "\n{number:>width$}{NUMBER_SEPARATOR}{line}");
    }
}

/// A line of an item without the number [`push_numbered`] puts in front of it. A line with
/// no number, such as the heading that names the path and sites, is kept whole.
pub(crate) fn unnumbered(line: &str) -> &str {
    match line.split_once(NUMBER_SEPARATOR) {
        Some((number, content)) if is_line_number(number.trim_start_matches(' ')) => content,
        _ => line,
    }
}

fn is_line_number(text: &str) -> bool {
    !text.is_empty() && text.bytes().all(|byte| byte.is_ascii_digit())
}

/// The definitions of one file that a call reads.
struct Selected<'d> {
    shown: Vec<&'d FoundDefinition>,
    /// Names whose definitions are all past the cap.
    past_cap: Vec<&'d str>,
    /// Names defined in too many places.
    ambiguous: Vec<&'d str>,
}

impl FileDefinitions {
    /// What the lines that `reviewed` adds to the file use, nearest definition first, without
    /// what `shown` already holds.
    fn selected(&self, reviewed: &[FileDiff], shown: &[FileDiff]) -> Selected<'_> {
        let added: HashSet<u32> = reviewed
            .iter()
            .filter(|file| file.path() == self.path)
            .flat_map(|file| &file.hunks)
            .flat_map(|hunk| &hunk.lines)
            .filter(|line| line.kind == LineKind::Added)
            .filter_map(|line| line.new_no)
            .collect();
        let used =
            self.names.iter().filter(|used| used.used_on.iter().any(|on| added.contains(on)));
        let mut ambiguous = Vec::new();
        let mut found: Vec<(&str, &FoundDefinition)> = Vec::new();
        for used in used {
            match &used.defined {
                Defined::At(definitions) => {
                    let hidden = definitions.iter().filter(|found| !found.is_in(shown));
                    found.extend(hidden.map(|found| (used.name.as_str(), found)));
                }
                Defined::InTooManyPlaces => ambiguous.push(used.name.as_str()),
            }
        }
        found.sort_by_key(|(_, found)| found.nearness);
        let past = found.split_off(found.len().min(MAX_DEFINITIONS_PER_FILE));
        let names_shown: HashSet<&str> = found.iter().map(|(name, _)| *name).collect();
        let mut past_cap: Vec<&str> = past.into_iter().map(|(name, _)| name).collect();
        past_cap.dedup();
        past_cap.retain(|name| !names_shown.contains(name));
        Selected { shown: found.into_iter().map(|(_, found)| found).collect(), past_cap, ambiguous }
    }

    fn item(&self, reviewed: &[FileDiff], shown: &[FileDiff]) -> Option<Item> {
        let selected = self.selected(reviewed, shown);
        if selected.shown.is_empty() {
            return None;
        }
        let mut lines: Vec<String> =
            selected.shown.iter().map(|definition| definition.describe()).collect();
        if !selected.ambiguous.is_empty() {
            let names: Vec<_> =
                selected.ambiguous.iter().map(|name| escape_for_prompt(name)).collect();
            lines.push(format!(
                "Not shown, each defined in more than {MAX_DEFINITIONS_PER_NAME} places: {}",
                names.join(", ")
            ));
        }
        Some(Item::new(
            Source::Definitions,
            format!("Definitions used in {}", escape_path(&self.path)),
            vec![self.path.clone()],
            lines.join("\n"),
        ))
    }
}

impl FoundDefinition {
    /// Whether `shown` holds all that [`FoundDefinition::describe`] would show.
    fn is_in(&self, shown: &[FileDiff]) -> bool {
        let first = *self.lines.start();
        let described = if self.whole.is_some() { self.lines.clone() } else { first..=first };
        shows(shown, &self.path, &described)
    }

    /// The definition whole when it is short, or its signature.
    fn describe(&self) -> String {
        let mut text = format!("{}:{}", escape_path(&self.path), self.lines.start());
        match &self.whole {
            Some(lines) => {
                push_numbered(
                    &mut text,
                    lines.iter().map(|line| (line.number, line.text.as_str())),
                );
            }
            None => {
                let _ = write!(text, "  {}", escape_for_prompt(&self.signature));
            }
        }
        text
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unnumbered_lines_of_an_excerpt_are_the_lines_of_the_file() {
        let around = (8..=10)
            .map(|number| NumberedLine { number, text: "\tcode  \there".to_owned() })
            .collect();
        let site = CallSite { path: "a.rs".to_owned(), line: 9, around };

        let rendered = excerpts(&[&site])[0].render();

        assert!(rendered.contains("\n 8  \t\tcode"), "{rendered}");
        let lines: Vec<&str> = rendered.lines().map(unnumbered).collect();
        assert_eq!(lines, ["a.rs:9", "\tcode  \there", "\tcode  \there", "\tcode  \there"]);
    }
}
