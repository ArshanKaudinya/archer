pub mod capture;
pub mod processor;

/// Where a payment is in its life.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Status {
    Authorized,
    Captured,
    NeedsReview,
}

/// A card payment, authorised at checkout and captured when the order ships.
#[derive(Debug)]
pub struct Payment {
    pub authorization: String,
    pub amount_cents: u64,
    pub status: Status,
}
