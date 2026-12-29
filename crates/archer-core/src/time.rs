//! Points in time as Archer stores them: Unix milliseconds in UTC.

use std::time::{Duration, SystemTime, UNIX_EPOCH};

const MS_PER_DAY: i64 = 24 * 60 * 60 * 1000;

/// A point in time, in milliseconds since the Unix epoch (UTC).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, serde::Serialize)]
#[serde(transparent)]
pub struct Timestamp(i64);

impl Timestamp {
    /// The current time. A clock set before 1970 reads as the epoch.
    #[must_use]
    pub fn now() -> Self {
        let since_epoch = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or(Duration::ZERO);
        Self(i64::try_from(since_epoch.as_millis()).unwrap_or(i64::MAX))
    }

    /// The timestamp `millis` milliseconds after the epoch.
    #[must_use]
    pub const fn from_millis(millis: i64) -> Self {
        Self(millis)
    }

    /// Milliseconds since the epoch.
    #[must_use]
    pub const fn as_millis(self) -> i64 {
        self.0
    }

    /// This time plus `duration`, saturating at the largest representable time.
    #[must_use]
    pub fn saturating_add(self, duration: Duration) -> Self {
        let millis = i64::try_from(duration.as_millis()).unwrap_or(i64::MAX);
        Self(self.0.saturating_add(millis))
    }

    /// The day this time falls on in UTC, as `YYYY-MM-DD`.
    #[must_use]
    pub fn utc_date(self) -> String {
        let (year, month, day) = civil_from_days(self.0.div_euclid(MS_PER_DAY));
        format!("{year:04}-{month:02}-{day:02}")
    }

    /// The time of day in UTC, as `HH:MM:SSZ`. The standard library cannot read the local
    /// time zone, and the `Z` says so rather than pass UTC off as local time.
    #[must_use]
    pub fn utc_clock(self) -> String {
        let seconds = self.0.div_euclid(1000).rem_euclid(MS_PER_DAY / 1000);
        format!("{:02}:{:02}:{:02}Z", seconds / 3600, seconds / 60 % 60, seconds % 60)
    }

    /// Parses an RFC 3339 timestamp such as `2026-01-02T03:04:05.678Z` or
    /// `2026-01-02T05:04:05+02:00`. Digits past milliseconds are dropped. `None` for anything
    /// else, including a leap second.
    pub(crate) fn parse_rfc3339(text: &str) -> Option<Self> {
        let bytes = text.as_bytes();
        let (date, rest) = (bytes.get(..10)?, bytes.get(10..)?);
        let (time, rest) = (rest.strip_prefix(b"T")?.get(..8)?, rest.get(9..)?);
        let [y0, y1, y2, y3, b'-', m0, m1, b'-', d0, d1] = *date else { return None };
        let [h0, h1, b':', n0, n1, b':', s0, s1] = *time else { return None };
        let year = i64::from(digits(&[y0, y1, y2, y3])?);
        let (month, day) = (digits(&[m0, m1])?, digits(&[d0, d1])?);
        let (hour, minute, second) = (digits(&[h0, h1])?, digits(&[n0, n1])?, digits(&[s0, s1])?);
        let valid = (1..=12).contains(&month)
            && (1..=days_in_month(year, month)).contains(&day)
            && hour < 24
            && minute < 60
            && second < 60;
        if !valid {
            return None;
        }

        let (fraction, zone) = match rest.strip_prefix(b".") {
            Some(after_dot) => {
                let length = after_dot.iter().take_while(|b| b.is_ascii_digit()).count();
                if length == 0 {
                    return None;
                }
                after_dot.split_at(length)
            }
            None => (&[][..], rest),
        };
        let millis = fraction
            .iter()
            .chain([&b'0'; 3])
            .take(3)
            .fold(0, |millis, digit| millis * 10 + i64::from(digit - b'0'));
        let offset_minutes = match *zone {
            [b'Z'] => 0,
            [sign @ (b'+' | b'-'), h0, h1, b':', n0, n1] => {
                let (hours, minutes) = (digits(&[h0, h1])?, digits(&[n0, n1])?);
                if hours >= 24 || minutes >= 60 {
                    return None;
                }
                let magnitude = i64::from(hours * 60 + minutes);
                if sign == b'+' { magnitude } else { -magnitude }
            }
            _ => return None,
        };

        let seconds = days_from_civil(year, month, day) * 86_400
            + i64::from(hour * 3600 + minute * 60 + second)
            - offset_minutes * 60;
        Some(Self(seconds * 1000 + millis))
    }
}

fn digits(ascii: &[u8]) -> Option<u32> {
    ascii.iter().try_fold(0, |value, &byte| {
        byte.is_ascii_digit().then(|| value * 10 + u32::from(byte - b'0'))
    })
}

fn days_in_month(year: i64, month: u32) -> u32 {
    let leap = year % 4 == 0 && (year % 100 != 0 || year % 400 == 0);
    match month {
        2 if leap => 29,
        2 => 28,
        4 | 6 | 9 | 11 => 30,
        _ => 31,
    }
}

/// Days from 1970-01-01 to the given date in the proleptic Gregorian calendar, after
/// Howard Hinnant's `days_from_civil`.
fn days_from_civil(year: i64, month: u32, day: u32) -> i64 {
    let year = if month <= 2 { year - 1 } else { year };
    let era = year.div_euclid(400);
    let year_of_era = year.rem_euclid(400);
    let month_from_march = i64::from((month + 9) % 12);
    let day_of_year = (153 * month_from_march + 2) / 5 + i64::from(day) - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    era * 146_097 + day_of_era - 719_468
}

/// The date `days` days after 1970-01-01 in the proleptic Gregorian calendar, as year, month
/// and day, after Howard Hinnant's `civil_from_days`; the inverse of [`days_from_civil`].
fn civil_from_days(days: i64) -> (i64, i64, i64) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let day_of_era = z.rem_euclid(146_097);
    let year_of_era =
        (day_of_era - day_of_era / 1460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let month_from_march = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * month_from_march + 2) / 5 + 1;
    let month = if month_from_march < 10 { month_from_march + 3 } else { month_from_march - 9 };
    let year = year_of_era + era * 400 + i64::from(month <= 2);
    (year, month, day)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn now_is_after_2025() {
        assert!(Timestamp::now() > Timestamp::from_millis(1_735_689_600_000));
    }

    #[test]
    fn saturating_add_adds_and_saturates() {
        let t = Timestamp::from_millis(1_000);
        assert_eq!(t.saturating_add(Duration::from_secs(5)).as_millis(), 6_000);
        assert_eq!(
            Timestamp::from_millis(i64::MAX - 1).saturating_add(Duration::MAX).as_millis(),
            i64::MAX
        );
    }

    #[test]
    fn utc_clock_is_the_time_of_day() {
        assert_eq!(Timestamp::from_millis(0).utc_clock(), "00:00:00Z");
        assert_eq!(Timestamp::from_millis(1_765_532_405_999).utc_clock(), "09:40:05Z");
        assert_eq!(Timestamp::from_millis(-1).utc_clock(), "23:59:59Z");
    }

    #[test]
    fn a_date_is_the_day_in_utc() {
        let date = |millis: i64| Timestamp::from_millis(millis).utc_date();

        assert_eq!(date(0), "1970-01-01");
        assert_eq!(date(-1), "1969-12-31");
        assert_eq!(date(1_700_000_000_000), "2023-11-14");
        assert_eq!(date(951_782_400_000), "2000-02-29");
        assert_eq!(date(4_107_542_399_000), "2100-02-28");
        assert_eq!(date(1_765_583_999_999), "2025-12-12");
        assert_eq!(date(1_765_584_000_000), "2025-12-13");
    }

    #[test]
    fn rfc3339_in_utc_with_milliseconds_parses() {
        assert_eq!(
            Timestamp::parse_rfc3339("2026-12-12T10:20:30.456Z"),
            Some(Timestamp::from_millis(1_797_070_830_456))
        );
    }

    #[test]
    fn rfc3339_without_a_fraction_and_at_the_epoch_parses() {
        assert_eq!(
            Timestamp::parse_rfc3339("1970-01-01T00:00:00Z"),
            Some(Timestamp::from_millis(0))
        );
    }

    #[test]
    fn rfc3339_fraction_keeps_milliseconds_and_drops_finer_digits() {
        assert_eq!(
            Timestamp::parse_rfc3339("1970-01-01T00:00:01.5Z"),
            Some(Timestamp::from_millis(1_500))
        );
        assert_eq!(
            Timestamp::parse_rfc3339("1970-01-01T00:00:01.123999Z"),
            Some(Timestamp::from_millis(1_123))
        );
    }

    #[test]
    fn rfc3339_offset_is_applied() {
        let utc = Timestamp::parse_rfc3339("2024-02-29T22:30:00Z");
        assert_eq!(Timestamp::parse_rfc3339("2024-03-01T00:00:00+01:30"), utc);
        assert_eq!(Timestamp::parse_rfc3339("2024-02-29T20:30:00-02:00"), utc);
    }

    #[test]
    fn rfc3339_before_the_epoch_is_negative() {
        assert_eq!(
            Timestamp::parse_rfc3339("1969-12-31T23:59:59.999Z"),
            Some(Timestamp::from_millis(-1))
        );
    }

    #[test]
    fn malformed_rfc3339_is_rejected() {
        for text in [
            "",
            "2026-12-12",
            "2026-12-12T10:20:30",
            "2026-12-12 10:20:30Z",
            "2026-12-12T10:20:30.Z",
            "2026-12-12T10:20:30.5",
            "2026-12-12T10:20:30ZZ",
            "2026-13-01T00:00:00Z",
            "2026-02-29T00:00:00Z",
            "2026-04-31T00:00:00Z",
            "2026-12-12T24:00:00Z",
            "2026-12-12T10:60:00Z",
            "2026-12-12T10:20:60Z",
            "2026-12-12T10:20:30+24:00",
            "2026-12-12T10:20:30+0100",
            "+026-12-12T10:20:30Z",
            "2026-12-12T10:20:30.4é5Z",
        ] {
            assert_eq!(Timestamp::parse_rfc3339(text), None, "{text}");
        }
    }
}
