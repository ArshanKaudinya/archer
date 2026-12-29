use std::time::Duration;

/// Reads a length of time such as "90", "90s", "5m" or "1h30m": whole numbers, each with its
/// unit, where a number without a unit is in seconds and only the last may lack one.
pub fn parse(text: &str) -> Result<Duration, String> {
    let invalid = || format!("{text:?} is not a length of time, such as 90s, 5m or 1h30m");
    let too_long = || format!("{text:?} is too long");
    if text.is_empty() {
        return Err(invalid());
    }
    let mut seconds: u64 = 0;
    let mut rest = text;
    while !rest.is_empty() {
        let digits = rest.find(|c: char| !c.is_ascii_digit()).unwrap_or(rest.len());
        let (number, after) = rest.split_at(digits);
        if number.is_empty() {
            return Err(invalid());
        }
        let mut after = after.chars();
        let unit = match after.next() {
            None | Some('s') => 1,
            Some('m') => 60,
            Some('h') => 3600,
            Some(_) => return Err(invalid()),
        };
        seconds = number
            .parse::<u64>()
            .ok()
            .and_then(|number| number.checked_mul(unit))
            .and_then(|part| seconds.checked_add(part))
            .ok_or_else(too_long)?;
        rest = after.as_str();
    }
    Ok(Duration::from_secs(seconds))
}

#[cfg(test)]
mod tests {
    use super::parse;

    fn seconds(text: &str) -> Option<u64> {
        parse(text).ok().map(|duration| duration.as_secs())
    }

    #[test]
    fn numbers_are_seconds_unless_they_have_a_unit() {
        assert_eq!(seconds("90"), Some(90));
        assert_eq!(seconds("90s"), Some(90));
        assert_eq!(seconds("5m"), Some(300));
        assert_eq!(seconds("1h30m"), Some(5400));
        assert_eq!(seconds("1h5"), Some(3605));
    }

    #[test]
    fn other_text_is_refused() {
        for text in ["", "m", "5x", "-5", "1.5h", "5 m", "5é"] {
            assert_eq!(seconds(text), None, "{text:?}");
        }
    }

    #[test]
    fn a_length_that_does_not_fit_is_refused() {
        assert_eq!(seconds("99999999999999999999"), None);
        assert_eq!(seconds("18446744073709551615h"), None);
    }
}
