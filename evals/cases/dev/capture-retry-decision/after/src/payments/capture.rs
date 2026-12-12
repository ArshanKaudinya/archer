use super::processor::{Processor, ProcessorError};
use super::{Payment, Status};

/// How many times a capture is tried before the payment needs a person.
const ATTEMPTS: u32 = 3;

/// Captures the authorised amount of `payment`.
pub fn capture(processor: &dyn Processor, payment: &mut Payment) -> Result<(), ProcessorError> {
    let mut attempt = 1;
    loop {
        match processor.capture(&payment.authorization, payment.amount_cents) {
            Ok(()) => {
                payment.status = Status::Captured;
                return Ok(());
            }
            Err(_) if attempt < ATTEMPTS => attempt += 1,
            Err(error) => {
                payment.status = Status::NeedsReview;
                return Err(error);
            }
        }
    }
}
