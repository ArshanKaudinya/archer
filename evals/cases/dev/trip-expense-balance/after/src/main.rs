mod split;

use split::{balances, is_settled, settle, Expense};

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
    let mut owed = balances(3, &expenses);
    for (traveller, balance) in owed.iter().enumerate() {
        println!("traveller {traveller}: {balance:.2}");
    }
    settle(&mut owed, 1, 0, 19.70);
    settle(&mut owed, 2, 0, 35.10);
    if is_settled(&owed) {
        println!("everyone is even; the trip can be closed");
    } else {
        println!("payments are still due");
    }
}
