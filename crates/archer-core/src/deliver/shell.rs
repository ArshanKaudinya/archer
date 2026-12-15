//! Recognising a shell command that makes a git commit, and git's summary of the commit it
//! made in what the command printed.

use std::iter::Peekable;
use std::str::Chars;

use crate::git::CommitId;

/// Git's own options that take their value as the next word, as in `git -C dir commit`.
const GIT_OPTIONS_WITH_VALUE: [&str; 7] =
    ["-C", "-c", "--git-dir", "--work-tree", "--namespace", "--config-env", "--super-prefix"];

/// The short options of `git commit` that take a value, which the rest of a cluster such as
/// `-qam` is when it follows one.
const COMMIT_OPTIONS_WITH_VALUE: [char; 7] = ['m', 'F', 'C', 'c', 't', 'S', 'u'];

/// The short options of `git commit` whose value, when the cluster ends with them, is the
/// next word. `-S` and `-u` take theirs only within the cluster.
const COMMIT_OPTIONS_WITH_NEXT_WORD_VALUE: [char; 5] = ['m', 'F', 'C', 'c', 't'];

/// The long options of `git commit` whose value, without `=`, is the next word.
const COMMIT_LONG_OPTIONS_WITH_VALUE: [&str; 12] = [
    "message",
    "file",
    "author",
    "date",
    "reuse-message",
    "reedit-message",
    "fixup",
    "squash",
    "template",
    "cleanup",
    "trailer",
    "pathspec-from-file",
];

/// The long options of `git commit` that make it print help or a status instead of
/// committing: `--short`, `--porcelain` and `--long` imply `--dry-run`.
const NO_COMMIT_LONG_OPTIONS: [&str; 6] = ["dry-run", "help", "short", "porcelain", "long", "null"];

/// The short options of `git commit` that make it print help or a status instead of
/// committing: `-z`, the short form of `--null`, implies `--porcelain`.
const NO_COMMIT_SHORT_OPTIONS: [char; 2] = ['h', 'z'];

/// Shells whose `-c` argument is a script, which may run `git commit` in turn.
const SHELLS: [&str; 4] = ["sh", "bash", "zsh", "dash"];

/// The most words of scripts, each script counting one more, read for one command. Every
/// `eval` runs the words after it as a script that may hold another `eval`, so reading them
/// all costs twice as much for each `eval` in a row; an agent's real command reads a few
/// hundred at most, in well under a millisecond.
const MAX_SCRIPT_WORDS: usize = 10_000;

/// Reading a command's scripts reached [`MAX_SCRIPT_WORDS`].
struct TooManyScriptWords;

/// The fewest hex digits git abbreviates a commit id to.
const MIN_ABBREV: usize = 4;

/// How a command that runs `git commit` shows the commit it makes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CommitCommand {
    /// Every `git commit` in it that commits prints git's summary of the commit it makes,
    /// `[<branch> <abbrev>] <subject>`, unless its output goes elsewhere.
    Summarised,
    /// A `git commit` in it that commits is given `-q` or `--quiet`, so it prints no summary.
    Quiet,
}

/// Whether `command` runs a `git commit` that commits, and how it shows the commit: after
/// `&&`, `;` or `|`, inside `$( )`, with git's own options before `commit`, such as
/// `git -C dir commit`, and inside a script run by `sh -c` (or `bash`, `zsh`, `dash`) or
/// `eval`. Other quoted text is never looked into, so `echo "git commit"` does not match.
/// A `$( )` inside double quotes, here-documents in it included, is one word with the text
/// around it, as in Claude Code's `git commit -m "$(cat <<'EOF' … EOF\n)"`.
/// A `git commit` given `--dry-run`, `-h`, `--help`, `--short`, `--porcelain`, `--long`,
/// `-z` or `--null`, written in full, commits nothing and does not count, unless its words
/// show that this reading lost track of the quoting. A command whose scripts hold more than
/// 10,000 words is not read further, and counts as a commit.
///
/// This is a cheap filter, not a shell parser, and it errs towards yes: unquoted `git` and
/// `commit` given to another program, as in `echo git commit`, match too. A caller confirms
/// that a commit was really made, as with [`summarises`].
#[must_use]
pub fn git_commit(command: &str) -> Option<CommitCommand> {
    let mut words_left = MAX_SCRIPT_WORDS;
    let Ok(invocations) = commit_invocations(command, &mut words_left) else {
        return Some(CommitCommand::Summarised);
    };
    let committing: Vec<Vec<CommitOption<'_>>> = invocations
        .iter()
        .map(|arguments| (lost_track(arguments), commit_options(arguments)))
        .filter(|(lost, options)| *lost || !options.iter().any(CommitOption::makes_no_commit))
        .map(|(_, options)| options)
        .collect();
    if committing.is_empty() {
        None
    } else if committing.iter().flatten().any(CommitOption::is_quiet) {
        Some(CommitCommand::Quiet)
    } else {
        Some(CommitCommand::Summarised)
    }
}

/// Whether `output`, text a command printed, holds git's summary of `commit`,
/// `[<branch> <abbrev>] <subject>`, as `git commit` prints it for the commit it made,
/// `[detached HEAD <abbrev>]` and `[<branch> (root-commit) <abbrev>]` included. The summary
/// may start the text or follow whitespace, a quote or an escaped `\n`, so that it is
/// found in output an agent wrapped in JSON.
#[must_use]
pub fn summarises(output: &str, commit: &CommitId) -> bool {
    let mut open = None;
    for (at, byte) in output.bytes().enumerate() {
        match byte {
            b'[' => open = may_start_summary(&output[..at]).then_some(at + 1),
            b']' => {
                if open.is_some_and(|start| names_commit(&output[start..at], commit)) {
                    return true;
                }
            }
            b'\n' | b'\\' => open = None,
            _ => {}
        }
    }
    false
}

/// Whether a summary may start right after `before`. A branch name holds no `[`, newline or
/// backslash, so only the last `[` of a line can open a summary.
fn may_start_summary(before: &str) -> bool {
    before.is_empty()
        || before.ends_with(|c: char| c.is_whitespace() || c == '"' || c == '\'')
        || before.ends_with("\\n")
}

/// Whether `inside`, the text between a summary's brackets, ends with a word naming
/// `commit` after at least one other word. Only as many characters as an id has are read
/// back, so that output full of brackets is still read in linear time.
fn names_commit(inside: &str, commit: &CommitId) -> bool {
    let id = commit.as_str();
    let hex = inside.bytes().rev().take_while(u8::is_ascii_hexdigit).take(id.len() + 1).count();
    let (before, abbrev) = inside.split_at(inside.len() - hex);
    (MIN_ABBREV..=id.len()).contains(&hex)
        && id.starts_with(abbrev)
        && before.ends_with(' ')
        && !before.trim_end().is_empty()
}

/// The arguments after `commit` of each `git commit` that `command` runs, those of the
/// scripts it runs included, reading at most `words_left` more words of scripts.
fn commit_invocations(
    command: &str,
    words_left: &mut usize,
) -> Result<Vec<Vec<String>>, TooManyScriptWords> {
    let mut invocations = Vec::new();
    for words in simple_commands(command) {
        invocations.extend(commit_arguments(&words));
        for script in scripts(&words, words_left)? {
            invocations.extend(commit_invocations(&script, words_left)?);
        }
    }
    Ok(invocations)
}

/// The arguments after `commit` of each `git commit` among the words of a simple command.
fn commit_arguments(words: &[String]) -> Vec<Vec<String>> {
    words
        .iter()
        .enumerate()
        .filter(|(_, word)| is_git(word))
        .filter_map(|(at, _)| {
            let rest = &words[at + 1..];
            let subcommand = subcommand_at(rest)?;
            (rest[subcommand] == "commit").then(|| rest[subcommand + 1..].to_vec())
        })
        .collect()
}

/// An option given to `git commit`, without its value.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CommitOption<'a> {
    /// `--name` or `--name=value`, by its name.
    Long(&'a str),
    /// One option of a cluster such as `-qam`.
    Short(char),
}

impl CommitOption<'_> {
    fn is_quiet(&self) -> bool {
        matches!(self, Self::Long("quiet") | Self::Short('q'))
    }

    fn makes_no_commit(&self) -> bool {
        match self {
            Self::Long(name) => NO_COMMIT_LONG_OPTIONS.contains(name),
            Self::Short(flag) => NO_COMMIT_SHORT_OPTIONS.contains(flag),
        }
    }
}

/// Whether the words given to a `git commit` show that reading the command lost track of
/// its quoting: a `$(` without its `)`, or an option holding whitespace, which a shell
/// would have split. Its options then cannot be told apart from text in its message.
fn lost_track(arguments: &[String]) -> bool {
    arguments.iter().any(|word| {
        word.find("$(").is_some_and(|at| !word[at..].contains(')'))
            || (word.starts_with('-') && word.contains(char::is_whitespace))
    })
}

/// The options among `arguments`, given to `git commit`, each short option of a cluster on
/// its own, leaving out the values they take and everything after `--`. Git reads options
/// after other arguments too.
fn commit_options(arguments: &[String]) -> Vec<CommitOption<'_>> {
    let mut options = Vec::new();
    let mut arguments = arguments.iter();
    while let Some(argument) = arguments.next() {
        if argument == "--" {
            break;
        }
        if let Some(long) = argument.strip_prefix("--") {
            let (name, value) = long.split_once('=').unzip();
            let name = name.unwrap_or(long);
            options.push(CommitOption::Long(name));
            if value.is_none() && COMMIT_LONG_OPTIONS_WITH_VALUE.contains(&name) {
                arguments.next();
            }
        } else if let Some(flags) = argument.strip_prefix('-') {
            for (at, flag) in flags.char_indices() {
                options.push(CommitOption::Short(flag));
                if COMMIT_OPTIONS_WITH_VALUE.contains(&flag) {
                    let ends_cluster = at + flag.len_utf8() == flags.len();
                    if ends_cluster && COMMIT_OPTIONS_WITH_NEXT_WORD_VALUE.contains(&flag) {
                        arguments.next();
                    }
                    break;
                }
            }
        }
    }
    options
}

/// The scripts a simple command runs: the argument of a shell's `-c`, and what `eval` is
/// given. Each is shorter than the command, so looking into them ends. Each script's words,
/// and one for the script, are taken from `words_left` before it is made.
fn scripts(words: &[String], words_left: &mut usize) -> Result<Vec<String>, TooManyScriptWords> {
    let mut scripts = Vec::new();
    for (at, word) in words.iter().enumerate() {
        let rest = &words[at + 1..];
        if word == "eval" {
            take_words(words_left, rest.len())?;
            scripts.push(rest.join(" "));
        } else if SHELLS.contains(&base_name(word))
            && let Some(script) = shell_script(rest)
        {
            take_words(words_left, script.split_whitespace().count())?;
            scripts.push(script.clone());
        }
    }
    Ok(scripts)
}

/// Takes a script of `words` words, and one for the script itself, from `words_left`.
fn take_words(words_left: &mut usize, words: usize) -> Result<(), TooManyScriptWords> {
    *words_left = words_left.checked_sub(words.saturating_add(1)).ok_or(TooManyScriptWords)?;
    Ok(())
}

/// The word after `-c`, or after a cluster of short options that includes it such as
/// `-lc`, among the shell's options.
fn shell_script(args: &[String]) -> Option<&String> {
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        match arg.strip_prefix('-') {
            Some(long) if long.starts_with('-') => {}
            Some(flags) if flags.contains('c') => return args.next(),
            Some(_) => {}
            None => return None,
        }
    }
    None
}

fn base_name(word: &str) -> &str {
    word.rsplit('/').next().unwrap_or(word)
}

fn is_git(word: &str) -> bool {
    base_name(word) == "git"
}

/// The index of the first word after git's own options.
fn subcommand_at(args: &[String]) -> Option<usize> {
    let mut args = args.iter().enumerate();
    while let Some((at, arg)) = args.next() {
        if GIT_OPTIONS_WITH_VALUE.contains(&arg.as_str()) {
            args.next();
        } else if !arg.starts_with('-') {
            return Some(at);
        }
    }
    None
}

/// The words of each simple command in `command`, with quotes removed. Operators, pipes,
/// parentheses and backquotes end a command.
fn simple_commands(command: &str) -> Vec<Vec<String>> {
    let mut commands = vec![Vec::new()];
    let mut word: Option<String> = None;
    let mut chars = command.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            ';' | '&' | '|' | '(' | ')' | '`' | '\n' => {
                end_word(&mut commands, &mut word);
                commands.push(Vec::new());
            }
            c if c.is_whitespace() => end_word(&mut commands, &mut word),
            '\'' => word.get_or_insert_default().extend(chars.by_ref().take_while(|&c| c != '\'')),
            '"' => read_double_quoted(&mut chars, word.get_or_insert_default()),
            '\\' => word.get_or_insert_default().extend(chars.next()),
            c => word.get_or_insert_default().push(c),
        }
    }
    end_word(&mut commands, &mut word);
    commands
}

/// What is open while reading a double-quoted string, innermost last.
enum Nesting {
    /// A double-quoted string, which ends at its `"`.
    Quoted,
    /// A command substitution, `$(`, with how many of its parentheses are open.
    Substitution { parens: usize },
}

/// A here-document whose body starts on the next line.
struct HereDocument {
    delimiter: String,
    /// `<<-`, whose body and delimiter lines may start with tabs.
    strip_tabs: bool,
}

/// Reads the rest of a double-quoted string, after its `"`, into `word` without that quote
/// or its closing one. A `$( )` in it is read whole, with the quotes, parentheses and
/// here-documents inside it, as the shell reads it, so that a `"` in a commit message does
/// not end the string. It keeps what is open on a stack, so no command nests it too deep.
fn read_double_quoted(chars: &mut Peekable<Chars<'_>>, word: &mut String) {
    let mut open = vec![Nesting::Quoted];
    let mut here_documents = Vec::new();
    while let Some(c) = chars.next() {
        match open.last_mut() {
            None => return,
            Some(Nesting::Quoted) => match c {
                '"' => {
                    open.pop();
                    if open.is_empty() {
                        return;
                    }
                    word.push(c);
                }
                '\\' => word.extend(chars.next()),
                '$' if chars.next_if_eq(&'(').is_some() => {
                    word.push_str("$(");
                    open.push(Nesting::Substitution { parens: 1 });
                }
                c => word.push(c),
            },
            Some(Nesting::Substitution { parens }) => {
                word.push(c);
                match c {
                    '\\' => word.extend(chars.next()),
                    '\'' => {
                        for c in chars.by_ref() {
                            word.push(c);
                            if c == '\'' {
                                break;
                            }
                        }
                    }
                    '"' => open.push(Nesting::Quoted),
                    '(' => *parens += 1,
                    ')' => {
                        *parens -= 1;
                        if *parens == 0 {
                            open.pop();
                        }
                    }
                    '<' if chars.next_if_eq(&'<').is_some() => {
                        word.push('<');
                        here_documents.extend(read_here_document_start(chars, word));
                    }
                    '\n' => {
                        for here_document in here_documents.drain(..) {
                            read_here_document_body(chars, word, &here_document);
                        }
                    }
                    _ => {}
                }
            }
        }
    }
}

/// Reads what follows `<<` into `word`: a here-document's `-` and delimiter, unquoted, or
/// nothing for a here-string, `<<<`, which has no body.
fn read_here_document_start(
    chars: &mut Peekable<Chars<'_>>,
    word: &mut String,
) -> Option<HereDocument> {
    if chars.peek() == Some(&'<') {
        return None;
    }
    let strip_tabs = chars.next_if_eq(&'-').is_some();
    if strip_tabs {
        word.push('-');
    }
    while let Some(c) = chars.next_if(|&c| c == ' ' || c == '\t') {
        word.push(c);
    }
    let mut delimiter = String::new();
    while let Some(c) = chars.next_if(|&c| !c.is_whitespace() && !";&|()<>".contains(c)) {
        word.push(c);
        match c {
            '\'' | '"' => {
                for inner in chars.by_ref() {
                    word.push(inner);
                    if inner == c {
                        break;
                    }
                    delimiter.push(inner);
                }
            }
            '\\' => {
                if let Some(escaped) = chars.next() {
                    word.push(escaped);
                    delimiter.push(escaped);
                }
            }
            c => delimiter.push(c),
        }
    }
    (!delimiter.is_empty()).then_some(HereDocument { delimiter, strip_tabs })
}

/// Reads the body of `here_document` into `word`, up to and including its delimiter's line,
/// or to the end of the command when that line never comes.
fn read_here_document_body(
    chars: &mut Peekable<Chars<'_>>,
    word: &mut String,
    here_document: &HereDocument,
) {
    loop {
        let mut line = String::new();
        let mut ended = false;
        for c in chars.by_ref() {
            if c == '\n' {
                ended = true;
                break;
            }
            line.push(c);
        }
        word.push_str(&line);
        if ended {
            word.push('\n');
        }
        let unindented =
            if here_document.strip_tabs { line.trim_start_matches('\t') } else { &line };
        if !ended || unindented == here_document.delimiter {
            return;
        }
    }
}

fn end_word(commands: &mut [Vec<String>], word: &mut Option<String>) {
    if let (Some(word), Some(command)) = (word.take(), commands.last_mut()) {
        command.push(word);
    }
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use super::{CommitCommand, git_commit, summarises};
    use crate::git::CommitId;

    #[test]
    fn a_git_commit_is_recognised_wherever_it_runs() {
        for command in [
            "git commit -m 'Fix the refund'",
            "git add -A && git commit -m x",
            "cd repo; git commit",
            "make test || git commit --amend --no-edit",
            "git status | git commit -F -",
            "(cd repo && git commit -m x)",
            "echo done & git commit -q",
            "git commit\ngit push",
            "git -C dir commit -m x",
            "git -c user.name='Ada Author' commit -m x",
            "git -c 'user.name=Ada Author' commit -m x",
            "git --git-dir=.git --no-pager commit",
            "git --work-tree /src commit",
            "/usr/bin/git commit",
            "GIT_AUTHOR_NAME=x git commit -m y",
            "sh -c 'git add . && git commit -m x'",
            "bash -lc \"git commit -m 'x y'\"",
            "/bin/zsh -c 'cd repo; git commit'",
            "timeout 60 dash -ec 'git commit'",
            "bash --norc -c 'git commit'",
            "eval \"git commit -m x\"",
            "eval git commit",
            "git commit -m \"$(cat <<'EOF'\nFix the refund\nEOF\n)\"",
        ] {
            assert!(git_commit(command).is_some(), "{command:?} was not recognised");
        }
    }

    #[test]
    fn other_commands_are_not_mistaken_for_a_commit() {
        for command in [
            "",
            "git status",
            "git log --grep commit",
            "git log --grep=commit",
            "git show HEAD -- commit",
            "git commit-tree HEAD^{tree}",
            "git -C commit status",
            "npm run commit",
            "gitcommit",
            "legit commit",
            "echo commit git",
            "echo \"git commit\"",
            "grep -r \"git commit\" .",
            "git log --format='git commit %H'",
            "python -c 'git commit'",
            "sh script.sh 'git commit'",
            "bash -c",
            "git",
            "git -C",
        ] {
            assert_eq!(git_commit(command), None, "{command:?} was taken for a commit");
        }
    }

    #[test]
    fn unquoted_words_that_only_mention_a_commit_match_by_design() {
        assert!(git_commit("echo git commit").is_some());
    }

    #[test]
    fn a_commit_given_quiet_anywhere_is_quiet() {
        for command in [
            "git commit -q -m x",
            "git commit --quiet -m x",
            "git commit -qam x",
            "git commit -aq",
            "git add . && git commit -m x -q && cargo test",
            "git commit -m x; git commit -q --amend --no-edit",
            "sh -c 'git commit -q -m x'",
        ] {
            assert_eq!(git_commit(command), Some(CommitCommand::Quiet), "{command:?}");
        }
    }

    #[test]
    fn a_commit_without_quiet_prints_its_summary() {
        for command in [
            "git commit -m x",
            "git commit -m q",
            "git commit -mq",
            "git commit -am 'quiet please'",
            "git commit -S -m x",
            "git -q commit -m x",
            "git commit -m x && grep -q done log",
            "git commit -m -q",
            "git commit --message -q",
            "git commit -m x -- -q",
        ] {
            assert_eq!(git_commit(command), Some(CommitCommand::Summarised), "{command:?}");
        }
    }

    #[test]
    fn a_commit_given_an_option_that_makes_no_commit_is_not_one() {
        for command in [
            "git commit --dry-run",
            "git commit -a --dry-run -m x",
            "git commit -h",
            "git commit -ah",
            "git commit --help",
            "git commit --short",
            "git commit --porcelain",
            "git commit --long",
            "git commit -z",
            "git commit -az",
            "git commit --null",
            "sh -c 'git commit --dry-run'",
        ] {
            assert_eq!(git_commit(command), None, "{command:?} was taken for a commit");
        }
    }

    #[test]
    fn an_option_that_makes_no_commit_counts_only_as_an_option() {
        for command in [
            "git commit -m --dry-run",
            "git commit -m -h",
            "git commit -mh",
            "git commit -F --porcelain",
            "git commit --message --dry-run",
            "git commit --author -z -m x",
            "git commit -m x -- --dry-run",
            "git commit -Sh",
        ] {
            assert_eq!(git_commit(command), Some(CommitCommand::Summarised), "{command:?}");
        }
    }

    #[test]
    fn a_message_written_in_claude_codes_heredoc_form_is_read_as_one_word() {
        for message in [
            "Explain the \"foo -h\" output",
            "Document the \"--dry-run\" flag",
            "Say \"-z\" (or \"--null\") once",
            "Close what ) opened -h",
            "It's \"--help\" (",
        ] {
            let command = format!("git commit -m \"$(cat <<'EOF'\n{message}\nEOF\n)\"");
            assert_eq!(git_commit(&command), Some(CommitCommand::Summarised), "{command:?}");
        }
    }

    #[test]
    fn a_heredoc_inside_a_quoted_substitution_ends_only_at_its_delimiter() {
        for command in [
            "git commit -m \"$(cat <<EOF\nfoo -h\nEOF\n)\"",
            "git commit -m \"$(cat <<\"END\"\nEOF\n\" -h\nEND\n)\"",
            "git commit -m \"$(cat <<-'EOF'\n\t\" -h\n\tEOF\n)\"",
            "git commit -m \"$(printf '%s' \"$(cat <<'EOF'\n\" --dry-run\nEOF\n)\")\"",
            "git commit -m \"$(cat <<< ')' )\" && git log -h",
        ] {
            assert_eq!(git_commit(command), Some(CommitCommand::Summarised), "{command:?}");
        }
        assert_eq!(git_commit("git commit -m \"$(cat <<'EOF'\nx\nEOF\n)\" --dry-run"), None);
    }

    #[test]
    fn a_commit_whose_words_show_the_reading_lost_track_counts_as_one() {
        for command in ["git commit -m '$(cat' -h", "git commit -m x '--dry-run now'"] {
            assert_eq!(git_commit(command), Some(CommitCommand::Summarised), "{command:?}");
        }
    }

    #[test]
    fn a_command_running_more_scripts_than_are_read_counts_as_a_commit_at_once() {
        for command in [
            format!("{}git commit -m x", "eval ".repeat(40)),
            format!("{}git commit --dry-run", "eval ".repeat(40)),
            format!("eval {}git commit --dry-run", "x ".repeat(20_000)),
        ] {
            let started = Instant::now();

            let shown = git_commit(&command);

            assert!(started.elapsed() < Duration::from_secs(1), "{:?}", started.elapsed());
            assert_eq!(shown, Some(CommitCommand::Summarised));
        }
    }

    #[test]
    fn a_command_with_a_dry_run_and_a_real_commit_commits() {
        assert_eq!(
            git_commit("git commit --dry-run && git commit -q -m x"),
            Some(CommitCommand::Quiet)
        );
        assert_eq!(
            git_commit("git commit -q --dry-run && git commit -m x"),
            Some(CommitCommand::Summarised)
        );
    }

    fn commit() -> CommitId {
        "3c697c4b19ecc7206f4cb0844a344912f78fba25".parse().unwrap()
    }

    #[test]
    fn gits_summary_of_the_commit_is_found_after_a_line_start_a_quote_or_whitespace() {
        for output in [
            "[main 3c697c4] Fix the refund\n 1 file changed, 2 insertions(+)\n",
            "[main (root-commit) 3c697c4] First\n",
            "[detached HEAD 3c69] Fix\n",
            "[feature/a]b 3c697c4b19ec] Fix [ci skip]\n",
            "Running the pre-commit hook\nok\n[main 3c697c4] Fix\n",
            "  [main 3c697c4] Fix",
            "Fixed in [main 3c697c4] earlier\n",
            "{\"output\":\"[main 3c697c4] Fix\\n\"}",
            "ok\\n[main 3c697c4] Fix",
            "'[main 3c697c4] Fix'",
            "\t[main 3c697c4] Fix",
            "[main [3c697c4] Fix\n[main 3c697c4] Fix",
        ] {
            assert!(summarises(output, &commit()), "{output:?}");
        }
    }

    #[test]
    fn other_output_is_not_taken_for_the_summary() {
        for output in [
            "",
            "On branch main\nnothing to commit, working tree clean\n",
            "usage: git commit [-a | --interactive | --patch] [-s] [-v] [-u<mode>]\n",
            "git commit\n",
            "[main 9fceb02] Someone else's commit\n",
            "[main 3c6] Too short to name it\n",
            "[3c697c4] No branch\n",
            "[ 3c697c4] No branch\n",
            "[main\n3c697c4] Across lines\n",
            "[main\\n3c697c4] Across an escaped line\n",
            "[main 3C697C4] Not how git prints it\n",
            "[main 3c697c4b19ecc7206f4cb0844a344912f78fba250] Longer than the id\n",
            "[main x3c697c4] Not a word of its own\n",
            "Fixed in x[main 3c697c4] earlier\n",
        ] {
            assert!(!summarises(output, &commit()), "{output:?}");
        }
    }
}
