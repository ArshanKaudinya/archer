/// A calendar day, counted from 1970-01-01.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Day(pub i64);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Weekday {
    Mon,
    Tue,
    Wed,
    Thu,
    Fri,
    Sat,
    Sun,
}

impl Day {
    pub fn weekday(self) -> Weekday {
        use Weekday::*;
        const FROM_THURSDAY: [Weekday; 7] = [Thu, Fri, Sat, Sun, Mon, Tue, Wed];
        FROM_THURSDAY[self.0.rem_euclid(7) as usize]
    }

    pub fn plus(self, days: i64) -> Day {
        Day(self.0 + days)
    }
}

pub const LOAN_DAYS: i64 = 30;

/// When a loan made on `lent` must come back: the first open day from `LOAN_DAYS` on.
pub fn due_date(lent: Day) -> Day {
    let due = lent.plus(LOAN_DAYS);
    match due.weekday() {
        Weekday::Sat => due.plus(2),
        _ => due,
    }
}
