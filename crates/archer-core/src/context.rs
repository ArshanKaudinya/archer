//! Gathering what the reviewer reads besides the diff.

pub mod analyzers;
mod assemble;
pub(crate) mod budget;
pub(crate) mod code;
mod covering_tests;
mod instructions;
mod intent;
mod issue;
pub(crate) mod item;
pub(crate) mod line_history;
mod merge_commit;
pub mod notes;
mod past_findings;
pub(crate) mod test_paths;
pub(crate) mod token_ratio;

pub use assemble::{
    Call, Context, ContextError, DroppedItem, LeftOut, NumberedItem, RatioSource, Request, Sizing,
    SkippedFile, Step, Unavailable, assemble,
};
pub(crate) use assemble::{
    ChangedFiles, MAX_FOLLOWED_LINKS, assemble_before, changed_files, governing_revision, note_item,
};
pub use item::{Item, Source};

pub use crate::diff::DiffError;
pub use crate::review::{Messages, Task};
