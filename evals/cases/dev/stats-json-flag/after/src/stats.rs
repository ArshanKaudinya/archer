use std::fs;
use std::io;

/// The counts of one text file.
pub struct Stats {
    pub lines: usize,
    pub words: usize,
    pub bytes: usize,
}

/// Counts the lines, words and bytes of the file at `path`.
pub fn of_file(path: &str) -> io::Result<Stats> {
    let text = fs::read_to_string(path)?;
    Ok(Stats {
        lines: text.lines().count(),
        words: text.split_whitespace().count(),
        bytes: text.len(),
    })
}
