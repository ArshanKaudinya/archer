//! `archer snooze`: hides a finding for a while.

use std::fmt;
use std::time::Duration;

use archer_core::finding::{self, FindingId, Resolution};
use archer_core::store::Store;
use archer_core::time::Timestamp;
use serde::Serialize;

use super::{finding_failure, no_such_finding, open_existing_store, parse_id};
use crate::output::{Envelope, Failure, Output};

const MAX_MINUTES: u64 = 365 * 24 * 60;

/// Arguments of `archer snooze`.
#[derive(Debug, Clone, Copy, clap::Args)]
pub(crate) struct Args {
    /// The finding's number: 43 (or '#43').
    #[arg(value_parser = parse_id)]
    id: FindingId,

    /// How long to hide it: a whole number and a unit, such as 30m, 12h, 7d or 2w.
    #[arg(value_name = "DURATION", value_parser = SnoozeLength::parse)]
    length: SnoozeLength,
}

/// The version of [`SnoozeResult`].
const SNOOZE_RESULT_VERSION: u32 = 1;

/// What `--json` prints.
#[derive(Serialize)]
struct SnoozeResult {
    id: FindingId,
    snoozed_until: i64,
    changed: bool,
}

pub(crate) fn run(args: Args, out: &mut Output) -> Result<(), Failure> {
    let (id, length) = (args.id, args.length);
    let Some(mut store) = open_existing_store()? else {
        return Err(no_such_finding(id));
    };
    let (resolution, until) = record(&mut store, id, length, Timestamp::now())?;

    if out.is_json() {
        let changed = resolution == Resolution::Changed;
        let result = SnoozeResult { id, snoozed_until: until.as_millis(), changed };
        return Ok(out.json(&Envelope::new(SNOOZE_RESULT_VERSION, result))?);
    }
    Ok(out.line(summary(id, length, resolution))?)
}

/// What a recorded snooze is reported as: `Snoozed #43 for 7 days.`, or
/// `#43 was already snoozed until then.`
pub(crate) fn summary(id: FindingId, length: SnoozeLength, resolution: Resolution) -> String {
    match resolution {
        Resolution::Changed => format!("Snoozed #{id} for {length}."),
        Resolution::Unchanged => format!("#{id} was already snoozed until then."),
    }
}

/// Snoozes finding `id` for `length` from `now`, by the rules of `archer snooze`, and says
/// when the snooze ends.
pub(crate) fn record(
    store: &mut Store,
    id: FindingId,
    length: SnoozeLength,
    now: Timestamp,
) -> Result<(Resolution, Timestamp), Failure> {
    let until = now.saturating_add(length.duration());
    let resolution = finding::snooze(store, id, until, now).map_err(finding_failure)?;
    Ok((resolution, until))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Unit {
    Minute,
    Hour,
    Day,
    Week,
}

impl Unit {
    fn from_suffix(suffix: char) -> Option<Unit> {
        match suffix {
            'm' => Some(Unit::Minute),
            'h' => Some(Unit::Hour),
            'd' => Some(Unit::Day),
            'w' => Some(Unit::Week),
            _ => None,
        }
    }

    fn minutes(self) -> u64 {
        match self {
            Unit::Minute => 1,
            Unit::Hour => 60,
            Unit::Day => 24 * 60,
            Unit::Week => 7 * 24 * 60,
        }
    }

    fn name(self) -> &'static str {
        match self {
            Unit::Minute => "minute",
            Unit::Hour => "hour",
            Unit::Day => "day",
            Unit::Week => "week",
        }
    }
}

/// How long a snooze lasts, as the user wrote it: a count of one unit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct SnoozeLength {
    count: u64,
    unit: Unit,
}

impl SnoozeLength {
    /// One day.
    pub(crate) const DAY: SnoozeLength = SnoozeLength { count: 1, unit: Unit::Day };
    /// One week.
    pub(crate) const WEEK: SnoozeLength = SnoozeLength { count: 1, unit: Unit::Week };

    /// Reads `30m`, `12h`, `7d` or `2w`, from 1 minute to 365 days.
    fn parse(text: &str) -> Result<SnoozeLength, String> {
        SnoozeLength::read(text).ok_or_else(|| {
            "give a whole number and a unit, such as 30m, 12h, 7d or 2w, from 1 minute to 365 \
             days"
                .to_owned()
        })
    }

    fn read(text: &str) -> Option<SnoozeLength> {
        let suffix = text.chars().next_back()?;
        let unit = Unit::from_suffix(suffix)?;
        let digits = &text[..text.len() - suffix.len_utf8()];
        if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        let count: u64 = digits.parse().ok()?;
        let minutes = count.checked_mul(unit.minutes())?;
        (1..=MAX_MINUTES).contains(&minutes).then_some(SnoozeLength { count, unit })
    }

    fn duration(self) -> Duration {
        Duration::from_secs(self.count * self.unit.minutes() * 60)
    }
}

impl fmt::Display for SnoozeLength {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let plural = if self.count == 1 { "" } else { "s" };
        write!(f, "{} {}{plural}", self.count, self.unit.name())
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::SnoozeLength;

    fn parse(text: &str) -> Option<SnoozeLength> {
        SnoozeLength::read(text)
    }

    #[test]
    fn accepted_forms_read_as_written() {
        let read = |text| parse(text).map(|length| length.to_string());

        assert_eq!(read("30m").as_deref(), Some("30 minutes"));
        assert_eq!(read("12h").as_deref(), Some("12 hours"));
        assert_eq!(read("1d").as_deref(), Some("1 day"));
        assert_eq!(read("2w").as_deref(), Some("2 weeks"));
    }

    #[test]
    fn lengths_become_durations() {
        assert_eq!(parse("30m").map(SnoozeLength::duration), Some(Duration::from_secs(30 * 60)));
        assert_eq!(parse("2w").map(SnoozeLength::duration), Some(Duration::from_secs(14 * 86_400)));
    }

    #[test]
    fn the_range_is_one_minute_to_365_days() {
        for text in ["1m", "365d", "8760h", "525600m", "52w"] {
            assert!(parse(text).is_some(), "{text} was refused");
        }
        for text in ["0m", "0d", "366d", "8761h", "53w", "99999999999999999999w"] {
            assert!(parse(text).is_none(), "{text} was accepted");
        }
    }

    #[test]
    fn other_forms_are_refused() {
        for text in
            ["", "d", "7", "7x", "7D", "1.5h", "-1d", "+1d", " 7d", "7d ", "7 d", "1d2h", "7é"]
        {
            assert!(parse(text).is_none(), "{text:?} was accepted");
        }
    }
}
