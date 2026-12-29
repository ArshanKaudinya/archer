use crate::Order;

/// The shipping fee of `order`, as docs/shipping.md sets it.
pub fn fee_cents(order: &Order) -> u64 {
    match order.weight_grams() {
        0..=2_000 => 490,
        2_001..=10_000 => 790,
        _ => 1_490,
    }
}
