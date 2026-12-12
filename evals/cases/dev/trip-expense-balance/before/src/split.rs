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
