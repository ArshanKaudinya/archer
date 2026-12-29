//! Archer's instructions for an agent: a block in a markdown file the agent reads, between
//! two marker comments, such as `CLAUDE.local.md` for Claude Code or Codex's own
//! `AGENTS.md`.
//!
//! The rest of the file is the user's. Archer changes only its block, through a new file
//! renamed over the old one, and leaves a file whose markers were edited alone.

use std::ops::Range;
use std::path::{Path, PathBuf};

use super::file::{
    ATTEMPTS, TextFile, Unfaithful, Written, kept_changing, read_capped, read_capped_following,
    remove_unchanged, remove_unchanged_following, replace, replace_following,
};
use super::metadata_if_exists;
use super::{Created, Deleted, InstallError, Instructions, InstructionsProblem, Notice, Undo};

pub(super) const BEGIN: &str = "<!-- archer:begin -->";

pub(super) const END: &str = "<!-- archer:end -->";

/// What writing `block` into a file takes, if allowed.
pub(super) enum Plan {
    /// The block is there and current.
    Current,
    LeftAlone(InstructionsProblem),
    Write(Write),
}

pub(super) enum Write {
    Create,
    Replace {
        file: TextFile,
        /// The file with the current block.
        edited: String,
    },
}

/// What writing `block` into the file at `path` takes. A file git tracks, as `tracked`
/// says, is left alone.
///
/// # Errors
///
/// [`InstallError::Io`] when the file cannot be read.
pub(super) fn plan(path: &Path, block: &str, tracked: bool) -> Result<Plan, InstallError> {
    plan_in(path, block, tracked, false)
}

/// As [`plan`], following a link at `path`'s parent.
pub(super) fn plan_following(
    path: &Path,
    block: &str,
    tracked: bool,
) -> Result<Plan, InstallError> {
    plan_in(path, block, tracked, true)
}

fn plan_in(path: &Path, block: &str, tracked: bool, follow: bool) -> Result<Plan, InstallError> {
    if tracked {
        return Ok(Plan::LeftAlone(InstructionsProblem::Tracked));
    }
    let file = match read(path, follow)? {
        Found::Missing => return Ok(Plan::Write(Write::Create)),
        Found::Unusable(problem) => return Ok(Plan::LeftAlone(problem)),
        Found::File(file) => file,
    };
    let edited = match find_block(&file.text) {
        Block::Edited => return Ok(Plan::LeftAlone(InstructionsProblem::MarkersEdited)),
        Block::At(range) if file.text[range.clone()] == *block => return Ok(Plan::Current),
        Block::At(range) => {
            format!("{}{block}{}", &file.text[..range.start], &file.text[range.end..])
        }
        Block::Absent => with_block(&file.text, block),
    };
    Ok(match file.replaceable() {
        Ok(()) => Plan::Write(Write::Replace { file, edited }),
        Err(problem) => Plan::LeftAlone(problem.into()),
    })
}

/// What `init` does with an agent's instructions, given its [`Plan`], what the user said,
/// and whether Archer recorded writing them.
pub(super) enum Decision {
    /// Nothing, and nothing to say.
    Nothing,
    /// They are current and Archer's.
    Installed,
    /// They are current, but Archer did not write them, so they are never Archer's.
    NotArchers,
    LeftAlone(InstructionsProblem),
    /// They are missing or out of date, but nobody could be asked.
    NotAsked,
    Write(Write),
}

pub(super) fn decide(plan: Plan, instructions: Instructions, recorded: bool) -> Decision {
    match (plan, instructions) {
        (_, Instructions::Decline) => Decision::Nothing,
        // Only a block Archer wrote is Archer's to remove.
        (Plan::Current, _) if recorded => Decision::Installed,
        (Plan::Current, Instructions::Add) => Decision::NotArchers,
        (Plan::Current, _) => Decision::Nothing,
        (Plan::LeftAlone(problem), _) => Decision::LeftAlone(problem),
        (Plan::Write(_), Instructions::Unasked) => Decision::NotAsked,
        (Plan::Write(write), Instructions::Add) => Decision::Write(write),
    }
}

/// Removes the block from the file at `path`, with the blank line Archer put before it, and
/// the file too once nothing else is left in it, if Archer `created` it. A file Archer
/// cannot change is kept, with the notice `kept` makes of it.
///
/// # Errors
///
/// [`InstallError::Io`] when the file cannot be read or changed.
pub(super) fn uninstall(
    staging: &Path,
    path: &Path,
    created: Created,
    kept: fn(PathBuf, InstructionsProblem) -> Notice,
) -> Result<Undo<Deleted>, InstallError> {
    uninstall_in(staging, path, created, kept, false)
}

/// As [`uninstall`], following a link at `path`'s parent.
pub(super) fn uninstall_following(
    staging: &Path,
    path: &Path,
    created: Created,
    kept: fn(PathBuf, InstructionsProblem) -> Notice,
) -> Result<Undo<Deleted>, InstallError> {
    uninstall_in(staging, path, created, kept, true)
}

fn uninstall_in(
    staging: &Path,
    path: &Path,
    created: Created,
    kept: fn(PathBuf, InstructionsProblem) -> Notice,
    follow: bool,
) -> Result<Undo<Deleted>, InstallError> {
    let keep = |problem| Ok(Undo::Kept(kept(path.to_owned(), problem)));
    for _ in 0..ATTEMPTS {
        let file = match read(path, follow)? {
            Found::Missing => return Ok(Undo::Gone),
            Found::Unusable(problem) => return keep(problem),
            Found::File(file) => file,
        };
        let range = match find_block(&file.text) {
            Block::Absent => return Ok(Undo::Gone),
            Block::Edited => return keep(InstructionsProblem::MarkersEdited),
            Block::At(range) => range,
        };
        if let Err(problem) = file.replaceable() {
            return keep(problem.into());
        }
        let without = without_block(&file.text, range);
        let delete = without.trim().is_empty() && created != Created::Nothing;
        let written = if delete {
            if follow {
                remove_unchanged_following(path, file.text.as_bytes())?
            } else {
                remove_unchanged(path, file.text.as_bytes())?
            }
        } else if follow {
            replace_following(staging, path, file.text.as_bytes(), without.as_bytes(), file.mode)?
        } else {
            replace(staging, path, file.text.as_bytes(), without.as_bytes(), file.mode)?
        };
        if written == Written::Done {
            return Ok(Undo::Done(if delete { Deleted::File } else { Deleted::Nothing }));
        }
    }
    Err(kept_changing(path))
}

enum Found {
    Missing,
    Unusable(InstructionsProblem),
    File(TextFile),
}

impl From<Unfaithful> for InstructionsProblem {
    fn from(problem: Unfaithful) -> Self {
        match problem {
            Unfaithful::ReadOnly => Self::ReadOnly,
            Unfaithful::HardLinked => Self::HardLinked,
        }
    }
}

/// The file at `path`. Only a regular file is read, so that a link cannot point Archer at a
/// file elsewhere, and only up to a size.
fn read(path: &Path, follow: bool) -> Result<Found, InstallError> {
    let Some(metadata) = metadata_if_exists(path)? else {
        return Ok(Found::Missing);
    };
    if !metadata.is_file() {
        return Ok(Found::Unusable(InstructionsProblem::NotAFile));
    }
    let content = if follow { read_capped_following(path)? } else { read_capped(path)? };
    let Some(content) = content else {
        return Ok(Found::Unusable(InstructionsProblem::TooLarge));
    };
    let Ok(text) = String::from_utf8(content) else {
        return Ok(Found::Unusable(InstructionsProblem::NotUtf8));
    };
    Ok(Found::File(TextFile::new(text, &metadata)))
}

/// Where Archer's block is in a file.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Block {
    Absent,
    /// From the start of the line of its first marker to the end of the line of its last.
    At(Range<usize>),
    /// The markers are not each once on a line of their own, in order.
    Edited,
}

pub(super) fn find_block(text: &str) -> Block {
    let marker_lines = |marker: &str| -> Vec<Range<usize>> {
        let mut start = 0;
        let mut found = Vec::new();
        for line in text.split_inclusive('\n') {
            if line.trim_end_matches(['\n', '\r']) == marker {
                found.push(start..start + line.len());
            }
            start += line.len();
        }
        found
    };
    let mentions = text.matches("archer:begin").count() + text.matches("archer:end").count();
    match (marker_lines(BEGIN).as_slice(), marker_lines(END).as_slice()) {
        ([], []) if mentions == 0 => Block::Absent,
        ([begin], [end]) if begin.end <= end.start && mentions == 2 => {
            Block::At(begin.start..end.end)
        }
        _ => Block::Edited,
    }
}

/// `text` with `block` after it, past a blank line when it has text.
fn with_block(text: &str, block: &str) -> String {
    let separator = if text.is_empty() {
        ""
    } else if text.ends_with('\n') {
        "\n"
    } else {
        "\n\n"
    };
    format!("{text}{separator}{block}")
}

/// `text` without the block at `range`. A block at the end goes with the blank line before
/// it, which [`with_block`] put there.
fn without_block(text: &str, range: Range<usize>) -> String {
    let (before, after) = (&text[..range.start], &text[range.end..]);
    if after.is_empty()
        && let Some(before) = before.strip_suffix('\n')
        && before.ends_with('\n')
    {
        return before.to_owned();
    }
    format!("{before}{after}")
}

#[cfg(test)]
mod tests {
    use super::{BEGIN, Block, END, find_block, with_block, without_block};
    use crate::install::claude::instructions::BLOCK;

    #[test]
    fn a_users_text_ending_in_a_newline_comes_back_exactly() {
        for original in ["", "# Mine\n", "# Mine\n\n", "a\r\nb\r\n"] {
            let with = with_block(original, BLOCK);

            let Block::At(range) = find_block(&with) else { panic!("no block in {with:?}") };
            assert_eq!(without_block(&with, range), original, "{original:?}");
        }
    }

    #[test]
    fn a_users_text_without_a_last_newline_gets_one_back() {
        let with = with_block("# Mine", BLOCK);

        assert_eq!(with, format!("# Mine\n\n{BLOCK}"));
        let Block::At(range) = find_block(&with) else { panic!("no block") };
        assert_eq!(without_block(&with, range), "# Mine\n");
    }

    #[test]
    fn text_after_a_moved_block_stays_where_it_is() {
        let text = format!("# Mine\n\n{BLOCK}\n# More of mine\n");

        let Block::At(range) = find_block(&text) else { panic!("no block") };

        assert_eq!(without_block(&text, range), "# Mine\n\n\n# More of mine\n");
    }

    #[test]
    fn markers_that_are_not_each_alone_on_a_line_once_and_in_order_are_edited() {
        let edited = [
            format!("{BEGIN}\ntext\n"),
            format!("text\n{END}\n"),
            format!("{END}\n{BEGIN}\n"),
            format!("{BEGIN}\n{BEGIN}\n{END}\n"),
            format!("{BEGIN} mine\ntext\n{END}\n"),
            format!("{BEGIN}\ntext\n{END}\n<!-- archer:end, said twice -->\n"),
        ];
        for text in edited {
            assert_eq!(find_block(&text), Block::Edited, "{text:?}");
        }
        assert_eq!(find_block("# Mine\n"), Block::Absent);
    }
}
