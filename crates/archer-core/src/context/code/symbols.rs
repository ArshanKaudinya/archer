//! Which definitions of one file a change touches, and what happened to each.

use std::collections::{BTreeSet, HashMap};
use std::ops::RangeInclusive;

use crate::diff::{Hunk, LineKind};
use crate::index::{Definition, DefinitionKind};

/// A definition the change touches.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ChangedSymbol {
    pub(crate) name: String,
    pub(crate) kind: DefinitionKind,
    /// On the new side, or on the old side when the symbol was removed.
    pub(crate) lines: RangeInclusive<u32>,
    /// Whether another definition on its side holds it, as a class holds a method.
    pub(crate) nested: bool,
    pub(crate) change: SymbolChange,
}

/// What happened to a changed symbol, with its signature on each side it is on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum SymbolChange {
    Added {
        signature: String,
    },
    Modified {
        signature: String,
    },
    SignatureChanged {
        old: String,
        new: String,
    },
    Removed {
        signature: String,
    },
    /// Changed, when the old side of the file is unknown, so that whether it was added or
    /// modified is too.
    Changed {
        signature: String,
    },
}

/// A definition's name, kind and what it sits in: the definition around it, or else the
/// line that opens the block around it, such as `impl Cash {`, which the index does not
/// keep as a definition. Telling `Cash::new` from `Card::new` keeps their changes apart.
type Key<'d> = (&'d str, DefinitionKind, Option<&'d str>);

/// The symbols that `hunks` change, given every definition of the file before (`base`,
/// `None` when unknown) and after (`head`) the change, in line order.
///
/// Each removed line (old side) and added line (new side) belongs to at most one
/// definition: none when it is blank; the definition it sits directly above, with no blank
/// line between, when it is outside any function, as a doc comment, an attribute or a
/// decorator is; or else the innermost definition around it. So a container such as a
/// trait or a class is touched only by a changed line that is its own.
///
/// Each touched definition is paired with its counterpart on the other side, of the same
/// [`Key`]: the one that holds the same unchanged line, else the one with the same
/// signature, else the next one left over in line order.
pub(super) fn changed_symbols(
    base: Option<&[Definition]>,
    head: &[Definition],
    hunks: &[Hunk],
) -> Vec<ChangedSymbol> {
    let new_side = Side::new(head, hunks, LineKind::Added);
    let touched_head = new_side.owners();
    let mut symbols = Vec::new();
    let Some(base) = base else {
        for &h in &touched_head {
            let signature = head[h].signature.clone();
            symbols.push(symbol(head, h, SymbolChange::Changed { signature }));
        }
        sort(&mut symbols);
        return symbols;
    };
    let old_side = Side::new(base, hunks, LineKind::Removed);
    let touched_base = old_side.owners();
    let base_keys = old_side.keys();
    let head_keys = new_side.keys();
    let wanted: BTreeSet<Key<'_>> = touched_base
        .iter()
        .map(|&b| base_keys[b])
        .chain(touched_head.iter().map(|&h| head_keys[h]))
        .collect();
    let base_by_key = by_key(&base_keys);
    let head_by_key = by_key(&head_keys);

    for key_wanted in wanted {
        let in_base = base_by_key.get(&key_wanted).map_or(&[][..], Vec::as_slice);
        let in_head = head_by_key.get(&key_wanted).map_or(&[][..], Vec::as_slice);
        let paired = pair(base, head, in_base, in_head, &old_side, hunks);
        for (b, h) in paired.pairs {
            if !touched_base.contains(&b) && !touched_head.contains(&h) {
                continue;
            }
            let (old, new) = (&base[b].signature, &head[h].signature);
            let change = if old == new {
                SymbolChange::Modified { signature: new.clone() }
            } else {
                SymbolChange::SignatureChanged { old: old.clone(), new: new.clone() }
            };
            symbols.push(symbol(head, h, change));
        }
        for b in paired.only_base.into_iter().filter(|b| touched_base.contains(b)) {
            let signature = base[b].signature.clone();
            symbols.push(symbol(base, b, SymbolChange::Removed { signature }));
        }
        for h in paired.only_head.into_iter().filter(|h| touched_head.contains(h)) {
            let signature = head[h].signature.clone();
            symbols.push(symbol(head, h, SymbolChange::Added { signature }));
        }
    }
    sort(&mut symbols);
    symbols
}

fn sort(symbols: &mut [ChangedSymbol]) {
    symbols.sort_by(|a, b| {
        (a.lines.start(), a.lines.end(), &a.name, a.kind).cmp(&(
            b.lines.start(),
            b.lines.end(),
            &b.name,
            b.kind,
        ))
    });
}

/// The symbol of `definitions[index]`, every definition of its side of the change.
fn symbol(definitions: &[Definition], index: usize, change: SymbolChange) -> ChangedSymbol {
    let definition = &definitions[index];
    ChangedSymbol {
        name: definition.name.clone(),
        kind: definition.kind,
        lines: definition.lines.clone(),
        nested: definitions.iter().any(|outer| strictly_holds(outer, definition)),
        change,
    }
}

fn strictly_holds(outer: &Definition, inner: &Definition) -> bool {
    outer.lines.start() <= inner.lines.start()
        && outer.lines.end() >= inner.lines.end()
        && outer.lines != inner.lines
}

/// The indices of definitions by key, each list in line order.
fn by_key<'d>(keys: &[Key<'d>]) -> HashMap<Key<'d>, Vec<usize>> {
    let mut indices: HashMap<_, Vec<usize>> = HashMap::new();
    for (at, key) in keys.iter().enumerate() {
        indices.entry(*key).or_default().push(at);
    }
    indices
}

/// One side of the change: its definitions, the lines the change adds or removes on it,
/// and the text of every line the hunks show on it.
struct Side<'a> {
    definitions: &'a [Definition],
    changed: BTreeSet<u32>,
    text: HashMap<u32, &'a str>,
}

impl<'a> Side<'a> {
    /// The old side when `changed` is [`LineKind::Removed`], or the new side.
    fn new(definitions: &'a [Definition], hunks: &'a [Hunk], changed: LineKind) -> Self {
        let mut side = Side { definitions, changed: BTreeSet::new(), text: HashMap::new() };
        for line in hunks.iter().flat_map(|hunk| &hunk.lines) {
            let number = if changed == LineKind::Removed { line.old_no } else { line.new_no };
            let Some(number) = number else { continue };
            side.text.insert(number, &line.text);
            if line.kind == changed {
                side.changed.insert(number);
            }
        }
        side
    }

    fn shows_unchanged(&self, line: u32) -> bool {
        self.text.contains_key(&line) && !self.changed.contains(&line)
    }

    /// The key of each definition. They come in reading order, so the definitions around one
    /// come before it.
    fn keys(&self) -> Vec<Key<'a>> {
        let mut open: Vec<&Definition> = Vec::new();
        self.definitions
            .iter()
            .map(|definition| {
                while open.last().is_some_and(|outer| !strictly_holds(outer, definition)) {
                    open.pop();
                }
                let around = match open.last() {
                    Some(outer) => Some(outer.name.as_str()),
                    None => self.block_opened_above(*definition.lines.start()),
                };
                open.push(definition);
                (definition.name.as_str(), definition.kind, around)
            })
            .collect()
    }

    /// The nearest line above `line`, as the hunks show it, that is indented less and holds
    /// a word: the line that opens the block `line` sits in. `None` when `line` is not
    /// indented, or a line between is not shown.
    fn block_opened_above(&self, line: u32) -> Option<&'a str> {
        let depth = indentation(self.text.get(&line)?);
        if depth == 0 {
            return None;
        }
        for above in (1..line).rev() {
            let text = self.text.get(&above)?;
            if indentation(text) < depth && text.contains(|c: char| c.is_alphanumeric()) {
                return Some(text.trim());
            }
        }
        None
    }

    /// The definitions that the changed lines belong to.
    fn owners(&self) -> BTreeSet<usize> {
        self.changed.iter().filter_map(|&line| self.owner(line)).collect()
    }

    fn owner(&self, line: u32) -> Option<usize> {
        if self.text.get(&line).is_none_or(|text| text.trim().is_empty()) {
            return None;
        }
        let around = (0..self.definitions.len())
            .filter(|&d| self.definitions[d].lines.contains(&line))
            .min_by_key(|&d| span(&self.definitions[d]));
        // A line in a function's body, or the first line of a container, is that
        // definition's own.
        let in_body_or_header = around.is_some_and(|d| {
            let definition = &self.definitions[d];
            matches!(definition.kind, DefinitionKind::Function | DefinitionKind::Method)
                || *definition.lines.start() == line
        });
        if !in_body_or_header && let Some(below) = self.directly_above(line, around) {
            return Some(below);
        }
        around
    }

    /// The definition that `line` sits directly above, inside `within` when given: no line
    /// between them is blank, and the hunks show every one.
    fn directly_above(&self, line: u32, within: Option<usize>) -> Option<usize> {
        let next = self.definitions.iter().position(|d| *d.lines.start() > line)?;
        let below = &self.definitions[next];
        if within.is_some_and(|w| below.lines.end() > self.definitions[w].lines.end()) {
            return None;
        }
        (line + 1..*below.lines.start())
            .all(|between| self.text.get(&between).is_some_and(|text| !text.trim().is_empty()))
            .then_some(next)
    }
}

fn indentation(text: &str) -> usize {
    text.len() - text.trim_start_matches([' ', '\t']).len()
}

fn span(definition: &Definition) -> u32 {
    definition.lines.end().saturating_sub(*definition.lines.start())
}

struct Paired {
    pairs: Vec<(usize, usize)>,
    only_base: Vec<usize>,
    only_head: Vec<usize>,
}

/// Pairs the definitions of one key across the change: first by an unchanged line they
/// share, then by equal signatures, then the rest in line order. The definitions the hunks
/// show come first: where another one is can be off by the hunks a merge left out.
fn pair(
    base: &[Definition],
    head: &[Definition],
    in_base: &[usize],
    in_head: &[usize],
    old_side: &Side<'_>,
    hunks: &[Hunk],
) -> Paired {
    let mut head_left: Vec<usize> = in_head.to_vec();
    let mut pairs = Vec::new();
    let mut base_left = Vec::new();
    let mut in_base: Vec<(usize, Option<u32>)> = in_base
        .iter()
        .map(|&b| (b, base[b].lines.clone().find(|line| old_side.shows_unchanged(*line))))
        .collect();
    in_base.sort_by_key(|(_, shown)| shown.is_none());
    for (b, shown) in in_base {
        let kept_line =
            shown.or_else(|| base[b].lines.clone().find(|line| !old_side.changed.contains(line)));
        let on_new_side = kept_line.and_then(|line| new_line_of(hunks, line));
        let found = on_new_side.and_then(|line| {
            (0..head_left.len())
                .filter(|&k| head[head_left[k]].lines.contains(&line))
                .min_by_key(|&k| span(&head[head_left[k]]))
        });
        match found {
            Some(k) => pairs.push((b, head_left.remove(k))),
            None => base_left.push(b),
        }
    }
    base_left.retain(|&b| {
        let same = head_left.iter().position(|&h| head[h].signature == base[b].signature);
        same.map(|k| pairs.push((b, head_left.remove(k)))).is_none()
    });
    let both = base_left.len().min(head_left.len());
    pairs.extend(base_left.iter().copied().zip(head_left.iter().copied()).take(both));
    Paired { pairs, only_base: base_left.split_off(both), only_head: head_left.split_off(both) }
}

/// Where the old side's line `old` is on the new side, or `None` if the change removed it. A
/// line outside `hunks` is placed from the hunk before it, whose numbers count every change up
/// to there, even one that is not in `hunks` because a merge did not make it itself.
fn new_line_of(hunks: &[Hunk], old: u32) -> Option<u32> {
    let (mut old_after, mut new_after) = (1, 1);
    for hunk in hunks {
        let (old_first, new_first) = hunk.first_lines();
        if old < old_first {
            break;
        }
        if old < old_first.saturating_add(hunk.old_len) {
            return hunk
                .lines
                .iter()
                .find(|line| line.old_no == Some(old))
                .and_then(|line| line.new_no);
        }
        old_after = old_first.saturating_add(hunk.old_len);
        new_after = new_first.saturating_add(hunk.new_len);
    }
    old.checked_sub(old_after)?.checked_add(new_after)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::diff;

    fn hunks(diff: &str) -> Vec<Hunk> {
        diff::parse(diff).expect("diff parses").remove(0).hunks
    }

    #[test]
    fn lines_outside_hunks_shift_by_what_the_hunks_before_them_add_and_remove() {
        let hunks = hunks(
            "diff --git a/f b/f\n--- a/f\n+++ b/f\n\
             @@ -2,3 +2,4 @@\n a\n-b\n+c\n+d\n e\n\
             @@ -10,0 +12,2 @@\n+x\n+y\n",
        );

        let mapped: Vec<_> = [1, 2, 3, 4, 5, 9, 10, 11].map(|old| new_line_of(&hunks, old)).into();

        assert_eq!(
            mapped,
            [Some(1), Some(2), None, Some(5), Some(6), Some(10), Some(11), Some(14)]
        );
    }

    #[test]
    fn a_line_after_a_hunk_is_placed_by_its_header_when_an_earlier_hunk_was_left_out() {
        let hunks = hunks(
            "diff --git a/f b/f\n--- a/f\n+++ b/f\n\
             @@ -10,2 +15,3 @@\n a\n+b\n c\n",
        );

        let mapped: Vec<_> = [10, 11, 12, 20].map(|old| new_line_of(&hunks, old)).into();

        assert_eq!(mapped, [Some(15), Some(17), Some(18), Some(26)]);
    }
    #[test]
    fn a_definition_the_hunks_show_is_paired_before_one_a_left_out_hunk_misplaces() {
        let open = |argument: &str, lines| Definition {
            name: "open".to_owned(),
            kind: DefinitionKind::Function,
            lines,
            signature: format!("fn open({argument})"),
        };
        let base = [open("a: u8", 18..=20), open("b: u16", 29..=31)];
        let head = [open("a: u8", 7..=9), open("b: u16", 18..=20)];
        let hunks = hunks(
            "diff --git a/f b/f\n--- a/f\n+++ b/f\n\
             @@ -29,3 +18,3 @@\n fn open(b: u16) {\n-    2\n+    4\n }\n",
        );

        let changed = changed_symbols(Some(&base), &head, &hunks);

        let [symbol] = &changed[..] else { panic!("{changed:?}") };
        assert!(
            matches!(&symbol.change, SymbolChange::Modified { signature } if signature == "fn open(b: u16)"),
            "{symbol:?}"
        );
    }
}
