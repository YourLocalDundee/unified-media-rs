//! JavaScript built-ins the old app's adapters rely on, reproduced exactly.
//!
//! Each of these shows up in a URL or a field of every result, so "close enough" is not close
//! enough: a differently-encoded query string is a different search, and a differently-formatted
//! date is a difference in every row when the two are compared.

/// `encodeURIComponent`.
///
/// Escapes everything except the unreserved set JavaScript keeps literal: alphanumerics and
/// `- _ . ! ~ * ' ( )`. Notably `!`, `'`, `(`, `)` and `*` stay literal here while most Rust
/// percent-encoding sets escape them, which is why this is hand-written rather than borrowed from
/// the `url` crate.
pub fn encode_uri_component(input: &str) -> String {
    const KEEP: &[u8] = b"-_.!~*'()";
    let mut out = String::with_capacity(input.len());
    for byte in input.as_bytes() {
        if byte.is_ascii_alphanumeric() || KEEP.contains(byte) {
            out.push(*byte as char);
        } else {
            out.push('%');
            out.push_str(&format!("{byte:02X}"));
        }
    }
    out
}

const DAY_NAMES: [&str; 7] = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];
const MONTH_NAMES: [&str; 12] = [
    "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
];

/// Civil date from a day count since the Unix epoch — Howard Hinnant's `civil_from_days`.
///
/// Written out rather than pulled from a date crate: this and [`to_utc_string`] are the only date
/// arithmetic in the workspace, and a dependency for twenty lines of arithmetic that has to match
/// JavaScript exactly is a poor trade.
fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64; // [0, 146096]
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365; // [0, 399]
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100); // [0, 365]
    let mp = (5 * doy + 2) / 153; // [0, 11], March-based
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32; // [1, 31]
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32; // [1, 12]
    (if m <= 2 { y + 1 } else { y }, m, d)
}

/// `new Date(seconds * 1000).toUTCString()` — for example `Thu, 20 Aug 2026 14:00:00 GMT`.
///
/// The old app adapters build every `publishDate` this way from a Unix timestamp, so the string shape
/// including the two-digit day padding and the trailing `GMT` is part of the wire contract.
pub fn to_utc_string(unix_seconds: i64) -> String {
    let days = unix_seconds.div_euclid(86_400);
    let secs_of_day = unix_seconds.rem_euclid(86_400);
    let (year, month, day) = civil_from_days(days);
    // 1970-01-01 was a Thursday, which is index 4.
    let weekday = (days + 4).rem_euclid(7) as usize;
    format!(
        "{}, {:02} {} {} {:02}:{:02}:{:02} GMT",
        DAY_NAMES[weekday],
        day,
        MONTH_NAMES[(month - 1) as usize],
        year,
        secs_of_day / 3600,
        (secs_of_day % 3600) / 60,
        secs_of_day % 60,
    )
}

/// Days since the Unix epoch for a civil date — Hinnant's `days_from_civil`, the inverse of
/// [`civil_from_days`].
fn days_from_civil(year: i64, month: u32, day: u32) -> i64 {
    let y = if month <= 2 { year - 1 } else { year };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = (y - era * 400) as u64; // [0, 399]
    let mp = if month > 2 { month - 3 } else { month + 9 } as u64; // March-based
    let doy = (153 * mp + 2) / 5 + day as u64 - 1; // [0, 365]
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy; // [0, 146096]
    era * 146_097 + doe as i64 - 719_468
}

/// Parse the ISO-8601 shapes `new Date(string)` is given by these APIs, to Unix seconds.
///
/// Only what the sources actually emit: `YYYY-MM-DDTHH:MM:SS` with an optional fractional part and
/// an optional `Z` or `±HH:MM` offset, and a bare `YYYY-MM-DD`. Anything else is `None`, which the
/// caller turns into the same `Invalid Date` string JavaScript produces.
pub fn parse_iso8601(input: &str) -> Option<i64> {
    let s = input.trim();
    let (date, rest) = s.split_once(['T', ' ']).unwrap_or((s, ""));
    let mut date_parts = date.split('-');
    let year: i64 = date_parts.next()?.parse().ok()?;
    let month: u32 = date_parts.next()?.parse().ok()?;
    let day: u32 = date_parts.next()?.parse().ok()?;
    if !(1..=12).contains(&month) || !(1..=31).contains(&day) {
        return None;
    }

    let mut seconds = days_from_civil(year, month, day) * 86_400;
    if rest.is_empty() {
        return Some(seconds);
    }

    // Split the offset off the time before parsing it.
    let (time, offset) = match rest.find(['Z', 'z']) {
        Some(idx) => (&rest[..idx], 0),
        None => match rest.rfind(['+', '-']) {
            Some(idx) => {
                let raw = &rest[idx..];
                let sign = if raw.starts_with('-') { -1 } else { 1 };
                let mut hm = raw[1..].split(':');
                let hours: i64 = hm.next()?.parse().ok()?;
                let minutes: i64 = hm.next().unwrap_or("0").parse().ok()?;
                (&rest[..idx], sign * (hours * 3600 + minutes * 60))
            }
            None => (rest, 0),
        },
    };

    let mut time_parts = time.split(':');
    let hours: i64 = time_parts.next()?.parse().ok()?;
    let minutes: i64 = time_parts.next().unwrap_or("0").parse().ok()?;
    // Fractional seconds are dropped, as `toUTCString` shows whole seconds only.
    let secs: i64 = time_parts
        .next()
        .unwrap_or("0")
        .split('.')
        .next()
        .unwrap_or("0")
        .parse()
        .ok()?;
    seconds += hours * 3600 + minutes * 60 + secs - offset;
    Some(seconds)
}

/// `new Date(string).toUTCString()`, including JavaScript's literal `Invalid Date` for a string it
/// cannot parse.
pub fn date_string_to_utc_string(input: &str) -> String {
    match parse_iso8601(input) {
        Some(seconds) => to_utc_string(seconds),
        None => "Invalid Date".to_string(),
    }
}

/// Read each row on its own, so one the shape does not fit costs that row and not the response.
///
/// A `null` counts as a missing field: the old app reads these with `?? 0`, `|| 0` or `?.`, all of
/// which treat the two alike.
pub fn rows_from<T: serde::de::DeserializeOwned>(rows: Vec<serde_json::Value>) -> Vec<T> {
    rows.into_iter()
        .filter_map(|mut row| {
            if let serde_json::Value::Object(fields) = &mut row {
                fields.retain(|_, value| !value.is_null());
            }
            serde_json::from_value(row).ok()
        })
        .collect()
}

/// [`rows_from`] for a list inside a response: `#[serde(default, deserialize_with = "rows")]`.
pub fn rows<'de, D, T>(deserializer: D) -> Result<Option<Vec<T>>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: serde::de::DeserializeOwned,
{
    let rows: Option<Vec<serde_json::Value>> = serde::Deserialize::deserialize(deserializer)?;
    Ok(rows.map(rows_from))
}

/// Deserialize a JSON object into its entries **in document order**.
///
/// `serde_json`'s map is sorted by key unless its `preserve_order` feature is on, while JavaScript
/// iterates string keys in insertion order. For an API that returns an object keyed by show title
/// and an adapter that walks it with `Object.values`, that difference reorders every result.
pub fn json_object_in_order<T: serde::de::DeserializeOwned>(body: &str) -> Vec<(String, T)> {
    use serde::de::{Deserializer, MapAccess, Visitor};
    use std::fmt;
    use std::marker::PhantomData;

    struct Ordered<T>(PhantomData<T>);

    impl<'de, T: serde::de::DeserializeOwned> Visitor<'de> for Ordered<T> {
        type Value = Vec<(String, T)>;

        fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.write_str("a JSON object")
        }

        fn visit_map<M: MapAccess<'de>>(self, mut map: M) -> Result<Self::Value, M::Error> {
            let mut entries = Vec::new();
            while let Some((key, value)) = map.next_entry::<String, T>()? {
                entries.push((key, value));
            }
            Ok(entries)
        }
    }

    let mut de = serde_json::Deserializer::from_str(body);
    de.deserialize_map(Ordered(PhantomData)).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encodes_the_same_characters_javascript_leaves_alone() {
        assert_eq!(encode_uri_component("one piece"), "one%20piece");
        assert_eq!(encode_uri_component("a+b&c=d"), "a%2Bb%26c%3Dd");
        // The set encodeURIComponent keeps literal and most Rust encoders do not.
        assert_eq!(encode_uri_component("-_.!~*'()"), "-_.!~*'()");
        assert_eq!(encode_uri_component("/?#[]@"), "%2F%3F%23%5B%5D%40");
        // Multi-byte characters are percent-encoded per UTF-8 byte.
        assert_eq!(encode_uri_component("進撃"), "%E9%80%B2%E6%92%83");
    }

    #[test]
    fn parses_the_iso_shapes_the_apis_emit() {
        // Knaben's shape, offset included.
        assert_eq!(
            date_string_to_utc_string("2026-06-22T01:40:00+00:00"),
            "Mon, 22 Jun 2026 01:40:00 GMT"
        );
        assert_eq!(
            date_string_to_utc_string("2026-06-22T03:40:00+02:00"),
            "Mon, 22 Jun 2026 01:40:00 GMT"
        );
        assert_eq!(
            date_string_to_utc_string("2026-06-21T21:40:00-04:00"),
            "Mon, 22 Jun 2026 01:40:00 GMT"
        );
        assert_eq!(
            date_string_to_utc_string("2026-06-22T01:40:00Z"),
            "Mon, 22 Jun 2026 01:40:00 GMT"
        );
        assert_eq!(
            date_string_to_utc_string("2026-06-22"),
            "Mon, 22 Jun 2026 00:00:00 GMT"
        );
        // What JavaScript prints for a string it cannot parse.
        assert_eq!(date_string_to_utc_string("not a date"), "Invalid Date");
        assert_eq!(date_string_to_utc_string(""), "Invalid Date");
    }

    #[test]
    fn civil_days_round_trip() {
        for seconds in [0i64, 1_000_000_000, 1_755_000_000, -86_400] {
            let (y, m, d) = civil_from_days(seconds.div_euclid(86_400));
            assert_eq!(days_from_civil(y, m, d), seconds.div_euclid(86_400));
        }
    }

    #[test]
    fn formats_dates_the_way_to_utc_string_does() {
        assert_eq!(to_utc_string(0), "Thu, 01 Jan 1970 00:00:00 GMT");
        assert_eq!(
            to_utc_string(1_755_000_000),
            "Tue, 12 Aug 2025 12:00:00 GMT"
        );
        assert_eq!(
            to_utc_string(1_000_000_000),
            "Sun, 09 Sep 2001 01:46:40 GMT"
        );
        // A leap day, and the last second before one.
        assert_eq!(
            to_utc_string(1_709_164_800),
            "Thu, 29 Feb 2024 00:00:00 GMT"
        );
        assert_eq!(
            to_utc_string(1_709_164_799),
            "Wed, 28 Feb 2024 23:59:59 GMT"
        );
        // Before the epoch, which a zero/absent timestamp can produce.
        assert_eq!(to_utc_string(-1), "Wed, 31 Dec 1969 23:59:59 GMT");
    }
}
