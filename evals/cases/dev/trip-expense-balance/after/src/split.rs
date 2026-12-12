pub struct Expense {
    pub paid_by: usize,
    pub amount: f64,
}

/// What each traveller is owed (positive) or owes (negative) once every expense is shared
/// equally.
pub fn balances(travellers: usize, expenses: &[Expense]) -> Vec<f64> {
    let mut balances = vec![0.0; travellers];
    for expense in expenses {
        let share = expense.amount / travellers as f64;
        for balance in &mut balances {
            *balance -= share;
        }
        balances[expense.paid_by] += expense.amount;
    }
    balances
}

/// Whether nobody owes anything, so the trip can be closed.
pub fn is_settled(balances: &[f64]) -> bool {
    balances.iter().all(|balance| *balance == 0.0)
}

/// Records a payment from one traveller to another.
pub fn settle(balances: &mut [f64], from: usize, to: usize, amount: f64) {
    balances[from] += amount;
    balances[to] -= amount;
}
