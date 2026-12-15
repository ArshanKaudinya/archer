//! Recognising a shell command that makes a git commit, and git's summary of the commit it
//! made in what the command printed.

use crate::git::CommitId;

/// Git's own options that take their value as the next word, as in `git -C dir commit`.
const GIT_OPTIONS_WITH_VALUE: [&str; 7] =
    ["-C", "-c", "--git-dir", "--work-tree", "--namespace", "--config-env", "--super-prefix"];

/// The short options of `git commit` that take a value, which the rest of a cluster such as
/// `-qam` is when it follows one.
const COMMIT_OPTIONS_WITH_VALUE: [char; 7] = ['m', 'F', 'C', 'c', 't', 'S', 'u'];

/// Shells whose `-c` argument is a script, which may run `git commit` in turn.
const SHELLS: [&str; 4] = ["sh", "bash", "zsh", "dash"];

/// The fewest hex digits git abbreviates a commit id to.
const MIN_ABBREV: usize = 4;

/// How a command that runs `git commit` shows the commit it makes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CommitCommand {
    /// Every `git commit` in it prints git's summary of the commit it makes,
    /// `[<branch> <abbrev>] <subject>`, unless its output goes elsewhere.
    Summarised,
    /// A `git commit` in it is given `-q` or `--quiet`, so it prints no summary.
    Quiet,
}

/// Whether `command` runs `git commit` anywhere, and how it shows the commit: after `&&`,
/// `;` or `|`, inside `$( )`, with git's own options before `commit`, such as
/// `git -C dir commit`, and inside a script run by `sh -c` (or `bash`, `zsh`, `dash`) or
/// `eval`. Other quoted text is never looked into, so `echo "git commit"` does not match.
///
/// This is a cheap filter, not a shell parser, and it errs towards yes: unquoted `git` and
/// `commit` given to another program, as in `echo git commit`, match too. A caller confirms
/// that a commit was really made, as with [`summarises`].
#[must_use]
pub fn git_commit(command: &str) -> Option<CommitCommand> {
    let invocations = commit_invocations(command);
    if invocations.is_empty() {
        None
    } else if invocations.iter().any(|arguments| is_quiet(arguments)) {
        Some(CommitCommand::Quiet)
    } else {
        Some(CommitCommand::Summarised)
    }
}

/// Whether `output`, text a command printed, holds git's summary of `commit` at the start of
/// a line, `[<branch> <abbrev>] <subject>`, as `git commit` prints it for the commit it
/// made, `[detached HEAD <abbrev>]` and `[<branch> (root-commit) <abbrev>]` included.
#[must_use]
pub fn summarises(output: &str, commit: &CommitId) -> bool {
    let names_commit = |inside: &str| {
        let mut words = inside.split_whitespace();
        let abbrev = words.next_back().unwrap_or_default();
        words.next().is_some()
            && abbrev.len() >= MIN_ABBREV
            && abbrev.bytes().all(|byte| byte.is_ascii_hexdigit())
            && commit.as_str().starts_with(abbrev)
    };
    output.lines().any(|line| {
        line.trim_start()
            .strip_prefix('[')
            .is_some_and(|rest| rest.match_indices(']').any(|(end, _)| names_commit(&rest[..end])))
    })
}

/// The arguments after `commit` of each `git commit` that `command` runs, those of the
/// scripts it runs included.
fn commit_invocations(command: &str) -> Vec<Vec<String>> {
    let mut invocations = Vec::new();
    for words in simple_commands(command) {
        invocations.extend(commit_arguments(&words));
        for script in scripts(&words) {
            invocations.extend(commit_invocations(&script));
        }
    }
    invocations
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

/// Whether `arguments`, given to `git commit`, make it quiet: `--quiet`, or `-q` alone or in
/// a cluster of short options before one that takes a value, as in `-qam`.
fn is_quiet(arguments: &[String]) -> bool {
    arguments.iter().any(|argument| {
        argument == "--quiet"
            || argument.strip_prefix('-').is_some_and(|flags| {
                !flags.starts_with('-')
                    && flags
                        .chars()
                        .take_while(|flag| !COMMIT_OPTIONS_WITH_VALUE.contains(flag))
                        .any(|flag| flag == 'q')
            })
    })
}

/// The scripts a simple command runs: the argument of a shell's `-c`, and what `eval` is
/// given. Each is shorter than the command, so looking into them ends.
fn scripts(words: &[String]) -> Vec<String> {
    let mut scripts = Vec::new();
    for (at, word) in words.iter().enumerate() {
        let rest = &words[at + 1..];
        if word == "eval" {
            scripts.push(rest.join(" "));
        } else if SHELLS.contains(&base_name(word))
            && let Some(script) = shell_script(rest)
        {
            scripts.push(script.clone());
        }
    }
    scripts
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
    let mut chars = command.chars();
    while let Some(c) = chars.next() {
        match c {
            ';' | '&' | '|' | '(' | ')' | '`' | '\n' => {
                end_word(&mut commands, &mut word);
                commands.push(Vec::new());
            }
            c if c.is_whitespace() => end_word(&mut commands, &mut word),
            '\'' => word.get_or_insert_default().extend(chars.by_ref().take_while(|&c| c != '\'')),
            '"' => {
                let word = word.get_or_insert_default();
                while let Some(c) = chars.next() {
                    match c {
                        '"' => break,
                        '\\' => word.extend(chars.next()),
                        c => word.push(c),
                    }
                }
            }
            '\\' => word.get_or_insert_default().extend(chars.next()),
            c => word.get_or_insert_default().push(c),
        }
    }
    end_word(&mut commands, &mut word);
    commands
}

fn end_word(commands: &mut [Vec<String>], word: &mut Option<String>) {
    if let (Some(word), Some(command)) = (word.take(), commands.last_mut()) {
        command.push(word);
    }
}

#[cfg(test)]
mod tests {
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
            "git commit --dry-run",
            "git commit -m x && grep -q done log",
        ] {
            assert_eq!(git_commit(command), Some(CommitCommand::Summarised), "{command:?}");
        }
    }

    fn commit() -> CommitId {
        "3c697c4b19ecc7206f4cb0844a344912f78fba25".parse().unwrap()
    }

    #[test]
    fn gits_summary_of_the_commit_is_found_on_a_line_of_its_own() {
        for output in [
            "[main 3c697c4] Fix the refund\n 1 file changed, 2 insertions(+)\n",
            "[main (root-commit) 3c697c4] First\n",
            "[detached HEAD 3c69] Fix\n",
            "[feature/a]b 3c697c4b19ec] Fix [ci skip]\n",
            "Running the pre-commit hook\nok\n[main 3c697c4] Fix\n",
            "  [main 3c697c4] Fix",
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
            "Fixed in [main 3c697c4] earlier\n",
            "[main 3C697C4] Not how git prints it\n",
        ] {
            assert!(!summarises(output, &commit()), "{output:?}");
        }
    }
}
