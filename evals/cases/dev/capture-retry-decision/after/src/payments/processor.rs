use std::fmt;

/// Why the card processor refused or did not answer.
#[derive(Debug)]
pub enum ProcessorError {
    Declined,
    Timeout,
    Unavailable,
}

impl fmt::Display for ProcessorError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ProcessorError::Declined => write!(f, "the processor declined the capture"),
            ProcessorError::Timeout => write!(f, "the processor did not answer in time"),
            ProcessorError::Unavailable => write!(f, "the processor is unavailable"),
        }
    }
}

/// The card processor's API.
pub trait Processor {
    /// Captures `amount_cents` of the authorisation `authorization`.
    fn capture(&self, authorization: &str, amount_cents: u64) -> Result<(), ProcessorError>;
}
