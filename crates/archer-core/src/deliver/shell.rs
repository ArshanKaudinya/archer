//! Recognising a shell command that makes a git commit.

/// Git's own options that take their value as the next word, as in `git -C dir commit`.
const GIT_OPTIONS_WITH_VALUE: [&str; 7] =
    ["-C", "-c", "--git-dir", "--work-tree", "--namespace", "--config-env", "--super-prefix"];

/// Shells whose `-c` argument is a script, which may run `git commit` in turn.
const SHELLS: [&str; 4] = ["sh", "bash", "zsh", "dash"];

/// Whether `command` runs `git commit` anywhere: after `&&`, `;` or `|`, inside `$( )`, with
/// git's own options before `commit`, such as `git -C dir commit`, and inside a script run
/// by `sh -c` (or `bash`, `zsh`, `dash`) or `eval`. Other quoted text is never looked into,
/// so `echo "git commit"` does not match.
///
/// This is a cheap filter, not a shell parser, and it errs towards yes: unquoted `git` and
/// `commit` given to another program, as in `echo git commit`, match too. A caller confirms
/// that a commit was really made.
#[must_use]
pub fn runs_git_commit(command: &str) -> bool {
    simple_commands(command)
        .iter()
        .any(|words| invokes_git_commit(words) || scripts(words).iter().any(|s| runs_git_commit(s)))
}

fn invokes_git_commit(words: &[String]) -> bool {
    words
        .iter()
        .enumerate()
        .any(|(at, word)| is_git(word) && subcommand(&words[at + 1..]) == Some("commit"))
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

/// The first word after git's own options.
fn subcommand(args: &[String]) -> Option<&str> {
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        if GIT_OPTIONS_WITH_VALUE.contains(&arg.as_str()) {
            args.next();
        } else if !arg.starts_with('-') {
            return Some(arg);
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
    use super::runs_git_commit;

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
            assert!(runs_git_commit(command), "{command:?} was not recognised");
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
            assert!(!runs_git_commit(command), "{command:?} was taken for a commit");
        }
    }

    #[test]
    fn unquoted_words_that_only_mention_a_commit_match_by_design() {
        assert!(runs_git_commit("echo git commit"));
    }
}
