//! The Dashboard's words for times and durations, so every page says one the same way.

use std::time::{Duration, SystemTime};

use katabatic::events::parse_rfc3339;

use crate::markup::escape;
use crate::query::{self, Offset};

const DAY: u64 = 86_400;
const HOUR: u64 = 3_600;
const WEEKDAYS: [&str; 7] = [
    "Sunday",
    "Monday",
    "Tuesday",
    "Wednesday",
    "Thursday",
    "Friday",
    "Saturday",
];
const MONTHS: [&str; 12] = [
    "January",
    "February",
    "March",
    "April",
    "May",
    "June",
    "July",
    "August",
    "September",
    "October",
    "November",
    "December",
];

pub(crate) fn heading(day: Option<u64>, today: u64, at: Option<&str>) -> String {
    let (Some(day), Some(at)) = (day, at) else {
        return "Unknown day".into();
    };
    if day == today {
        return "Today".into();
    }
    if day + 1 == today {
        return "Yesterday".into();
    }
    let (date, month) = day_and_month(at);
    format!("{} {date} {month}", WEEKDAYS[((day + 4) % 7) as usize])
}

/// The day of the month and the month's name of a parsed `YYYY-MM-DDTHH:MM:SS` time. The time must
/// have parsed, so it is the fixed-width form and the slices are in range.
fn day_and_month(local: &str) -> (&str, &'static str) {
    let month = local[5..7].parse::<usize>().unwrap_or(1);
    (
        local[8..10].trim_start_matches('0'),
        MONTHS[month.saturating_sub(1) % 12],
    )
}

pub(crate) fn duration_text(seconds: u64) -> String {
    match (seconds / 3600, seconds / 60 % 60, seconds % 60) {
        (0, 0, seconds) => format!("{seconds}s"),
        (0, minutes, _) => format!("{minutes}m"),
        (hours, minutes, _) => format!("{hours}h {minutes:02}m"),
    }
}

// ledger.js's `ago` and app/wording.ts repeat this; tests/fixtures/durations.json checks all three.
pub(crate) fn ago(age: Duration) -> String {
    let secs = age.as_secs();
    let (count, unit) = match secs {
        0..10 => return "just now".into(),
        10..60 => (secs, "second"),
        60..HOUR => (secs / 60, "minute"),
        HOUR..DAY => (secs / HOUR, "hour"),
        _ => (secs / DAY, "day"),
    };
    format!("{count} {unit}{} ago", if count == 1 { "" } else { "s" })
}

/// Elapsed time in the Ledger's compact form: seconds show only under ten
/// minutes, and whole days take over from hours at 48.
// ledger.js's `compact` and app/wording.ts repeat this; tests/fixtures/durations.json checks all three.
pub(crate) fn compact_duration(seconds: u64) -> String {
    if seconds < 60 {
        return format!("{seconds}s");
    }
    let minutes = seconds / 60;
    if minutes < 60 {
        return match seconds % 60 {
            rest if minutes < 10 && rest > 0 => format!("{minutes}m {rest}s"),
            _ => format!("{minutes}m"),
        };
    }
    let hours = minutes / 60;
    if hours < 48 {
        return format!("{hours}h {}m", minutes % 60);
    }
    format!("{}d {}h", hours / 24, hours % 24)
}

/// A card time as `<time>`: the clock time at the offset, naming the day once it is more than a
/// day away, past or ahead, with the full local time on hover. Echoed from the status file, so a value that is
/// not a timestamp is escaped rather than trusted.
pub(crate) fn time_text(at: &str, offset: Option<Offset>, now: SystemTime) -> String {
    let Some(time) = parse_rfc3339(at) else {
        return escape(at);
    };
    let local = query::local(at, offset);
    let zone = zone_suffix(offset);
    let recent = match now.duration_since(time) {
        Ok(age) => age.as_secs() <= DAY,
        Err(_) => time
            .duration_since(now)
            .map_or(true, |ahead| ahead.as_secs() <= DAY),
    };
    let shown = if recent {
        hour_minute(&local).to_string()
    } else {
        let (date, month) = day_and_month(&local);
        format!(
            "{} {date} {} {}",
            &WEEKDAYS[((day_number(time, offset) + 4) % 7) as usize][..3],
            &month[..3],
            hour_minute(&local)
        )
    };
    format!(
        "<time datetime=\"{at}\" title=\"{} {}{zone}\">{shown}</time>",
        &local[..10],
        &local[11..19]
    )
}

/// Whole days since 1970-01-01, which was a Thursday, at the offset.
pub(crate) fn day_number(time: SystemTime, offset: Option<Offset>) -> u64 {
    time.duration_since(SystemTime::UNIX_EPOCH)
        .map_or(0, |since| since.as_secs())
        .saturating_add_signed(offset.map_or(0, Offset::seconds))
        / DAY
}

/// The `HH:MM` of a local `YYYY-MM-DDTHH:MM:SS` time. The time must have parsed, so it is the
/// fixed-width form and the slice is in range.
pub(crate) fn hour_minute(local: &str) -> &str {
    &local[11..16]
}

/// A local start time: the clock alone on the day it ended, else with its day and month.
pub(crate) fn started_text(local: &str, same_day: bool) -> String {
    if same_day {
        return hour_minute(local).to_string();
    }
    let (date, month) = day_and_month(local);
    format!("{date} {} {}", &month[..3], hour_minute(local))
}

/// `HH:MM` of a Unix time on the clock at the offset.
pub(crate) fn clock(secs: i64, offset: Option<Offset>) -> String {
    let of_day = (secs + offset.map_or(0, Offset::seconds)).rem_euclid(DAY as i64);
    format!(
        "{:02}:{:02}",
        of_day / HOUR as i64,
        of_day % HOUR as i64 / 60
    )
}

/// Without an offset every clock is UTC, and the text says so.
fn zone_suffix(offset: Option<Offset>) -> &'static str {
    if offset.is_none() { " UTC" } else { "" }
}

/// The header's note that clock times are UTC; absent when the query carries a usable `tz`.
pub(crate) fn utc_note(offset: Option<Offset>) -> &'static str {
    match offset {
        Some(_) => "",
        None => "<p>Times are in UTC.</p>\n",
    }
}

/// `from–to` on the clock at the offset, for two Unix times.
pub(crate) fn clock_range(from: i64, to: i64, offset: Option<Offset>) -> String {
    format!(
        "{}–{}{}",
        clock(from, offset),
        clock(to, offset),
        zone_suffix(offset)
    )
}

/// An instant as `<time>` reading `YYYY-MM-DD HH:MM` at the offset. Echoed from the database, so a
/// value that is not a timestamp is escaped rather than trusted.
pub(crate) fn date_time_text(at: &str, offset: Option<Offset>) -> String {
    if parse_rfc3339(at).is_none() {
        return escape(at);
    }
    // Slicing out date and HH:MM drops the `Z`, which shifted text would falsely carry.
    let shown = query::local(at, offset);
    format!(
        "<time datetime=\"{}\">{} {}</time>",
        escape(at),
        &shown[..10],
        hour_minute(&shown)
    )
}

/// An instant as `<time>` reading `HH:MM` at the offset, with the instant itself on hover. Echoed
/// from the log, so a value that is not a timestamp is escaped rather than trusted.
pub(crate) fn clock_time_text(at: &str, offset: Option<Offset>) -> String {
    let at_text = escape(at);
    if parse_rfc3339(at).is_none() {
        return format!("<time title=\"{at_text}\">{at_text}</time>");
    }
    let shown = query::local(at, offset);
    format!(
        "<time datetime=\"{at_text}\" title=\"{at_text}\">{}</time>",
        hour_minute(&shown)
    )
}

/// The words for a Child that is building its Box image, shown where the pass goes.
pub(crate) const BUILDING_IMAGE: &str = "building its Box image";

/// The words for a Box phase. `recover` is no pass: a recover Child's claim starts no Box of its
/// own. A phase this build does not know is returned as reported, unescaped.
pub(crate) fn pass(phase: &str) -> Option<String> {
    match phase {
        "recover" => None,
        "initial" => Some("initial pass".into()),
        "conflict-resolve" => Some("resolving conflicts".into()),
        _ => Some(
            phase
                .strip_prefix("fix-pass-")
                .filter(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
                .map_or_else(|| phase.to_string(), |n| format!("fix pass {n}")),
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_phase_reads_as_its_pass() {
        assert_eq!(pass("initial").as_deref(), Some("initial pass"));
        assert_eq!(pass("fix-pass-2").as_deref(), Some("fix pass 2"));
        assert_eq!(pass("fix-pass-12").as_deref(), Some("fix pass 12"));
        assert_eq!(
            pass("conflict-resolve").as_deref(),
            Some("resolving conflicts")
        );
        assert_eq!(pass("recover"), None);
    }

    #[test]
    fn an_unknown_phase_is_shown_as_reported() {
        for phase in [
            "fix-pass-",
            "fix-pass-x",
            "fix-pass-1a",
            "fix-pass--1",
            "fix-pass-+1",
            "later",
        ] {
            assert_eq!(pass(phase).as_deref(), Some(phase));
        }
    }

    /// The cases the page script's `compact` and `ago`, and app/wording.ts, are checked against too.
    #[test]
    fn durations_read_as_the_shared_table_says() {
        #[derive(serde::Deserialize)]
        struct Case {
            seconds: u64,
            compact: String,
            ago: String,
        }
        let cases: Vec<Case> =
            serde_json::from_str(include_str!("../../../tests/fixtures/durations.json")).unwrap();
        for case in cases {
            assert_eq!(
                compact_duration(case.seconds),
                case.compact,
                "{}s",
                case.seconds
            );
            assert_eq!(
                ago(Duration::from_secs(case.seconds)),
                case.ago,
                "{}s",
                case.seconds
            );
        }
    }

    #[test]
    fn an_instant_reads_as_date_and_minute() {
        let at = "2026-01-02T23:45:10Z";
        assert_eq!(
            date_time_text(at, None),
            "<time datetime=\"2026-01-02T23:45:10Z\">2026-01-02 23:45</time>"
        );
        assert_eq!(
            date_time_text(at, Some(Offset::minutes(60))),
            "<time datetime=\"2026-01-02T23:45:10Z\">2026-01-03 00:45</time>"
        );
        assert_eq!(date_time_text("<b>", None), "&lt;b&gt;");
    }

    #[test]
    fn a_clock_range_names_utc_only_without_an_offset() {
        assert_eq!(clock_range(0, 1_800, None), "00:00–00:30 UTC");
        assert_eq!(
            clock_range(0, 1_800, Some(Offset::minutes(60))),
            "01:00–01:30"
        );
    }

    #[test]
    fn a_duration_reads_in_compact_form() {
        assert_eq!(duration_text(5), "5s");
        assert_eq!(duration_text(45), "45s");
        assert_eq!(duration_text(725), "12m");
        assert_eq!(duration_text(1380), "23m");
        assert_eq!(duration_text(6720), "1h 52m");
        assert_eq!(duration_text(3780), "1h 03m");
    }
}
