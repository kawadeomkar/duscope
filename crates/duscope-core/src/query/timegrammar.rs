//! The time grammar: ages (`--older-than 180d`) and dates (`--since
//! 2026-01-01`), and the clock every "now" comes from.
//!
//! Ages take a whole number of `h`, `d`, `w` or `y` (a year is 365 days):
//! the smallest unit is an hour, and `m` is refused as ambiguous between
//! minutes and months. Dates take exactly two forms: an RFC 3339 timestamp, with its
//! offset (`2026-01-01T09:00:00Z`), or `YYYY-MM-DD` alone, local midnight. A
//! time of day without an offset is refused, not read as its day. Without
//! zoneinfo on the system the local zone is UTC, which [`Date::tz_unavailable`]
//! reports. All times are Unix nanoseconds.

use std::time::{SystemTime, UNIX_EPOCH};

use jiff::Timestamp;
use jiff::civil::{Date as CivilDate, DateTime as CivilDateTime};
use jiff::tz::{Offset, TimeZone};

/// Nanoseconds per hour.
const HOUR_NS: i64 = 3_600_000_000_000;

/// An age in nanoseconds, from `180d`, `12h`, `2w` or `1y`.
pub fn parse_age(text: &str) -> Result<i64, String> {
    let text = text.trim();
    let bad = || format!("{text:?} is not an age: use a whole number of h, d, w or y (180d)");
    let split = text.find(|c: char| !c.is_ascii_digit()).ok_or_else(bad)?;
    let (number, unit) = text.split_at(split);
    let number: i64 = number.parse().map_err(|_| bad())?;
    let hours = match unit {
        "h" => 1,
        "d" => 24,
        "w" => 24 * 7,
        "y" => 24 * 365,
        "m" => {
            return Err(format!(
                "{text:?}: m is ambiguous; use a whole number of h, d, w or y \
                 (the smallest unit is an hour; a month is 30d)"
            ));
        }
        _ => return Err(bad()),
    };
    number
        .checked_mul(hours)
        .and_then(|h| h.checked_mul(HOUR_NS))
        .ok_or_else(bad)
}

/// A date the command line gave.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Date {
    /// The instant, Unix nanoseconds.
    pub ns: i64,
    /// A `YYYY-MM-DD` read as midnight UTC, because the system has no
    /// zoneinfo for the local zone: the `tz_unavailable` warning.
    pub tz_unavailable: bool,
}

/// A date, from an RFC 3339 timestamp or `YYYY-MM-DD` alone (local
/// midnight), and nothing else.
pub fn parse_date(text: &str) -> Result<Date, String> {
    parse_date_with(text, || match TimeZone::try_system() {
        Ok(zone) => (zone, false),
        Err(_) => (TimeZone::UTC, true),
    })
}

/// [`parse_date`], with `local` giving the local zone, and whether it is
/// UTC standing in for a zone the system has no zoneinfo for.
fn parse_date_with(text: &str, local: impl FnOnce() -> (TimeZone, bool)) -> Result<Date, String> {
    let text = text.trim();
    let not_a_date = || format!("{text:?} is not a date: use RFC 3339 or YYYY-MM-DD");
    // Past the last instant jiff holds; no text of either form is before
    // its first, since both write a year of four digits.
    let too_late = || {
        format!(
            "{text:?} is later than the last instant duscope reads, {}",
            Timestamp::MAX.strftime("%Y-%m-%dT%H:%M:%SZ")
        )
    };
    if is_day(text.as_bytes()) {
        let day: CivilDate = text.parse().map_err(|_| not_a_date())?;
        let (zone, tz_unavailable) = local();
        let midnight = day.to_zoned(zone).map_err(|_| too_late())?.timestamp();
        return Ok(Date {
            ns: nanos(midnight),
            tz_unavailable,
        });
    }
    // jiff reads the civil time (a day and a time that exist), and the
    // instant it makes at the offset; the shape is checked here, since
    // jiff's own parsers take more than RFC 3339 and a day with anything
    // after it.
    let (civil, offset) = rfc3339(text).ok_or_else(not_a_date)?;
    let civil: CivilDateTime = civil.parse().map_err(|_| not_a_date())?;
    let instant = civil
        .to_zoned(TimeZone::fixed(offset))
        .map_err(|_| too_late())?
        .timestamp();
    Ok(Date {
        ns: nanos(instant),
        tz_unavailable: false,
    })
}

/// Whether `text` has the shape of one of the two forms a date takes,
/// whether or not its numbers make a date: a refusal of any other text
/// shows the forms.
pub fn date_shaped(text: &str) -> bool {
    let text = text.trim();
    is_day(text.as_bytes()) || rfc3339(text).is_some()
}

/// Whether `text` is shaped `YYYY-MM-DD`, with nothing after it.
fn is_day(text: &[u8]) -> bool {
    shaped(text, b"dddd-dd-dd")
}

/// Whether `text` is shaped as `shape` says, byte for byte: each `d` an
/// ASCII digit, any other byte itself.
fn shaped(text: &[u8], shape: &[u8]) -> bool {
    text.len() == shape.len()
        && text.iter().zip(shape).all(|(&c, &s)| match s {
            b'd' => c.is_ascii_digit(),
            _ => c == s,
        })
}

/// RFC 3339's timestamp, split in two: the civil time it writes (the day,
/// `T`, `t` or a space, the time to the second and a fraction of at most
/// nine digits, which jiff holds) and its offset (`Z`, `z`, or `+HH:MM` or
/// `-HH:MM` up to 23:59); `None` for any other shape.
fn rfc3339(text: &str) -> Option<(&str, Offset)> {
    let bytes = text.as_bytes();
    let day = bytes.get(..10)?;
    let time = bytes.get(11..19)?;
    if !is_day(day) || !matches!(bytes[10], b'T' | b't' | b' ') || !shaped(time, b"dd:dd:dd") {
        return None;
    }
    let mut end = 19;
    if bytes.get(end) == Some(&b'.') {
        let digits = bytes[end + 1..]
            .iter()
            .take_while(|c| c.is_ascii_digit())
            .count();
        if !(1..=9).contains(&digits) {
            return None;
        }
        end += 1 + digits;
    }
    let offset = match &bytes[end..] {
        [b'Z' | b'z'] => Offset::UTC,
        [sign @ (b'+' | b'-'), rest @ ..] if shaped(rest, b"dd:dd") => {
            let number =
                |at: usize| i32::from(rest[at] - b'0') * 10 + i32::from(rest[at + 1] - b'0');
            let (hours, minutes) = (number(0), number(3));
            if hours > 23 || minutes > 59 {
                return None;
            }
            let seconds = (hours * 60 + minutes) * 60;
            Offset::from_seconds(if *sign == b'-' { -seconds } else { seconds }).ok()?
        }
        _ => return None,
    };
    Some((&text[..end], offset))
}

/// Unix nanoseconds as ISO-8601 UTC to the second
/// (`2026-10-21T21:10:02Z`), times before 1970 included.
pub fn iso8601(ns: i64) -> String {
    let secs = ns.div_euclid(1_000_000_000);
    Timestamp::from_second(secs).map_or_else(
        |_| String::from("1970-01-01T00:00:00Z"),
        |t| t.strftime("%Y-%m-%dT%H:%M:%SZ").to_string(),
    )
}

/// An instant as Unix nanoseconds, saturating.
fn nanos(instant: Timestamp) -> i64 {
    i64::try_from(instant.as_nanosecond()).unwrap_or(if instant.as_second() < 0 {
        i64::MIN
    } else {
        i64::MAX
    })
}

/// Now, Unix nanoseconds: the system clock or, in a debug build (the one
/// the tests run), `DUSCOPE_TEST_NOW` (RFC 3339) when it is set.
pub fn now() -> i64 {
    if cfg!(debug_assertions)
        && let Some(test_now) = std::env::var_os("DUSCOPE_TEST_NOW")
        && let Ok(instant) = test_now.to_string_lossy().parse::<Timestamp>()
    {
        return nanos(instant);
    }
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|d| i64::try_from(d.as_nanos()).ok())
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use jiff::tz::{Offset, TimeZone};

    use super::{HOUR_NS, iso8601, parse_age, parse_date, parse_date_with};

    #[test]
    fn p1_cli_03_times_print_as_iso_8601_utc() {
        assert_eq!(iso8601(0), "1970-01-01T00:00:00Z");
        assert_eq!(iso8601(2_114_380_800_999_999_999), "2037-01-01T00:00:00Z");
        assert_eq!(iso8601(-1), "1969-12-31T23:59:59Z");
    }

    #[test]
    fn p1_cli_03_ages_take_h_d_w_y_and_refuse_m() {
        assert_eq!(parse_age("12h"), Ok(12 * HOUR_NS));
        assert_eq!(parse_age("180d"), Ok(180 * 24 * HOUR_NS));
        assert_eq!(parse_age("2w"), Ok(14 * 24 * HOUR_NS));
        assert_eq!(parse_age("1y"), Ok(365 * 24 * HOUR_NS));
        assert!(parse_age("3m").unwrap_err().contains("ambiguous"));
        for bad in ["", "d", "10", "1.5d", "-1d", "10s", "99999999999999999y"] {
            assert!(parse_age(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn p1_cli_03_dates_take_rfc_3339_and_local_midnight() {
        let utc = parse_date("2037-01-01T00:00:00Z").unwrap();
        assert_eq!(utc.ns, 2_114_380_800_000_000_000);
        let offset = parse_date("2037-01-01T02:00:00+02:00").unwrap();
        assert_eq!(offset.ns, utc.ns);
        // YYYY-MM-DD is midnight in the local zone, whatever zone the
        // process runs in: here India's, five and a half hours east.
        let india = || {
            (
                TimeZone::fixed(Offset::from_seconds(19_800).unwrap()),
                false,
            )
        };
        let local = parse_date_with("2037-01-01", india).unwrap();
        assert_eq!(local.ns, utc.ns - 19_800 * 1_000_000_000);
        assert!(!local.tz_unavailable);
        // RFC 3339 carries its own offset and never asks for the zone.
        let offset = parse_date_with("2037-01-01T00:00:00Z", || unreachable!()).unwrap();
        assert_eq!(offset.ns, utc.ns);
        // Without zoneinfo, UTC midnight, flagged.
        let missing = parse_date_with("2037-01-01", || (TimeZone::UTC, true)).unwrap();
        assert_eq!((missing.ns, missing.tz_unavailable), (utc.ns, true));
        assert!(parse_date("2037-13-01").is_err());
        assert!(parse_date("yesterday").is_err());
    }

    /// 2026-12-23T09:00:00Z, Unix nanoseconds.
    const NINE: i64 = 1_798_016_400_000_000_000;

    #[test]
    fn p5_core_24b_a_date_is_a_day_alone_or_a_time_with_its_offset() {
        let utc = || (TimeZone::UTC, false);
        // A day alone is its local midnight, as before.
        let day = parse_date_with("2026-12-23", utc).unwrap();
        assert_eq!(day.ns, NINE - 9 * HOUR_NS);
        // RFC 3339, with the lower-case and space spellings it allows, a
        // fraction of up to nine digits and any offset up to 23:59; each
        // carries its own offset and never asks for the local zone.
        for (text, ns) in [
            ("2026-12-23T09:00:00Z", NINE),
            ("2026-12-23t09:00:00z", NINE),
            ("2026-12-23 09:00:00Z", NINE),
            ("2026-12-23T11:00:00+02:00", NINE),
            ("2026-12-23T08:30:00-00:30", NINE),
            ("2026-12-23T09:00:00-00:00", NINE),
            ("2026-12-23T09:00:00.5Z", NINE + 500_000_000),
            ("2026-12-23T09:00:00.123456789Z", NINE + 123_456_789),
            ("2026-12-24T08:59:00+23:59", NINE),
        ] {
            let date = parse_date_with(text, || unreachable!());
            assert_eq!(
                date.map(|d| (d.ns, d.tz_unavailable)),
                Ok((ns, false)),
                "{text}"
            );
        }
        // Anything else is refused, a time of day without an offset first:
        // it is never read as its day's midnight.
        for text in [
            "2026-12-23T09:00",
            "2026-12-23 09:00",
            "2026-12-23T09:00:00",
            "2026-12-23T23:59:59",
            "2026-12-23T09:00Z",
            "2026-12-23T09Z",
            "2026-12-23T",
            "2026-12-23x",
            "20261223",
            "20261223T090000Z",
            "+002026-12-23",
            "26-12-23",
            "2026-12-23T09:00:00+0200",
            "2026-12-23T09:00:00+02",
            "2026-12-23T09:00:00+24:00",
            "2026-12-23T09:00:00+02:60",
            "2026-12-23T09:00:00Z[UTC]",
            "2026-12-23T09:00:00,5Z",
            "2026-12-23T09:00:00.Z",
            "2026-12-23T09:00:00.1234567890Z",
            "2026-12-23T09:00:00\u{e9}",
            "2026-12-23T09:00:0\u{e9}Z",
            "2026-12-32",
            "2026-02-30T09:00:00Z",
            "2026-12-23T24:00:00Z",
            "2026-12-23T09:60:00Z",
        ] {
            assert_eq!(
                parse_date_with(text, utc),
                Err(format!(
                    "{text:?} is not a date: use RFC 3339 or YYYY-MM-DD"
                )),
                "{text}"
            );
        }
    }

    #[test]
    fn p5_core_24b_a_date_past_the_range_says_so_in_the_grammars_words() {
        let zone = |hours: i32| TimeZone::fixed(Offset::from_seconds(hours * 3_600).unwrap());
        for (text, hours) in [
            ("9999-12-31", 0),
            ("9999-12-30", -23),
            ("9999-12-31T00:00:00Z", 0),
            ("9999-12-30T23:00:00+00:30", 0),
        ] {
            assert_eq!(
                parse_date_with(text, || (zone(hours), false)),
                Err(format!(
                    "{text:?} is later than the last instant duscope reads, 9999-12-30T22:00:00Z"
                )),
                "{text}"
            );
        }
        // The last day is read at midnight in every zone a system has.
        for hours in [-12, 0, 14] {
            assert!(parse_date_with("9999-12-30", || (zone(hours), false)).is_ok());
        }
        assert!(parse_date_with("9999-12-30T22:00:00Z", || unreachable!()).is_ok());
    }

    #[test]
    fn p5_core_24b_an_age_names_the_whole_units_it_takes() {
        assert_eq!(
            parse_age("30m"),
            Err(
                "\"30m\": m is ambiguous; use a whole number of h, d, w or y \
                 (the smallest unit is an hour; a month is 30d)"
                    .to_owned()
            )
        );
        for bad in ["0.5h", "1.5d"] {
            assert_eq!(
                parse_age(bad),
                Err(format!(
                    "{bad:?} is not an age: use a whole number of h, d, w or y (180d)"
                ))
            );
        }
    }
}
