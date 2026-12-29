/// One product of an order.
#[derive(Debug, Clone)]
pub struct Line {
    pub unit_price_cents: u64,
    pub unit_weight_grams: u64,
    pub quantity: u64,
}

#[derive(Debug, Clone, Default)]
pub struct Order {
    pub lines: Vec<Line>,
}

impl Order {
    pub fn weight_grams(&self) -> u64 {
        self.lines.iter().map(|line| line.unit_weight_grams * line.quantity).sum()
    }

    pub fn value_cents(&self) -> u64 {
        self.lines.iter().map(|line| line.unit_price_cents * line.quantity).sum()
    }
}
