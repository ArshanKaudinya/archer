mod loans;

use std::time::{SystemTime, UNIX_EPOCH};

use loans::Day;

fn main() {
    let seconds = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since| since.as_secs());
    let today = Day(i64::try_from(seconds / 86_400).unwrap_or(i64::MAX));
    let due = loans::due_date(today);
    println!(
        "Due back in {} days, on a {:?}.",
        due.0 - today.0,
        due.weekday()
    );
}
