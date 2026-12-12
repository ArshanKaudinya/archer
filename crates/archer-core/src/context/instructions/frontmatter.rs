//! The few frontmatter keys Archer reads from Cursor rules and Copilot instructions.
//!
//! These are other tools' files, so reading is lenient: anything not understood is ignored,
//! never an error. Values may be `key: value`, `key: [a, b]`, or `key:` followed by `- item`
//! lines, and each may be quoted.

const FENCE: &str = "---";
/// A `{a,b}` group multiplies the patterns, so a line of groups could otherwise make millions.
const MAX_PATTERNS: usize = 64;

/// The frontmatter lines of a file: those between a first line of `---` and the next one.
pub(super) struct Frontmatter<'a> {
    lines: Vec<&'a str>,
}

enum Value<'a> {
    Scalar(&'a str),
    Items(Vec<&'a str>),
}

impl<'a> Frontmatter<'a> {
    /// The frontmatter of `text`, empty when it has none or it is never closed.
    pub(super) fn parse(text: &'a str) -> Self {
        let text = text.strip_prefix('\u{feff}').unwrap_or(text);
        let mut lines = text.lines();
        let is_fence = |line: &str| line.trim_end() == FENCE;
        if !lines.next().is_some_and(is_fence) {
            return Self { lines: Vec::new() };
        }
        let mut frontmatter = Vec::new();
        for line in lines {
            if is_fence(line) {
                return Self { lines: frontmatter };
            }
            frontmatter.push(line);
        }
        Self { lines: Vec::new() }
    }

    /// Whether `key` is set to true.
    pub(super) fn flag(&self, key: &str) -> bool {
        matches!(self.value(key), Some(Value::Scalar(value))
            if matches!(unquote(value), "true" | "True" | "TRUE"))
    }

    /// The patterns `key` lists, each item split at commas outside `{…}` and each `{a,b}`
    /// group expanded, keeping at most [`MAX_PATTERNS`].
    pub(super) fn patterns(&self, key: &str) -> Vec<String> {
        let items = match self.value(key) {
            None => return Vec::new(),
            Some(Value::Scalar(value)) => vec![value],
            Some(Value::Items(items)) => items,
        };
        let mut patterns: Vec<String> = items
            .into_iter()
            .flat_map(|item| split_commas(unquote(item)))
            .map(str::trim)
            .filter(|pattern| !pattern.is_empty())
            .flat_map(expand_braces)
            .collect();
        patterns.truncate(MAX_PATTERNS);
        patterns
    }

    /// The value of the first line that sets `key`.
    fn value(&self, key: &str) -> Option<Value<'a>> {
        let (index, value) = self.lines.iter().enumerate().find_map(|(index, line)| {
            if line.starts_with([' ', '\t']) {
                return None;
            }
            let (name, value) = line.split_once(':')?;
            (name.trim_end() == key).then_some((index, value.trim()))
        })?;
        if let Some(list) = value.strip_prefix('[') {
            let list = list.strip_suffix(']').unwrap_or(list);
            return Some(Value::Items(split_flow_list(list)));
        }
        if !value.is_empty() {
            return Some(Value::Scalar(value));
        }
        let items = self.lines[index + 1..]
            .iter()
            .map_while(|line| {
                let item = line.trim_start().strip_prefix('-')?;
                (item.is_empty() || item.starts_with([' ', '\t'])).then(|| item.trim())
            })
            .collect();
        Some(Value::Items(items))
    }
}

fn unquote(text: &str) -> &str {
    let text = text.trim();
    ['"', '\'']
        .into_iter()
        .find_map(|quote| text.strip_prefix(quote)?.strip_suffix(quote))
        .unwrap_or(text)
}

/// The items of a `[a, "b,c"]` list without its brackets: commas inside quotes or `{…}` do
/// not split.
fn split_flow_list(list: &str) -> Vec<&str> {
    let mut items = Vec::new();
    let mut start = 0;
    let mut quote = None;
    let mut depth = 0_usize;
    for (index, c) in list.char_indices() {
        match (quote, c) {
            (None, '"' | '\'') => quote = Some(c),
            (Some(open), c) if c == open => quote = None,
            (None, '{') => depth += 1,
            (None, '}') => depth = depth.saturating_sub(1),
            (None, ',') if depth == 0 => {
                items.push(&list[start..index]);
                start = index + 1;
            }
            _ => {}
        }
    }
    items.push(&list[start..]);
    items
}

/// `text` split at commas outside `{…}`.
fn split_commas(text: &str) -> Vec<&str> {
    let mut parts = Vec::new();
    let mut start = 0;
    let mut depth = 0_usize;
    for (index, c) in text.char_indices() {
        match c {
            '{' => depth += 1,
            '}' => depth = depth.saturating_sub(1),
            ',' if depth == 0 => {
                parts.push(&text[start..index]);
                start = index + 1;
            }
            _ => {}
        }
    }
    parts.push(&text[start..]);
    parts
}

/// Every pattern a `{a,b}` group stands for, groups not nested, at most [`MAX_PATTERNS`].
fn expand_braces(pattern: &str) -> Vec<String> {
    let mut expanded = vec![String::new()];
    let mut rest = pattern;
    while let Some(open) = rest.find('{') {
        let Some(length) = rest[open..].find('}') else {
            break;
        };
        let (head, group) = (&rest[..open], &rest[open + 1..open + length]);
        expanded = expanded
            .iter()
            .flat_map(|done| group.split(',').map(move |choice| format!("{done}{head}{choice}")))
            .take(MAX_PATTERNS)
            .collect();
        rest = &rest[open + length + 1..];
    }
    for pattern in &mut expanded {
        pattern.push_str(rest);
    }
    expanded
}

#[cfg(test)]
mod tests {
    use super::*;

    fn patterns(text: &str, key: &str) -> Vec<String> {
        Frontmatter::parse(text).patterns(key)
    }

    #[test]
    fn reads_a_scalar_a_flow_list_and_a_block_list() {
        assert_eq!(patterns("---\nglobs: *.ts\n---\n", "globs"), ["*.ts"]);
        assert_eq!(patterns("---\nglobs: [\"a,b\", 'c']\n---\n", "globs"), ["a", "b", "c"]);
        assert_eq!(patterns("---\nglobs:\n- a\n  - \"b\"\nother: x\n---\n", "globs"), ["a", "b"]);
    }

    #[test]
    fn splits_commas_and_expands_braces() {
        assert_eq!(
            patterns("---\napplyTo: \"**/*.{ts,tsx}, docs/**\"\n---\n", "applyTo"),
            ["**/*.ts", "**/*.tsx", "docs/**"]
        );
        assert_eq!(expand_braces("{a,b}/{c,d}.rs"), ["a/c.rs", "a/d.rs", "b/c.rs", "b/d.rs"]);
        assert_eq!(expand_braces("a{b"), ["a{b"]);
    }

    #[test]
    fn caps_the_patterns_a_line_of_groups_expands_to() {
        let pattern = "{a,b}".repeat(40);

        assert_eq!(expand_braces(&pattern).len(), MAX_PATTERNS);
        assert_eq!(patterns(&format!("---\nglobs: {pattern}\n---\n"), "globs").len(), MAX_PATTERNS);
    }

    #[test]
    fn reads_flags_and_ignores_other_and_indented_keys() {
        let frontmatter = Frontmatter::parse(
            "\u{feff}---\r\ndescription: x\r\n  alwaysApply: false\r\nalwaysApply: \"true\"\r\n---\r\n",
        );

        assert!(frontmatter.flag("alwaysApply"));
        assert!(!frontmatter.flag("description"));
        assert!(frontmatter.patterns("globs").is_empty());
    }

    #[test]
    fn a_file_without_closed_frontmatter_has_none() {
        assert!(!Frontmatter::parse("alwaysApply: true\n").flag("alwaysApply"));
        assert!(!Frontmatter::parse("---\nalwaysApply: true\n").flag("alwaysApply"));
        assert!(!Frontmatter::parse("").flag("alwaysApply"));
    }
}
