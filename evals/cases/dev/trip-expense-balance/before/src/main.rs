mod split;

use split::{balances, Expense};

fn main() {
    let expenses = [
        Expense {
            paid_by: 0,
            amount: 120.0,
        },
        Expense {
            paid_by: 1,
            amount: 45.5,
        },
        Expense {
            paid_by: 2,
            amount: 30.1,
        },
    ];
    for (traveller, balance) in balances(3, &expenses).iter().enumerate() {
        println!("traveller {traveller}: {balance:.2}");
    }
}
