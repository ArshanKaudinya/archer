use std::fmt;

/// Why a `site.conf` cannot be used. Lines are counted from 1.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SettingsError {
    NotAnAssignment { line: usize },
    InvalidPostsPerPage { line: usize },
    UnknownKey { line: usize, key: String },
    MissingTitle,
}

impl fmt::Display for SettingsError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotAnAssignment { line } => write!(f, "line {line}: expected key = value"),
            Self::InvalidPostsPerPage { line } => {
                write!(f, "line {line}: posts_per_page must be at least 1")
            }
            Self::UnknownKey { line, key } => write!(f, "line {line}: unknown key {key}"),
            Self::MissingTitle => write!(f, "title is missing"),
        }
    }
}

impl std::error::Error for SettingsError {}
