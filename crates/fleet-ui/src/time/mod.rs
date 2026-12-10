// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Canonical timestamp presentation for fleet apps.

#[cfg(target_arch = "wasm32")]
pub mod clock;
#[cfg(target_arch = "wasm32")]
pub mod when;

use chrono::{DateTime, Datelike, TimeZone, Utc};

/// Format an ISO8601 UTC timestamp relative to `now_ms` (ms since epoch).
#[must_use]
pub fn time_ago(iso: &str, now_ms: i64) -> String {
    let Ok(parsed) = DateTime::parse_from_rfc3339(iso) else {
        return iso.to_string();
    };
    let then_ms = parsed.timestamp_millis();
    let delta = now_ms.saturating_sub(then_ms);

    if delta < 60_000 {
        return "just now".to_string();
    }

    let secs = delta / 1_000;
    let mins = secs / 60;
    let hours = mins / 60;
    let days = hours / 24;

    if mins < 60 {
        return format!("{mins}m ago");
    }
    if hours < 24 {
        return format!("{hours}h ago");
    }
    if days < 7 {
        return format!("{days}d ago");
    }

    let d: DateTime<Utc> = Utc
        .timestamp_millis_opt(then_ms)
        .single()
        .unwrap_or_else(Utc::now);
    format!("{} {}", month_abbrev(d.month()), d.day())
}

#[must_use]
pub fn format_duration(ms: u64) -> String {
    if ms < 1000 {
        return format!("{ms}ms");
    }
    let s = ms / 1000;
    let frac = ms % 1000;
    format!("{s}.{frac:03}s")
}

/// `DuckDB` timestamps carry no timezone; we assume UTC.
#[must_use]
pub fn parse_timestamp(s: &str) -> Option<DateTime<Utc>> {
    if let Ok(dt) = DateTime::parse_from_rfc3339(s) {
        return Some(dt.with_timezone(&Utc));
    }
    chrono::NaiveDateTime::parse_from_str(s, "%Y-%m-%d %H:%M:%S%.f")
        .ok()
        .map(|naive| naive.and_utc())
}

#[must_use]
pub fn time_until(target_ms: i64, now_ms: i64) -> String {
    let remaining = target_ms - now_ms;
    if remaining <= 0 {
        return "overdue".to_string();
    }

    let secs = remaining / 1_000;
    let mins = secs / 60;
    let hours = mins / 60;

    if mins < 1 {
        "in <1m".to_string()
    } else if mins < 60 {
        format!("in {mins}m")
    } else if hours < 24 {
        format!("in {hours}h")
    } else {
        format!("in {}d", hours / 24)
    }
}

fn month_abbrev(m: u32) -> &'static str {
    match m {
        1 => "Jan",
        2 => "Feb",
        3 => "Mar",
        4 => "Apr",
        5 => "May",
        6 => "Jun",
        7 => "Jul",
        8 => "Aug",
        9 => "Sep",
        10 => "Oct",
        11 => "Nov",
        12 => "Dec",
        _ => "???",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn now() -> i64 {
        DateTime::parse_from_rfc3339("2026-04-18T12:00:00Z")
            .unwrap()
            .timestamp_millis()
    }

    #[test]
    fn time_ago_cases() {
        let now = now();
        for (input, expected) in [
            ("2026-04-18T11:59:30Z", "just now"),
            ("2026-04-18T12:00:30Z", "just now"),
            ("2026-04-18T11:55:00Z", "5m ago"),
            ("2026-04-18T11:01:00Z", "59m ago"),
            ("2026-04-18T10:00:00Z", "2h ago"),
            ("2026-04-17T13:00:00Z", "23h ago"),
            ("2026-04-16T12:00:00Z", "2d ago"),
            ("2026-04-13T12:00:01Z", "4d ago"),
            ("2026-04-08T12:00:00Z", "Apr 8"),
            ("not a date", "not a date"),
        ] {
            assert_eq!(time_ago(input, now), expected, "{input}");
        }
    }

    #[test]
    fn parse_timestamp_cases() {
        let noon = Utc.with_ymd_and_hms(2026, 4, 18, 12, 0, 0).unwrap();
        for input in [
            "2026-04-18T12:00:00Z",
            "2026-04-18T14:00:00+02:00",
            "2026-04-18 12:00:00",
        ] {
            assert_eq!(parse_timestamp(input), Some(noon), "{input}");
        }
        let frac = parse_timestamp("2026-04-18 12:00:00.123456").unwrap();
        assert_eq!(frac.timestamp(), 1_776_513_600);
        assert_eq!(frac.timestamp_subsec_micros(), 123_456);
        assert!(parse_timestamp("not a date").is_none());
        assert!(parse_timestamp("").is_none());
    }

    #[test]
    fn time_until_cases() {
        let now = now();
        for (delta_ms, expected) in [
            (30_000, "in <1m"),
            (5 * 60_000, "in 5m"),
            (90 * 60_000, "in 1h"),
            (25 * 3_600_000, "in 1d"),
            (0, "overdue"),
            (-1_000, "overdue"),
            (-3_600_000, "overdue"),
        ] {
            assert_eq!(time_until(now + delta_ms, now), expected, "{delta_ms}");
        }
    }

    #[test]
    fn format_duration_contract() {
        assert_eq!(format_duration(0), "0ms");
        assert_eq!(format_duration(9), "9ms");
        assert_eq!(format_duration(10), "10ms");
        assert_eq!(format_duration(482), "482ms");
        assert_eq!(format_duration(999), "999ms");
        assert_eq!(format_duration(1000), "1.000s");
        assert_eq!(format_duration(1005), "1.005s");
        assert_eq!(format_duration(1240), "1.240s");
    }
}
