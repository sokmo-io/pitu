//! Dates as seconds since 1970, without a calendar library.

use std::cell::RefCell;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use http::HeaderValue;

/// The last second that a header can name, in the year 9999.
const LAST: u64 = 253_402_300_799;

thread_local! {
    /// The text of the current second.
    static NOW: RefCell<(u64, HeaderValue)> =
        const { RefCell::new((0, HeaderValue::from_static("Thu, 01 Jan 1970 00:00:00 GMT"))) };
}

/// The time now, for a Date header. Each core writes it once a second.
pub(crate) fn now() -> HeaderValue {
    let since = SystemTime::now().duration_since(UNIX_EPOCH);
    at(since.unwrap_or_default().as_secs().min(LAST))
}

fn at(second: u64) -> HeaderValue {
    NOW.with_borrow_mut(|(written, text)| {
        if *written != second {
            let date = httpdate::fmt_http_date(UNIX_EPOCH + Duration::from_secs(second));
            // A date has nothing that a header does not allow.
            if let Ok(date) = HeaderValue::try_from(date) {
                (*written, *text) = (second, date);
            }
        }
        text.clone()
    })
}

/// The seconds of a date in UTC. Dates before 1970 count as 1970.
///
/// Returns nothing for a date that does not exist. A leap second counts as the
/// first second of the next minute.
pub(crate) fn unix(date: [u32; 3], time: [u32; 3]) -> Option<u64> {
    let [year, month, day] = date;
    let [hour, minute, second] = time;
    let leap = year % 4 == 0 && (year % 100 != 0 || year % 400 == 0);
    let days = match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 => 28 + u32::from(leap),
        _ => return None,
    };
    if year > 9999 || !(1..=days).contains(&day) || hour > 23 || minute > 59 || second > 60 {
        return None;
    }
    // Years start in March here, so that the leap day is the last day.
    let shifted = (month + 9) % 12;
    let years = u64::from(year + 400) - u64::from(month < 3);
    let day_of_year = u64::from((153 * shifted + 2) / 5 + day - 1);
    let days = years * 365 + years / 4 - years / 100 + years / 400 + day_of_year;
    // The same sum for 1 January 1970, which is in the shifted year 1969.
    let since = days.saturating_sub(865_565);
    let seconds = u64::from(hour) * 3600 + u64::from(minute) * 60 + u64::from(second);
    Some(if days < 865_565 {
        0
    } else {
        since * 86_400 + seconds
    })
}

/// Write a second as RFC 3339 does, such as `2026-12-28T10:00:00Z`. The reverse of
/// [`rfc3339`].
pub(crate) fn utc(second: u64) -> String {
    let second = second.min(LAST);
    let (days, second) = (second / 86_400, second % 86_400);
    // Years start in March here too, and 400 of them always have the same length.
    let days = days + 719_468;
    let (cycle, day) = (days / 146_097, days % 146_097);
    let year = (day - day / 1_460 + day / 36_524 - day / 146_096) / 365;
    let day = day - (365 * year + year / 4 - year / 100);
    let shifted = (5 * day + 2) / 153;
    let day = day - (153 * shifted + 2) / 5 + 1;
    let month = (shifted + 2) % 12 + 1;
    let year = year + cycle * 400 + u64::from(month < 3);
    let (hour, minute, second) = (second / 3600, second / 60 % 60, second % 60);
    format!("{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}Z")
}

/// Read a number of exactly this many digits from the start of a text.
pub(crate) fn digits(text: &mut &[u8], count: usize) -> Option<u32> {
    let (number, rest) = text.split_at_checked(count)?;
    *text = rest;
    number.iter().try_fold(0_u32, |sum, &b| {
        let digit = b.is_ascii_digit().then(|| u32::from(b - b'0'))?;
        sum.checked_mul(10)?.checked_add(digit)
    })
}

fn skip(text: &mut &[u8], expected: &[u8]) -> Option<()> {
    let (first, rest) = text.split_first()?;
    *text = rest;
    expected.contains(first).then_some(())
}

/// Read a date of RFC 3339, such as `2026-12-28T10:00:00Z`.
pub(crate) fn rfc3339(text: &str) -> Option<u64> {
    let text = &mut text.as_bytes();
    let year = digits(text, 4)?;
    skip(text, b"-")?;
    let month = digits(text, 2)?;
    skip(text, b"-")?;
    let day = digits(text, 2)?;
    skip(text, b"Tt ")?;
    let hour = digits(text, 2)?;
    skip(text, b":")?;
    let minute = digits(text, 2)?;
    skip(text, b":")?;
    let second = digits(text, 2)?;
    let local = unix([year, month, day], [hour, minute, second])?;
    if text.first() == Some(&b'.') {
        *text = &text[1..];
        let end = text.iter().position(|b| !b.is_ascii_digit())?;
        if end == 0 {
            return None;
        }
        *text = &text[end..];
    }
    let (&sign, rest) = text.split_first()?;
    *text = rest;
    if matches!(sign, b'Z' | b'z') {
        return text.is_empty().then_some(local);
    }
    let hours = digits(text, 2)?;
    skip(text, b":")?;
    let minutes = digits(text, 2)?;
    if !text.is_empty() || hours > 23 || minutes > 59 {
        return None;
    }
    let ahead = u64::from(hours) * 3600 + u64::from(minutes) * 60;
    match sign {
        b'+' => Some(local.saturating_sub(ahead)),
        b'-' => Some(local + ahead),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dates_are_counted_in_seconds() {
        for (text, expected) in [
            ("1970-01-01T00:00:00Z", 0),
            ("1970-03-01T00:00:00Z", 5_097_600),
            ("2000-02-29T12:30:01Z", 951_827_401),
            ("2026-12-22T00:00:00Z", 1_797_897_600),
            ("2026-12-22t00:00:00.123z", 1_797_897_600),
            ("2026-12-22T02:00:00+02:00", 1_797_897_600),
            ("2026-12-21T18:30:00-05:30", 1_797_897_600),
            ("2016-12-31T23:59:60Z", 1_483_228_800),
            ("1969-12-31T23:59:59Z", 0),
            ("0000-01-01T00:00:00Z", 0),
            ("9999-12-31T23:59:59Z", 253_402_300_799),
        ] {
            assert_eq!(rfc3339(text), Some(expected), "{text}");
        }
    }

    #[test]
    fn a_second_is_written_as_it_is_read() {
        for (second, expected) in [
            (0, "1970-01-01T00:00:00Z"),
            (5_097_600, "1970-03-01T00:00:00Z"),
            (951_827_401, "2000-02-29T12:30:01Z"),
            (1_797_897_600, "2026-12-22T00:00:00Z"),
            (LAST, "9999-12-31T23:59:59Z"),
            (u64::MAX, "9999-12-31T23:59:59Z"),
        ] {
            assert_eq!(utc(second), expected);
        }
        // Every day of 800 years, each at another time.
        for day in 0..292_200 {
            let second = day * 86_400 + day % 86_400;
            assert_eq!(rfc3339(&utc(second)), Some(second));
        }
    }

    #[test]
    fn a_header_names_the_second() {
        for (second, expected) in [
            (0, "Thu, 01 Jan 1970 00:00:00 GMT"),
            (1_797_897_600, "Tue, 22 Dec 2026 00:00:00 GMT"),
            (1_797_897_600, "Tue, 22 Dec 2026 00:00:00 GMT"),
            (1_797_897_601, "Tue, 22 Dec 2026 00:00:01 GMT"),
            // The clock can go back.
            (951_827_401, "Tue, 29 Feb 2000 12:30:01 GMT"),
            (LAST, "Fri, 31 Dec 9999 23:59:59 GMT"),
        ] {
            assert_eq!(at(second), expected, "{second}");
        }
        assert_ne!(now(), at(0));
    }

    #[test]
    fn other_texts_are_no_dates() {
        for text in [
            "",
            "2026",
            "2026-12-22",
            "2026-12-22T00:00:00",
            "2026-12-22T00:00:00.Z",
            "2026-12-22T00:00:00.1",
            "2026-12-22T00:00:00Zx",
            "2026-13-22T00:00:00Z",
            "2026-00-22T00:00:00Z",
            "2026-02-29T00:00:00Z",
            "2100-02-29T00:00:00Z",
            "2026-12-00T00:00:00Z",
            "2026-12-22T24:00:00Z",
            "2026-12-22T00:60:00Z",
            "2026-12-22T00:00:61Z",
            "2026-12-22T00:00:00+24:00",
            "2026-12-22T00:00:00+0100",
            "+026-12-22T00:00:00Z",
            "2026-12-22T00:00:00\u{e9}",
        ] {
            assert_eq!(rfc3339(text), None, "{text}");
        }
    }
}
