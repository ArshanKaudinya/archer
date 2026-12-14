//! Adding Archer's hooks to the text of an agent's JSON hook settings and removing them:
//! Claude Code's settings files and Codex's `hooks.json`, which hold hooks in the same shape,
//! `{"hooks": {"<Event>": [{"matcher": …, "hooks": [{"type": "command", "command": …}]}]}}`.
//! Each agent's [`Schema`] says which events Archer hooks and what its hook for each is.
//!
//! The text is edited in place, never re-serialized, so the user's formatting, key order
//! and spelling of every value survive. Archer's groups are always appended as the last
//! element of a container, and removing an element deletes exactly the bytes appending it
//! added, so adding and then removing gives back the original bytes. A key is dropped only
//! if Archer added it, so one the user had, even empty, stays.

use std::ops::Range;

use serde::{Serialize, Serializer};
use serde_json::ser::{PrettyFormatter, Serializer as JsonSerializer};
use serde_json::{Map, Value};

use super::SettingsKey;
use super::file::MAX_BYTES;
use crate::agent::Agent;

const DEFAULT_INDENT: &str = "  ";

/// A hook event of a coding agent that Archer installs a hook for, and `archer hook`
/// handles. Claude Code and Codex name the events they share alike.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HookEvent {
    /// A tool call finished.
    PostToolUse,
    /// A tool call failed.
    PostToolUseFailure,
    /// The agent finished its turn.
    Stop,
    /// You sent a prompt.
    UserPromptSubmit,
    /// A session started or resumed.
    SessionStart,
}

impl HookEvent {
    /// Every event, in the order Archer installs them.
    pub const ALL: [Self; 5] = [
        Self::PostToolUse,
        Self::PostToolUseFailure,
        Self::Stop,
        Self::UserPromptSubmit,
        Self::SessionStart,
    ];

    /// The event's name on Archer's command line, such as `post-tool-use`.
    #[must_use]
    pub fn argument(self) -> &'static str {
        match self {
            Self::PostToolUse => "post-tool-use",
            Self::PostToolUseFailure => "post-tool-use-failure",
            Self::Stop => "stop",
            Self::UserPromptSubmit => "user-prompt-submit",
            Self::SessionStart => "session-start",
        }
    }

    /// The event's name in the agent's settings and hook input and output, such as
    /// `PostToolUse`.
    #[must_use]
    pub fn hook_event_name(self) -> &'static str {
        match self {
            Self::PostToolUse => "PostToolUse",
            Self::PostToolUseFailure => "PostToolUseFailure",
            Self::Stop => "Stop",
            Self::UserPromptSubmit => "UserPromptSubmit",
            Self::SessionStart => "SessionStart",
        }
    }
}

impl Serialize for HookEvent {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(self.hook_event_name())
    }
}

/// How one agent's settings hold Archer's hooks.
#[derive(Debug, Clone, Copy)]
pub(super) struct Schema {
    /// The agent, named in each hook's command.
    pub(super) agent: Agent,
    /// The events Archer hooks, in the order it adds them.
    pub(super) events: &'static [HookEvent],
    /// Archer's matcher group for an event, given the command its hook runs.
    pub(super) group: fn(HookEvent, &str) -> Value,
}

impl Schema {
    /// The command Archer installs for `event`. It finds `archer` on `PATH`, so the
    /// settings stay readable and survive `archer` moving, and stay the same from one
    /// Archer to the next.
    pub(super) fn command(&self, event: HookEvent) -> String {
        format!("archer hook {} {}", self.agent, event.argument())
    }

    /// Archer's matcher group for `event`.
    pub(super) fn group(&self, event: HookEvent) -> Value {
        (self.group)(event, &self.command(event))
    }

    /// Every key Archer adds to a document that has none of them.
    pub(super) fn all_keys(&self) -> Vec<SettingsKey> {
        let mut keys = vec![SettingsKey::Hooks];
        keys.extend(self.events.iter().copied().map(SettingsKey::Event));
        keys
    }

    fn event_entry(&self, event: HookEvent) -> (String, Value) {
        (event.hook_event_name().to_owned(), Value::Array(vec![self.group(event)]))
    }

    fn event_named(&self, name: &str) -> Option<HookEvent> {
        self.events.iter().copied().find(|event| event.hook_event_name() == name)
    }
}

/// Why Archer cannot change a settings file safely.
#[derive(Debug, thiserror::Error)]
pub(super) enum SettingsError {
    #[error("it is not a directory")]
    NotADirectory,
    #[error("it is not a regular file")]
    NotAFile,
    #[error("it is over {MAX_BYTES} bytes")]
    TooLarge,
    #[error("it is not UTF-8 text")]
    NotUtf8,
    #[error("it is not valid JSON: {0}")]
    NotJson(serde_json::Error),
    #[error("it is not a JSON object")]
    NotAnObject,
    #[error("`hooks` is not an object")]
    HooksNotAnObject,
    #[error("`hooks.{0}` is not an array")]
    EventNotAnArray(&'static str),
    #[error("`{0}` appears more than once")]
    Duplicate(String),
    #[error("Archer could not find its way around it")]
    Unreadable,
}

/// The settings file Archer creates where there is none: only its hooks.
pub(super) fn new_document(schema: &Schema) -> Result<String, SettingsError> {
    let style = Style { newline: "\n", unit: DEFAULT_INDENT.to_owned() };
    let hooks = schema.events.iter().map(|event| schema.event_entry(*event)).collect();
    let mut document = style
        .render(&Value::Object(Map::from_iter([("hooks".to_owned(), Value::Object(hooks))])))?;
    document.push('\n');
    Ok(document)
}

/// What adding Archer's hooks to a document takes.
#[derive(Debug, PartialEq, Eq)]
pub(super) struct Addition {
    /// The document with Archer's group appended to each event that has neither Archer's
    /// hook nor one that looks like it, or `None` when there is no such event.
    pub(super) text: Option<String>,
    /// The keys the edit adds.
    pub(super) added_keys: Vec<SettingsKey>,
    /// The keys that already hold one of Archer's hooks.
    pub(super) holding_archers: Vec<SettingsKey>,
    /// The events left alone because a hook there looks like Archer's, and its command.
    pub(super) lookalikes: Vec<(HookEvent, String)>,
}

/// What adding Archer's hooks to `text` takes.
///
/// # Errors
///
/// What is wrong with `text`, when it is not a JSON object, `hooks` or one of the events
/// Archer adds to is not of the type Claude Code expects or appears twice, or the result
/// would be too large.
pub(super) fn add(schema: &Schema, text: &str) -> Result<Addition, SettingsError> {
    let root = parse(text)?;
    let root_members = root.members().ok_or(SettingsError::NotAnObject)?;
    let style = Style::of(text, root_members);
    let mut addition = Addition {
        text: None,
        added_keys: Vec::new(),
        holding_archers: Vec::new(),
        lookalikes: Vec::new(),
    };
    let mut insertions = Vec::new();
    match only_member(root_members, "hooks") {
        Lookup::Many => return Err(SettingsError::Duplicate("hooks".to_owned())),
        Lookup::Absent => {
            let hooks = schema.events.iter().map(|event| schema.event_entry(*event)).collect();
            let entry = Map::from_iter([("hooks".to_owned(), Value::Object(hooks))]);
            insertions.push(style.append_members(text, &root, root_members, &entry)?);
            addition.added_keys = schema.all_keys();
        }
        Lookup::One(_, hooks) => {
            let events = hooks.value.members().ok_or(SettingsError::HooksNotAnObject)?;
            let mut new_events = Map::new();
            for &event in schema.events {
                let name = event.hook_event_name();
                let entry = match only_member(events, name) {
                    Lookup::Many => return Err(SettingsError::Duplicate(format!("hooks.{name}"))),
                    Lookup::Absent => {
                        let (key, value) = schema.event_entry(event);
                        new_events.insert(key, value);
                        addition.added_keys.push(SettingsKey::Event(event));
                        continue;
                    }
                    Lookup::One(_, entry) => entry,
                };
                let groups = entry.value.items().ok_or(SettingsError::EventNotAnArray(name))?;
                let commands =
                    groups.iter().filter_map(hook_commands).flat_map(|(_, commands)| commands);
                let (mut archers, mut lookalike) = (false, None);
                for command in commands.flatten() {
                    match Owner::of(schema, event, command) {
                        Owner::Archer => archers = true,
                        Owner::Lookalike => lookalike = lookalike.or(Some(command)),
                        Owner::User => {}
                    }
                }
                if archers {
                    addition.holding_archers.push(SettingsKey::Event(event));
                } else if let Some(command) = lookalike {
                    addition.lookalikes.push((event, command.to_owned()));
                } else {
                    insertions.push(style.append_item(
                        text,
                        &entry.value,
                        groups,
                        &schema.group(event),
                    )?);
                }
            }
            if !addition.holding_archers.is_empty() {
                addition.holding_archers.push(SettingsKey::Hooks);
            }
            if !new_events.is_empty() {
                insertions.push(style.append_members(text, &hooks.value, events, &new_events)?);
            }
        }
    }
    if insertions.is_empty() {
        return Ok(addition);
    }
    insertions.sort_by_key(|(at, _)| std::cmp::Reverse(*at));
    let mut edited = text.to_owned();
    for (at, insertion) in insertions {
        if !edited.is_char_boundary(at) {
            return Err(SettingsError::Unreadable);
        }
        edited.insert_str(at, &insertion);
    }
    if edited.len() > MAX_BYTES {
        return Err(SettingsError::TooLarge);
    }
    addition.text = Some(edited);
    Ok(addition)
}

/// What removing Archer's hooks left.
#[derive(Debug, PartialEq, Eq)]
pub(super) struct Removed {
    /// The settings without them.
    pub(super) text: String,
    /// Whether nothing else is left: the document is an empty object.
    pub(super) empty: bool,
}

/// `text` without Archer's hooks, or `None` when it has none. A group goes once it has no
/// hook left, and a key in `droppable` once nothing is left in it.
///
/// # Errors
///
/// What is wrong with `text`, when it is not a JSON object or has `hooks` twice.
pub(super) fn remove(
    schema: &Schema,
    text: &str,
    droppable: &[SettingsKey],
) -> Result<Option<Removed>, SettingsError> {
    let mut edited = text.to_owned();
    let mut removed = false;
    loop {
        let root = parse(&edited)?;
        let Some(range) = next_removal(schema, &root, droppable)? else {
            let empty = root.members().is_some_and(<[Member]>::is_empty);
            return Ok(removed.then_some(Removed { text: edited, empty }));
        };
        if edited.get(range.clone()).is_none() {
            return Err(SettingsError::Unreadable);
        }
        edited.replace_range(range, "");
        removed = true;
    }
}

/// The bytes to delete to remove the first of Archer's hooks, together with each container
/// that it would leave empty and that may go.
fn next_removal(
    schema: &Schema,
    root: &Node,
    droppable: &[SettingsKey],
) -> Result<Option<Range<usize>>, SettingsError> {
    let root_members = root.members().ok_or(SettingsError::NotAnObject)?;
    let (hooks_member_index, hooks) = match only_member(root_members, "hooks") {
        Lookup::Absent => return Ok(None),
        Lookup::Many => return Err(SettingsError::Duplicate("hooks".to_owned())),
        Lookup::One(index, hooks) => (index, hooks),
    };
    let Some(events) = hooks.value.members() else {
        return Ok(None);
    };
    for (event_index, member) in events.iter().enumerate() {
        let Some(event) = schema.event_named(&member.key) else {
            continue;
        };
        let Some(groups) = member.value.items() else {
            continue;
        };
        for (group_index, group) in groups.iter().enumerate() {
            let Some((group_hooks, commands)) = hook_commands(group) else {
                continue;
            };
            let Some(hook_index) = commands.iter().position(|command| {
                command.is_some_and(|command| Owner::of(schema, event, command) == Owner::Archer)
            }) else {
                continue;
            };
            let range = if commands.len() > 1 {
                let siblings = group_hooks.value.items().unwrap_or_default();
                removal(group_hooks.value.start, &item_spans(siblings), hook_index)
            } else if groups.len() > 1 || !droppable.contains(&SettingsKey::Event(event)) {
                removal(member.value.start, &item_spans(groups), group_index)
            } else if events.len() > 1 || !droppable.contains(&SettingsKey::Hooks) {
                removal(hooks.value.start, &member_spans(events), event_index)
            } else {
                removal(root.start, &member_spans(root_members), hooks_member_index)
            };
            return range.map(Some).ok_or(SettingsError::Unreadable);
        }
    }
    Ok(None)
}

/// Whose a hook is, by its command.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Owner {
    /// Exactly the command Archer installs for the event.
    Archer,
    /// Archer's command for some event in another spelling, such as with a path or more
    /// spaces: the user's, which Archer must not add beside or remove.
    Lookalike,
    User,
}

impl Owner {
    fn of(schema: &Schema, event: HookEvent, command: &str) -> Self {
        if command == schema.command(event) {
            return Self::Archer;
        }
        let words: Vec<&str> = command.split_whitespace().collect();
        let is_archers = |program: &str, agent: &str, argument: &str| {
            (program == "archer" || program.ends_with("/archer"))
                && agent == schema.agent.as_str()
                && schema.events.iter().any(|event| event.argument() == argument)
        };
        match words.as_slice() {
            [program, "hook", agent, argument] if is_archers(program, agent, argument) => {
                Self::Lookalike
            }
            _ => Self::User,
        }
    }
}

/// The `hooks` member of a matcher group, and the command of each of its hooks that has
/// one.
fn hook_commands(group: &Node) -> Option<(&Member, Vec<Option<&str>>)> {
    let Lookup::One(_, hooks) = only_member(group.members()?, "hooks") else {
        return None;
    };
    let commands = hooks.value.items()?.iter().map(|hook| {
        let Lookup::One(_, command) = only_member(hook.members()?, "command") else {
            return None;
        };
        match &command.value.kind {
            Kind::String(command) => Some(command.as_str()),
            _ => None,
        }
    });
    Some((hooks, commands.collect()))
}

/// The bytes to delete to remove element `index` of the container that opens at `open`,
/// whose elements span `spans`: from the end of the element before, or else up to the
/// start of the element after, or else from just inside the container. These are exactly
/// the bytes that appending the element added.
fn removal(open: usize, spans: &[(usize, usize)], index: usize) -> Option<Range<usize>> {
    let &(start, end) = spans.get(index)?;
    Some(match (index.checked_sub(1).and_then(|before| spans.get(before)), spans.get(index + 1)) {
        (Some(&(_, previous_end)), _) => previous_end..end,
        (None, Some(&(next_start, _))) => start..next_start,
        (None, None) => open + 1..end,
    })
}

fn item_spans(items: &[Node]) -> Vec<(usize, usize)> {
    items.iter().map(|item| (item.start, item.end)).collect()
}

fn member_spans(members: &[Member]) -> Vec<(usize, usize)> {
    members.iter().map(|member| (member.start, member.value.end)).collect()
}

/// How the document is laid out, so that what Archer adds looks like the rest.
struct Style {
    newline: &'static str,
    /// One level of indentation.
    unit: String,
}

impl Style {
    fn of(text: &str, root_members: &[Member]) -> Self {
        let newline = if text.contains("\r\n") { "\r\n" } else { "\n" };
        let unit = root_members
            .first()
            .map(|first| indentation(text, first.start))
            .filter(|&(indent, alone)| alone && !indent.is_empty())
            .map_or(DEFAULT_INDENT, |(indent, _)| indent);
        Self { newline, unit: unit.to_owned() }
    }

    /// Where and what to insert to append `members` to `object`, whose members are
    /// `existing`.
    fn append_members(
        &self,
        text: &str,
        object: &Node,
        existing: &[Member],
        members: &Map<String, Value>,
    ) -> Result<(usize, String), SettingsError> {
        let (at, indent) =
            self.place(text, object, existing.last().map(|last| (last.start, last.value.end)));
        let mut insertion = String::new();
        for (index, (key, value)) in members.iter().enumerate() {
            if index > 0 || !existing.is_empty() {
                insertion.push(',');
            }
            let key = serde_json::to_string(key).map_err(|_| SettingsError::Unreadable)?;
            let value = self.render(value)?.replace('\n', &format!("{}{indent}", self.newline));
            insertion.extend([self.newline, indent.as_str(), key.as_str(), ": ", value.as_str()]);
        }
        Ok((at, insertion))
    }

    /// Where and what to insert to append `item` to `array`, whose items are `existing`.
    fn append_item(
        &self,
        text: &str,
        array: &Node,
        existing: &[Node],
        item: &Value,
    ) -> Result<(usize, String), SettingsError> {
        let (at, indent) =
            self.place(text, array, existing.last().map(|last| (last.start, last.end)));
        let comma = if existing.is_empty() { "" } else { "," };
        let item = self.render(item)?.replace('\n', &format!("{}{indent}", self.newline));
        Ok((at, format!("{comma}{}{indent}{item}", self.newline)))
    }

    /// Where an element appended to `container` goes, after `last` if it has elements, and
    /// how it is indented: like the last element when that starts its line, or else one
    /// level deeper than the container's line.
    fn place(&self, text: &str, container: &Node, last: Option<(usize, usize)>) -> (usize, String) {
        let deeper = || format!("{}{}", indentation(text, container.start).0, self.unit);
        match last {
            Some((start, end)) => match indentation(text, start) {
                (indent, true) => (end, indent.to_owned()),
                (_, false) => (end, deeper()),
            },
            None => (container.start + 1, deeper()),
        }
    }

    fn render(&self, value: &Value) -> Result<String, SettingsError> {
        let mut rendered = Vec::new();
        let formatter = PrettyFormatter::with_indent(self.unit.as_bytes());
        value
            .serialize(&mut JsonSerializer::with_formatter(&mut rendered, formatter))
            .map_err(|_| SettingsError::Unreadable)?;
        String::from_utf8(rendered).map_err(|_| SettingsError::Unreadable)
    }
}

/// The whitespace that starts the line `position` is on, and whether nothing but
/// whitespace comes before `position` on it.
fn indentation(text: &str, position: usize) -> (&str, bool) {
    let before = text.get(..position).unwrap_or_default();
    let line = &before[before.rfind('\n').map_or(0, |newline| newline + 1)..];
    let width = line.bytes().take_while(|byte| matches!(byte, b' ' | b'\t')).count();
    (&line[..width], width == line.len())
}

enum Lookup<'a> {
    Absent,
    One(usize, &'a Member),
    /// Claude Code reads the last of several, where Archer would not know which to change.
    Many,
}

fn only_member<'a>(members: &'a [Member], key: &str) -> Lookup<'a> {
    let mut found = members.iter().enumerate().filter(|(_, member)| member.key == key);
    match (found.next(), found.next()) {
        (None, _) => Lookup::Absent,
        (Some((index, member)), None) => Lookup::One(index, member),
        (Some(_), Some(_)) => Lookup::Many,
    }
}

/// `text`, checked to be one valid JSON object, with where each of its values is.
fn parse(text: &str) -> Result<Node, SettingsError> {
    let value: Value = serde_json::from_str(text).map_err(SettingsError::NotJson)?;
    if !value.is_object() {
        return Err(SettingsError::NotAnObject);
    }
    Scanner { text, position: 0 }.node()
}

/// A JSON value and the bytes it spans.
#[derive(Debug)]
struct Node {
    start: usize,
    end: usize,
    kind: Kind,
}

impl Node {
    fn members(&self) -> Option<&[Member]> {
        match &self.kind {
            Kind::Object(members) => Some(members),
            _ => None,
        }
    }

    fn items(&self) -> Option<&[Node]> {
        match &self.kind {
            Kind::Array(items) => Some(items),
            _ => None,
        }
    }
}

#[derive(Debug)]
enum Kind {
    Object(Vec<Member>),
    Array(Vec<Node>),
    String(String),
    Other,
}

/// A member of an object, which starts at its key.
#[derive(Debug)]
struct Member {
    start: usize,
    key: String,
    value: Node,
}

/// Finds where each value of a document is. It runs only on text `serde_json` has already
/// accepted, which also bounds how deeply it nests.
struct Scanner<'a> {
    text: &'a str,
    position: usize,
}

impl Scanner<'_> {
    fn byte(&self) -> Option<u8> {
        self.text.as_bytes().get(self.position).copied()
    }

    fn skip_whitespace(&mut self) {
        while matches!(self.byte(), Some(b' ' | b'\t' | b'\n' | b'\r')) {
            self.position += 1;
        }
    }

    fn node(&mut self) -> Result<Node, SettingsError> {
        self.skip_whitespace();
        let start = self.position;
        let kind = match self.byte() {
            Some(b'{') => Kind::Object(self.object()?),
            Some(b'[') => Kind::Array(self.array()?),
            Some(b'"') => Kind::String(self.string()?),
            Some(_) => {
                while self.byte().is_some_and(|byte| !b",]} \t\n\r".contains(&byte)) {
                    self.position += 1;
                }
                Kind::Other
            }
            None => return Err(SettingsError::Unreadable),
        };
        Ok(Node { start, end: self.position, kind })
    }

    fn object(&mut self) -> Result<Vec<Member>, SettingsError> {
        let mut members = Vec::new();
        self.position += 1;
        self.skip_whitespace();
        if self.byte() == Some(b'}') {
            self.position += 1;
            return Ok(members);
        }
        loop {
            self.skip_whitespace();
            let start = self.position;
            let key = self.string()?;
            self.skip_whitespace();
            self.expect(b':')?;
            members.push(Member { start, key, value: self.node()? });
            self.skip_whitespace();
            if self.next_or_close(b'}')? {
                return Ok(members);
            }
        }
    }

    fn array(&mut self) -> Result<Vec<Node>, SettingsError> {
        let mut items = Vec::new();
        self.position += 1;
        self.skip_whitespace();
        if self.byte() == Some(b']') {
            self.position += 1;
            return Ok(items);
        }
        loop {
            items.push(self.node()?);
            self.skip_whitespace();
            if self.next_or_close(b']')? {
                return Ok(items);
            }
        }
    }

    /// Steps over a comma, returning false, or over `close`, returning true.
    fn next_or_close(&mut self, close: u8) -> Result<bool, SettingsError> {
        let closes = self.byte() == Some(close);
        self.expect(if closes { close } else { b',' })?;
        Ok(closes)
    }

    fn string(&mut self) -> Result<String, SettingsError> {
        let start = self.position;
        self.expect(b'"')?;
        loop {
            match self.byte() {
                Some(b'\\') => self.position += 2,
                Some(b'"') => break,
                Some(_) => self.position += 1,
                None => return Err(SettingsError::Unreadable),
            }
        }
        self.position += 1;
        let literal = self.text.get(start..self.position).ok_or(SettingsError::Unreadable)?;
        serde_json::from_str(literal).map_err(|_| SettingsError::Unreadable)
    }

    fn expect(&mut self, byte: u8) -> Result<(), SettingsError> {
        if self.byte() != Some(byte) {
            return Err(SettingsError::Unreadable);
        }
        self.position += 1;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};

    use super::{Addition, HookEvent, Removed};
    use crate::install::SettingsKey;
    use crate::install::claude::SCHEMA as CLAUDE;
    use crate::install::codex::SCHEMA as CODEX;
    use crate::install::file::MAX_BYTES;

    fn add(text: &str) -> Result<Addition, super::SettingsError> {
        super::add(&CLAUDE, text)
    }

    fn remove(
        text: &str,
        droppable: &[SettingsKey],
    ) -> Result<Option<Removed>, super::SettingsError> {
        super::remove(&CLAUDE, text, droppable)
    }

    fn new_document() -> Result<String, super::SettingsError> {
        super::new_document(&CLAUDE)
    }

    fn archers_hooks() -> Value {
        let hooks: serde_json::Map<String, Value> = HookEvent::ALL
            .into_iter()
            .map(|event| (event.hook_event_name().to_owned(), json!([CLAUDE.group(event)])))
            .collect();
        Value::Object(hooks)
    }

    fn parsed(text: &str) -> Value {
        serde_json::from_str(text).unwrap()
    }

    /// Adds Archer's hooks to `original`, checks that adding again changes nothing, then
    /// removes them, dropping what was added, and returns the result.
    fn round_trip(original: &str) -> (String, Removed) {
        let addition = add(original).unwrap();
        let added = addition.text.unwrap();
        assert_eq!(add(&added).unwrap().text, None, "a second add changed {added}");
        let removed = remove(&added, &addition.added_keys).unwrap().unwrap();
        (added, removed)
    }

    fn all_keys() -> Vec<SettingsKey> {
        let mut keys = vec![SettingsKey::Hooks];
        keys.extend(HookEvent::ALL.map(SettingsKey::Event));
        keys
    }

    #[test]
    fn a_new_document_holds_exactly_archers_hooks() {
        let document = new_document().unwrap();

        assert_eq!(parsed(&document), json!({ "hooks": archers_hooks() }));
        assert!(document.ends_with("}\n"));
        assert!(document.starts_with("{\n  \"hooks\": {\n    \"PostToolUse\": [\n"), "{document}");
        assert_eq!(
            remove(&document, &all_keys()).unwrap().unwrap(),
            Removed { text: "{\n}\n".to_owned(), empty: true }
        );
    }

    #[test]
    fn archers_hooks_go_into_an_empty_object_and_come_out_leaving_it_as_it_was() {
        for original in ["{}", "{}\n", "{\n}\n", "  { \t}  "] {
            let (added, removed) = round_trip(original);

            assert_eq!(parsed(&added), json!({ "hooks": archers_hooks() }), "{original:?}");
            assert_eq!(removed, Removed { text: original.to_owned(), empty: true });
        }
    }

    #[test]
    fn everything_else_in_the_document_survives_byte_for_byte() {
        let original = concat!(
            "{\n",
            "    \"permissions\": {\"allow\": [\"Bash(cargo test:*)\"], \"deny\": []},\n",
            "    \"number\": 1.50e+3,\n",
            "    \"text\": \"caf\\u00e9 \\\"quoted\\\" é\",\n",
            "    \"hooks\": {\n",
            "        \"PreToolUse\": [{\"matcher\": \"Edit\", \"hooks\": [{\"type\": \"command\", \"command\": \"lint\"}]}],\n",
            "        \"Stop\": [\n",
            "            {\"hooks\": [{\"type\": \"command\", \"command\": \"say done\"}]}\n",
            "        ]\n",
            "    },\n",
            "    \"env\": {\"A\": \"1\"}\n",
            "}"
        );

        let (added, removed) = round_trip(original);

        let value = parsed(&added);
        assert_eq!(value["permissions"], parsed(original)["permissions"]);
        assert_eq!(value["hooks"]["PreToolUse"], parsed(original)["hooks"]["PreToolUse"]);
        let stop = value["hooks"]["Stop"].as_array().unwrap();
        assert_eq!(stop.len(), 2);
        assert_eq!(stop[0]["hooks"][0]["command"], "say done");
        assert_eq!(stop[1], CLAUDE.group(HookEvent::Stop));
        assert_eq!(value["hooks"]["PostToolUse"], json!([CLAUDE.group(HookEvent::PostToolUse)]));
        assert!(added.contains("\n        \"PostToolUse\": [\n            {\n"), "{added}");
        let before_hooks = &original[..original.find("\"hooks\"").unwrap()];
        let after_hooks = &original[original.find("\n    },\n    \"env\"").unwrap()..];
        assert!(added.starts_with(before_hooks) && added.ends_with(after_hooks), "{added}");
        assert_eq!(removed.text, original);
        assert!(!removed.empty);
    }

    #[test]
    fn empty_keys_the_user_had_stay() {
        for original in [
            "{\"hooks\": {}, \"a\": 1}",
            "{\"hooks\": {\"Stop\": []}, \"a\": 1}",
            "{\"hooks\": {\"Stop\": [], \"SessionStart\": []}}",
        ] {
            let (_, removed) = round_trip(original);

            assert_eq!(removed.text, original);
        }
    }

    #[test]
    fn only_what_archer_added_is_recorded_as_added() {
        let addition = add(r#"{"hooks": {"Stop": [], "SessionStart": [1]}}"#).unwrap();

        assert_eq!(
            addition.added_keys,
            [
                SettingsKey::Event(HookEvent::PostToolUse),
                SettingsKey::Event(HookEvent::PostToolUseFailure),
                SettingsKey::Event(HookEvent::UserPromptSubmit),
            ]
        );
        assert_eq!(addition.holding_archers, []);
    }

    #[test]
    fn a_minified_document_round_trips() {
        let original =
            r#"{"a":[1,2],"hooks":{"Stop":[{"hooks":[{"type":"command","command":"x"}]}]}}"#;

        let (_, removed) = round_trip(original);

        assert_eq!(removed.text, original);
    }

    #[test]
    fn crlf_and_tabs_are_kept_and_followed() {
        let original = "{\r\n\t\"a\": 1\r\n}\r\n";

        let (added, removed) = round_trip(original);

        assert!(added.contains(",\r\n\t\"hooks\": {\r\n\t\t\"PostToolUse\": [\r\n"), "{added:?}");
        assert!(!added.replace("\r\n", "").contains('\n'), "{added:?}");
        assert_eq!(removed.text, original);
    }

    #[test]
    fn only_events_without_archers_hook_get_one() {
        let original = json!({
            "hooks": {
                "Stop": [{"hooks": [{"type": "command", "command": "archer hook claude stop"}]}]
            }
        })
        .to_string();

        let addition = add(&original).unwrap();

        let value = parsed(&addition.text.unwrap());
        assert_eq!(value["hooks"]["Stop"].as_array().unwrap().len(), 1);
        assert_eq!(value["hooks"]["SessionStart"], json!([CLAUDE.group(HookEvent::SessionStart)]));
        assert_eq!(
            addition.holding_archers,
            [SettingsKey::Event(HookEvent::Stop), SettingsKey::Hooks]
        );
    }

    #[test]
    fn a_hook_that_looks_like_archers_is_left_alone_and_reported() {
        for command in [
            "/usr/local/bin/archer hook claude stop",
            "archer  hook claude stop",
            "archer hook claude session-start",
        ] {
            let original = json!({
                "hooks": { "Stop": [{"hooks": [{"type": "command", "command": command}]}] }
            })
            .to_string();

            let addition = add(&original).unwrap();
            let value = parsed(addition.text.as_ref().unwrap());

            assert_eq!(addition.lookalikes, [(HookEvent::Stop, command.to_owned())]);
            assert_eq!(value["hooks"]["Stop"].as_array().unwrap().len(), 1, "{command}");
            let removed = remove(&addition.text.unwrap(), &addition.added_keys).unwrap().unwrap();
            assert_eq!(removed.text, original, "{command}");
        }
    }

    #[test]
    fn a_command_with_more_arguments_is_the_users() {
        let original = json!({
            "hooks": { "Stop": [{"hooks": [{"type": "command", "command": "archer hook claude stop --x"}]}] }
        })
        .to_string();

        let addition = add(&original).unwrap();

        assert_eq!(addition.lookalikes, []);
        assert_eq!(parsed(&addition.text.unwrap())["hooks"]["Stop"].as_array().unwrap().len(), 2);
    }

    #[test]
    fn removal_takes_only_archers_exact_hooks_under_their_own_event() {
        let original = json!({
            "hooks": {
                "Stop": [
                    {"hooks": [
                        {"type": "command", "command": "say before"},
                        {"type": "command", "command": "archer hook claude stop"},
                        {"type": "command", "command": "/opt/bin/archer hook claude stop"}
                    ]},
                    {"hooks": [{"type": "command", "command": "archer hook claude stop --old"}]},
                    {"hooks": [{"type": "command", "command": "archer hook claude session-start"}]}
                ],
                "Notification": [{"hooks": [{"type": "command", "command": "archer hook claude stop"}]}]
            }
        });

        let removed = remove(&serde_json::to_string_pretty(&original).unwrap(), &all_keys())
            .unwrap()
            .unwrap();

        let mut expected = original;
        expected["hooks"]["Stop"][0]["hooks"].as_array_mut().unwrap().remove(1);
        assert_eq!(parsed(&removed.text), expected);
        assert!(!removed.empty);
    }

    #[test]
    fn a_document_without_archers_hooks_has_nothing_to_remove() {
        for text in ["{}", r#"{"hooks": "odd"}"#, r#"{"hooks": {"Stop": [1, {"hooks": 2}]}}"#] {
            assert_eq!(remove(text, &all_keys()).unwrap(), None, "{text}");
        }
    }

    #[test]
    fn what_archer_cannot_change_safely_is_refused_and_named() {
        for (text, expected) in [
            ("", "it is not valid JSON"),
            ("{\"a\": 1,}", "it is not valid JSON"),
            ("// mine\n{}", "it is not valid JSON"),
            ("[]", "it is not a JSON object"),
            (r#"{"hooks": []}"#, "`hooks` is not an object"),
            (r#"{"hooks": {"Stop": {}}}"#, "`hooks.Stop` is not an array"),
            (r#"{"hooks": {}, "hooks": {}}"#, "`hooks` appears more than once"),
            (r#"{"hooks": {"Stop": [], "Stop": []}}"#, "`hooks.Stop` appears more than once"),
        ] {
            let error = add(text).unwrap_err().to_string();
            assert!(error.starts_with(expected), "{text}: {error}");
        }
        assert!(remove("{", &[]).unwrap_err().to_string().starts_with("it is not valid JSON"));
    }

    #[test]
    fn a_document_that_would_grow_past_the_limit_is_refused() {
        let padding = " ".repeat(MAX_BYTES - 10);
        let error = add(&format!("{{{padding}}}")).unwrap_err();

        assert_eq!(error.to_string(), format!("it is over {MAX_BYTES} bytes"));
    }

    #[test]
    fn nothing_to_add_is_said_with_no_text() {
        let full = new_document().unwrap();

        assert_eq!(
            add(&full).unwrap(),
            Addition {
                text: None,
                added_keys: Vec::new(),
                holding_archers: HookEvent::ALL
                    .map(SettingsKey::Event)
                    .into_iter()
                    .chain([SettingsKey::Hooks])
                    .collect(),
                lookalikes: Vec::new(),
            }
        );
    }

    #[test]
    fn codexs_hooks_go_under_its_own_events_and_come_out_leaving_the_file_as_it_was() {
        let original = "{\n  \"hooks\": {\n    \"PreToolUse\": []\n  }\n}\n";

        let addition = super::add(&CODEX, original).unwrap();
        let added = addition.text.unwrap();

        let value = parsed(&added);
        let events: Vec<&str> =
            value["hooks"].as_object().unwrap().keys().map(String::as_str).collect();
        assert_eq!(
            events,
            ["PreToolUse", "PostToolUse", "Stop", "UserPromptSubmit", "SessionStart"]
        );
        assert_eq!(
            value["hooks"]["Stop"],
            json!([{"hooks": [{
                "type": "command",
                "command": "archer hook codex stop",
                "timeout": 30,
                "statusMessage": "Checking Archer's findings",
            }]}])
        );
        assert_eq!(
            value["hooks"]["PostToolUse"],
            json!([{
                "matcher": "Bash",
                "hooks": [{"type": "command", "command": "archer hook codex post-tool-use", "timeout": 10}],
            }])
        );
        assert_eq!(super::add(&CODEX, &added).unwrap().text, None);
        let removed = super::remove(&CODEX, &added, &addition.added_keys).unwrap().unwrap();
        assert_eq!(removed.text, original);
    }

    #[test]
    fn another_agents_hook_is_neither_archers_nor_a_lookalike() {
        let original = json!({
            "hooks": { "Stop": [{"hooks": [{"type": "command", "command": "archer hook claude stop"}]}] }
        })
        .to_string();

        let addition = super::add(&CODEX, &original).unwrap();

        assert_eq!(addition.lookalikes, []);
        let value = parsed(addition.text.as_ref().unwrap());
        assert_eq!(value["hooks"]["Stop"].as_array().unwrap().len(), 2);
        assert_eq!(super::remove(&CODEX, &original, &[]).unwrap(), None);
    }

    #[test]
    fn a_hook_that_looks_like_archers_for_codex_is_left_alone() {
        let original = json!({
            "hooks": { "Stop": [{"hooks": [{"type": "command", "command": "/opt/bin/archer hook codex stop"}]}] }
        })
        .to_string();

        let addition = super::add(&CODEX, &original).unwrap();

        assert_eq!(
            addition.lookalikes,
            [(HookEvent::Stop, "/opt/bin/archer hook codex stop".to_owned())]
        );
    }
}
