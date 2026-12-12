//! Gathering what the reviewer reads besides the diff.

pub mod analyzers;
mod assemble;
pub mod budget;
pub mod code;
pub mod covering_tests;
pub mod instructions;
pub mod intent;
mod issue;
pub mod item;
pub mod line_history;
pub mod notes;
pub mod past_findings;
pub(crate) mod test_paths;
pub mod token_ratio;

pub use assemble::{
    Call, Context, ContextError, DroppedItem, LeftOut, NumberedItem, RatioSource, Request, Sizing,
    SkippedFile, Step, Unavailable, assemble,
};
pub(crate) use assemble::{MAX_FOLLOWED_LINKS, changed_files, note_item};
