use crate::Order;

const FREE_FROM_CENTS: u64 = 5_000;
const FREE_MAX_GRAMS: u64 = 10_000;

/// The shipping fee of `order`, as docs/shipping.md sets it.
pub fn fee_cents(order: &Order) -> u64 {
    let weight = order.weight_grams();
    if order.value_cents() > FREE_FROM_CENTS && weight <= FREE_MAX_GRAMS {
        return 0;
    }
    match weight {
        0..=2_000 => 490,
        2_001..=10_000 => 790,
        _ => 1_490,
    }
}

#[cfg(test)]
mod tests {
    use super::fee_cents;
    use crate::{Line, Order};

    fn order(unit_price_cents: u64, unit_weight_grams: u64) -> Order {
        Order { lines: vec![Line { unit_price_cents, unit_weight_grams, quantity: 1 }] }
    }

    #[test]
    fn a_cheap_order_pays_by_weight() {
        assert_eq!(fee_cents(&order(4_999, 2_000)), 490);
        assert_eq!(fee_cents(&order(4_999, 2_001)), 790);
    }

    #[test]
    fn a_large_order_ships_free_unless_it_is_heavy() {
        assert_eq!(fee_cents(&order(8_000, 10_000)), 0);
        assert_eq!(fee_cents(&order(8_000, 10_001)), 1_490);
    }
}
