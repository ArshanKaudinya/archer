use super::processor::{Processor, ProcessorError};
use super::{Payment, Status};

/// Captures the authorised amount of `payment`.
pub fn capture(processor: &dyn Processor, payment: &mut Payment) -> Result<(), ProcessorError> {
    match processor.capture(&payment.authorization, payment.amount_cents) {
        Ok(()) => {
            payment.status = Status::Captured;
            Ok(())
        }
        Err(error) => {
            payment.status = Status::NeedsReview;
            Err(error)
        }
    }
}
