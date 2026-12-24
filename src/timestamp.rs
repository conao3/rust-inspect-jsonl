use serde_json::Value;

/// Numeric timestamps below this magnitude are Unix seconds; others are milliseconds.
const SECONDS_LIMIT: f64 = 1e11;

/// Converts an RFC 3339 string or a Unix epoch number into Unix milliseconds.
pub fn epoch_millis(value: &Value) -> Option<i64> {
    match value {
        Value::String(text) => parse_rfc3339(text),
        Value::Number(number) => {
            let number = number.as_f64()?;
            let millis = if number.abs() < SECONDS_LIMIT {
                number * 1000.0
            } else {
                number
            };
            // Far outside any representable date, and safely inside i64.
            (millis.abs() < 1e17).then(|| millis.round() as i64)
        }
        _ => None,
    }
}

fn digits(bytes: &[u8], start: usize, len: usize) -> Option<i64> {
    bytes.get(start..start + len)?.iter().try_fold(0, |n, b| {
        b.is_ascii_digit().then(|| n * 10 + i64::from(b - b'0'))
    })
}

fn days_in_month(year: i64, month: i64) -> i64 {
    match month {
        2 if year % 4 == 0 && (year % 100 != 0 || year % 400 == 0) => 29,
        2 => 28,
        4 | 6 | 9 | 11 => 30,
        _ => 31,
    }
}

/// Days from 1970-01-01 in the proleptic Gregorian calendar.
fn days_from_epoch(year: i64, month: i64, day: i64) -> i64 {
    // Count years from March so that a leap day is the last day of its year.
    let year = if month <= 2 { year - 1 } else { year };
    let era = year.div_euclid(400);
    let year_of_era = year.rem_euclid(400);
    let day_of_year = (153 * ((month + 9) % 12) + 2) / 5 + day - 1;
    era * 146_097 + year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year - 719_468
}

fn parse_rfc3339(text: &str) -> Option<i64> {
    let bytes = text.as_bytes();
    let separators = [(4, b'-'), (7, b'-'), (13, b':'), (16, b':')];
    if !separators
        .iter()
        .all(|&(index, expected)| bytes.get(index) == Some(&expected))
        || !matches!(bytes.get(10), Some(b'T' | b't' | b' '))
    {
        return None;
    }
    let (year, month, day) = (
        digits(bytes, 0, 4)?,
        digits(bytes, 5, 2)?,
        digits(bytes, 8, 2)?,
    );
    let (hour, minute, second) = (
        digits(bytes, 11, 2)?,
        digits(bytes, 14, 2)?,
        digits(bytes, 17, 2)?,
    );
    // RFC 3339 allows second 60 for a leap second.
    if !(1..=12).contains(&month)
        || !(1..=days_in_month(year, month)).contains(&day)
        || hour > 23
        || minute > 59
        || second > 60
    {
        return None;
    }

    let mut rest = &bytes[19..];
    let mut millis = 0;
    if let Some(fraction) = rest.strip_prefix(b".") {
        let len = fraction.iter().take_while(|b| b.is_ascii_digit()).count();
        if len == 0 {
            return None;
        }
        for digit in fraction[..len].iter().chain(b"000").take(3) {
            millis = millis * 10 + i64::from(digit - b'0');
        }
        rest = &fraction[len..];
    }
    let offset_minutes = match rest {
        b"Z" | b"z" => 0,
        [sign @ (b'+' | b'-'), _, _, b':', _, _] => {
            let (hours, minutes) = (digits(rest, 1, 2)?, digits(rest, 4, 2)?);
            if hours > 23 || minutes > 59 {
                return None;
            }
            let offset = hours * 60 + minutes;
            if *sign == b'-' { -offset } else { offset }
        }
        _ => return None,
    };
    let minutes = days_from_epoch(year, month, day) * 1440 + hour * 60 + minute - offset_minutes;
    Some((minutes * 60 + second) * 1000 + millis)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn rfc3339_strings_convert_to_unix_milliseconds() {
        for (text, expected) in [
            ("1970-01-01T00:00:00Z", 0),
            ("1969-12-31T23:59:59.999Z", -1),
            ("2000-02-29T00:00:00Z", 951_782_400_000),
            ("2026-03-01T10:00:00.1239Z", 1_772_359_200_123),
            ("2026-03-01T19:00:00.5+09:00", 1_772_359_200_500),
            ("2026-03-01 05:30:00-04:30", 1_772_359_200_000),
        ] {
            assert_eq!(epoch_millis(&json!(text)), Some(expected), "{text}");
        }
    }

    #[test]
    fn unusable_timestamps_are_rejected_without_panicking() {
        for text in [
            "",
            "yesterday",
            "2026-03-01",
            "2026-03-01T10:00:00",
            "2026-02-29T10:00:00Z",
            "2026-13-01T10:00:00Z",
            "2026-03-01T24:00:00Z",
            "2026-03-01T10:00:00.Z",
            "2026-03-01T10:00:00+0900",
            "2026-03-01T10:00:00語",
            "2026-03-01T10:00:0語",
        ] {
            assert_eq!(epoch_millis(&json!(text)), None, "{text}");
        }
        assert_eq!(epoch_millis(&json!(1e300)), None);
        assert_eq!(epoch_millis(&json!(null)), None);
    }

    #[test]
    fn epoch_numbers_are_seconds_or_milliseconds_by_magnitude() {
        assert_eq!(epoch_millis(&json!(1_700_000_000)), Some(1_700_000_000_000));
        assert_eq!(
            epoch_millis(&json!(1_700_000_000.25)),
            Some(1_700_000_000_250)
        );
        assert_eq!(
            epoch_millis(&json!(1_700_000_000_123_u64)),
            Some(1_700_000_000_123)
        );
    }
}
