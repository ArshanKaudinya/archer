//! What a customer pays to have an order sent.

mod order;
mod shipping;

pub use order::{Line, Order};
pub use shipping::fee_cents;
