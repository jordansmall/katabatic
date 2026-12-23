//! The Awake window evaluator, as a table of zones, spans and instants.

use katabatic::awake::{Zone, awake, next_change};
use katabatic::description::Span;

/// Days since 1970-01-01 of a proleptic Gregorian date.
fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146097 + doe - 719468
}

/// The Unix time of a `YYYY-MM-DD HH:MM` UTC instant.
fn utc(text: &str) -> i64 {
    let n: Vec<i64> = text
        .split(|c: char| !c.is_ascii_digit())
        .map(|p| p.parse().unwrap())
        .collect();
    days_from_civil(n[0], n[1], n[2]) * 86400 + n[3] * 3600 + n[4] * 60
}

fn spans(json: &str) -> Vec<Span> {
    serde_json::from_str(json).unwrap()
}

struct Row {
    name: &'static str,
    zone: &'static str,
    spans: &'static str,
    at: &'static str,
    awake: bool,
    next: Option<&'static str>,
}

fn check(rows: &[Row]) {
    for row in rows {
        let zone = if row.zone.is_empty() {
            Zone::utc()
        } else {
            Zone::from_posix(row.zone).unwrap()
        };
        let spans = spans(row.spans);
        let at = utc(row.at);
        assert_eq!(awake(&spans, &zone, at), row.awake, "{}: awake", row.name);
        assert_eq!(
            next_change(&spans, &zone, at),
            row.next.map(utc),
            "{}: next change",
            row.name
        );
    }
}

fn row(
    name: &'static str,
    zone: &'static str,
    spans: &'static str,
    at: &'static str,
    awake: bool,
    next: Option<&'static str>,
) -> Row {
    Row {
        name,
        zone,
        spans,
        at,
        awake,
        next,
    }
}

const OFFICE: &str = r#"[{"start":"09:00","end":"17:00"}]"#;
const NIGHT: &str = r#"[{"start":"22:00","end":"06:00"}]"#;
// 2024-05-01 is a Wednesday.
const MONDAY_WEDNESDAY: &str = r#"[{"start":"09:00","end":"17:00","days":["mon","wed"]}]"#;
const FRIDAY_NIGHT: &str = r#"[{"start":"22:00","end":"06:00","days":["fri"]}]"#;
const SPLIT_DAY: &str = r#"[{"start":"09:00","end":"12:00"},{"start":"12:00","end":"17:00"},{"start":"20:00","end":"21:00","days":["wed"]}]"#;
// Europe/London: BST starts 2024-03-31 01:00 UTC and ends 2024-10-27 01:00 UTC.
const LONDON: &str = "GMT0BST,M3.5.0/1,M10.5.0";

#[test]
fn a_plain_span() {
    check(&[
        row(
            "before",
            "",
            OFFICE,
            "2024-05-01 08:59",
            false,
            Some("2024-05-01 09:00"),
        ),
        row(
            "at start",
            "",
            OFFICE,
            "2024-05-01 09:00",
            true,
            Some("2024-05-01 17:00"),
        ),
        row(
            "at end",
            "",
            OFFICE,
            "2024-05-01 17:00",
            false,
            Some("2024-05-02 09:00"),
        ),
    ]);
}

#[test]
fn a_span_crossing_midnight() {
    check(&[
        row(
            "evening",
            "",
            NIGHT,
            "2024-05-01 23:00",
            true,
            Some("2024-05-02 06:00"),
        ),
        row(
            "after midnight",
            "",
            NIGHT,
            "2024-05-02 03:00",
            true,
            Some("2024-05-02 06:00"),
        ),
        row(
            "day",
            "",
            NIGHT,
            "2024-05-02 12:00",
            false,
            Some("2024-05-02 22:00"),
        ),
    ]);
}

#[test]
fn a_span_limited_to_weekdays() {
    check(&[
        row(
            "listed day",
            "",
            MONDAY_WEDNESDAY,
            "2024-05-01 10:00",
            true,
            Some("2024-05-01 17:00"),
        ),
        row(
            "other day",
            "",
            MONDAY_WEDNESDAY,
            "2024-05-02 10:00",
            false,
            Some("2024-05-06 09:00"),
        ),
        row(
            "after the span on a listed day",
            "",
            MONDAY_WEDNESDAY,
            "2024-05-01 17:00",
            false,
            Some("2024-05-06 09:00"),
        ),
    ]);
}

#[test]
fn a_span_crossing_midnight_from_a_chosen_weekday() {
    check(&[
        row(
            "friday before the start",
            "",
            FRIDAY_NIGHT,
            "2024-05-03 03:00",
            false,
            Some("2024-05-03 22:00"),
        ),
        row(
            "friday evening",
            "",
            FRIDAY_NIGHT,
            "2024-05-03 23:00",
            true,
            Some("2024-05-04 06:00"),
        ),
        row(
            "saturday early",
            "",
            FRIDAY_NIGHT,
            "2024-05-04 03:00",
            true,
            Some("2024-05-04 06:00"),
        ),
        row(
            "saturday evening",
            "",
            FRIDAY_NIGHT,
            "2024-05-04 23:00",
            false,
            Some("2024-05-10 22:00"),
        ),
    ]);
}

#[test]
fn several_spans_together() {
    check(&[
        row(
            "first",
            "",
            SPLIT_DAY,
            "2024-05-01 10:00",
            true,
            Some("2024-05-01 17:00"),
        ),
        row(
            "join of adjacent spans",
            "",
            SPLIT_DAY,
            "2024-05-01 12:00",
            true,
            Some("2024-05-01 17:00"),
        ),
        row(
            "gap",
            "",
            SPLIT_DAY,
            "2024-05-01 18:00",
            false,
            Some("2024-05-01 20:00"),
        ),
        row(
            "third",
            "",
            SPLIT_DAY,
            "2024-05-01 20:30",
            true,
            Some("2024-05-01 21:00"),
        ),
    ]);
}

#[test]
fn a_window_that_never_changes() {
    check(&[
        row("no spans", "", "[]", "2024-05-01 10:00", true, None),
        row(
            "whole day",
            "",
            r#"[{"start":"00:00","end":"00:00"}]"#,
            "2024-05-01 10:00",
            true,
            None,
        ),
        row(
            "never",
            "",
            r#"[{"start":"09:00","end":"17:00","days":[]}]"#,
            "2024-05-01 10:00",
            false,
            None,
        ),
    ]);
}

#[test]
fn spring_forward_skips_an_hour_of_wall_clock() {
    let starts_in_skipped_hour = r#"[{"start":"01:30","end":"03:00"}]"#;
    check(&[
        row(
            "evening before",
            LONDON,
            starts_in_skipped_hour,
            "2024-03-30 23:00",
            false,
            Some("2024-03-31 01:00"),
        ),
        row(
            "at the change",
            LONDON,
            starts_in_skipped_hour,
            "2024-03-31 01:00",
            true,
            Some("2024-03-31 02:00"),
        ),
        row(
            "night span an hour shorter",
            LONDON,
            NIGHT,
            "2024-03-30 22:00",
            true,
            Some("2024-03-31 05:00"),
        ),
        row(
            "wall clock before 09:00",
            LONDON,
            OFFICE,
            "2024-03-31 07:59",
            false,
            Some("2024-03-31 08:00"),
        ),
        row(
            "wall clock from 09:00",
            LONDON,
            OFFICE,
            "2024-03-31 08:00",
            true,
            Some("2024-03-31 16:00"),
        ),
    ]);
}

#[test]
fn fall_back_repeats_an_hour_of_wall_clock() {
    let repeated_half_hour = r#"[{"start":"01:00","end":"01:30"}]"#;
    let across_the_change = r#"[{"start":"01:00","end":"03:00"}]"#;
    check(&[
        row(
            "evening before",
            LONDON,
            repeated_half_hour,
            "2024-10-26 23:00",
            false,
            Some("2024-10-27 00:00"),
        ),
        row(
            "first time through",
            LONDON,
            repeated_half_hour,
            "2024-10-27 00:00",
            true,
            Some("2024-10-27 00:30"),
        ),
        row(
            "between the two",
            LONDON,
            repeated_half_hour,
            "2024-10-27 00:30",
            false,
            Some("2024-10-27 01:00"),
        ),
        row(
            "second time through",
            LONDON,
            repeated_half_hour,
            "2024-10-27 01:00",
            true,
            Some("2024-10-27 01:30"),
        ),
        row(
            "no change at the change",
            LONDON,
            across_the_change,
            "2024-10-27 00:30",
            true,
            Some("2024-10-27 03:00"),
        ),
        row(
            "night span an hour longer",
            LONDON,
            NIGHT,
            "2024-10-26 21:00",
            true,
            Some("2024-10-27 06:00"),
        ),
        row(
            "wall clock before 09:00",
            LONDON,
            OFFICE,
            "2024-10-27 08:59",
            false,
            Some("2024-10-27 09:00"),
        ),
    ]);
}

#[test]
fn daylight_saving_in_other_zones() {
    // America/New_York: EDT starts 2024-03-10 07:00 UTC. Australia/Sydney: AEDT starts
    // 2024-10-05 16:00 UTC, in the southern spring.
    let new_york = "EST5EDT,M3.2.0,M11.1.0";
    let sydney = "AEST-10AEDT,M10.1.0,M4.1.0/3";
    check(&[
        row(
            "new york 08:59 EDT",
            new_york,
            OFFICE,
            "2024-03-10 12:59",
            false,
            Some("2024-03-10 13:00"),
        ),
        row(
            "new york 09:00 EDT",
            new_york,
            OFFICE,
            "2024-03-10 13:00",
            true,
            Some("2024-03-10 21:00"),
        ),
        row(
            "sydney 08:59 AEDT",
            sydney,
            OFFICE,
            "2024-10-05 21:59",
            false,
            Some("2024-10-05 22:00"),
        ),
        row(
            "sydney 09:59 AEDT",
            sydney,
            OFFICE,
            "2024-10-05 22:59",
            true,
            Some("2024-10-06 06:00"),
        ),
    ]);
}

#[test]
fn a_rule_without_daylight_saving_keeps_its_offset() {
    check(&[
        row(
            "quoted name",
            "<+03>-3",
            OFFICE,
            "2024-05-01 05:59",
            false,
            Some("2024-05-01 06:00"),
        ),
        row(
            "west of UTC",
            "<-0330>3:30",
            OFFICE,
            "2024-05-01 12:30",
            true,
            Some("2024-05-01 20:30"),
        ),
    ]);
}

#[test]
fn a_malformed_rule_is_refused() {
    for rule in [
        "",
        "EST",
        "EST5EDT,M13.1.0,M11.1.0",
        "EST5EDT,M3.2.0",
        "EST5 junk",
        "E5",
    ] {
        assert!(Zone::from_posix(rule).is_err(), "{rule:?}");
    }
}

/// A version 2 TZif file: transitions as (Unix time, type index), types as (UT offset, is DST).
fn tzif(transitions: &[(i64, u8)], types: &[(i32, bool)], footer: &str) -> Vec<u8> {
    fn header(out: &mut Vec<u8>, version: u8, counts: [u32; 6]) {
        out.extend(b"TZif");
        out.push(version);
        out.extend([0; 15]);
        for count in counts {
            out.extend(count.to_be_bytes());
        }
    }
    let mut out = Vec::new();
    // The version 1 block, which readers skip: one type and one abbreviation byte.
    header(&mut out, b'2', [0, 0, 0, 0, 1, 1]);
    out.extend([0; 6]);
    out.push(0);
    header(
        &mut out,
        b'2',
        [
            0,
            0,
            0,
            transitions.len() as u32,
            types.len() as u32,
            types.len() as u32,
        ],
    );
    for (time, _) in transitions {
        out.extend(time.to_be_bytes());
    }
    out.extend(transitions.iter().map(|&(_, index)| index));
    for (index, &(offset, dst)) in types.iter().enumerate() {
        out.extend(offset.to_be_bytes());
        out.push(u8::from(dst));
        out.push(index as u8);
    }
    out.extend(std::iter::repeat_n(0, types.len()));
    out.extend(b"\n");
    out.extend(footer.as_bytes());
    out.extend(b"\n");
    out
}

fn check_zone(zone: &Zone, rows: &[(&str, &str, bool, Option<&str>)]) {
    let spans = spans(OFFICE);
    for &(name, at, is_awake, next) in rows {
        let at = utc(at);
        assert_eq!(awake(&spans, zone, at), is_awake, "{name}: awake");
        assert_eq!(
            next_change(&spans, zone, at),
            next.map(utc),
            "{name}: next change"
        );
    }
}

#[test]
fn a_tzif_file_with_only_a_footer_follows_its_rule() {
    let zone = Zone::from_tzif(&tzif(&[], &[(0, false)], LONDON)).unwrap();
    check_zone(
        &zone,
        &[
            ("winter", "2024-03-30 12:00", true, Some("2024-03-30 17:00")),
            (
                "an hour into BST",
                "2024-04-01 08:00",
                true,
                Some("2024-04-01 16:00"),
            ),
            (
                "before BST ends",
                "2024-10-26 16:30",
                false,
                Some("2024-10-27 09:00"),
            ),
        ],
    );
}

#[test]
fn a_tzif_file_uses_its_transitions_then_its_footer() {
    let transitions = [(utc("1980-01-01 00:00"), 1), (utc("2000-01-01 00:00"), 2)];
    let types = [(-5 * 3600, false), (3600, false), (0, false)];
    let zone = Zone::from_tzif(&tzif(&transitions, &types, LONDON)).unwrap();
    check_zone(
        &zone,
        &[
            (
                "before the first transition",
                "1970-12-01 14:00",
                true,
                Some("1970-12-01 22:00"),
            ),
            (
                "between transitions",
                "1990-12-01 08:30",
                true,
                Some("1990-12-01 16:00"),
            ),
            (
                "footer summer",
                "2000-06-01 08:30",
                true,
                Some("2000-06-01 16:00"),
            ),
            (
                "footer winter",
                "2000-12-01 08:30",
                false,
                Some("2000-12-01 09:00"),
            ),
        ],
    );
}

#[test]
fn an_empty_footer_keeps_the_last_offset() {
    let transitions = [(utc("1980-01-01 00:00"), 1)];
    let types = [(0, false), (3600, false)];
    let zone = Zone::from_tzif(&tzif(&transitions, &types, "")).unwrap();
    check_zone(
        &zone,
        &[("summer", "2024-07-01 08:30", true, Some("2024-07-01 16:00"))],
    );
}

#[test]
fn damaged_tzif_bytes_are_refused() {
    let good = tzif(
        &[(utc("1980-01-01 00:00"), 0)],
        &[(3600, false)],
        "GMT0BST,M3.5.0/1,M10.5.0",
    );
    assert!(Zone::from_tzif(&good).is_ok());
    // Every proper prefix is truncated somewhere: in a header, a block or the footer.
    for len in 0..good.len() {
        assert!(Zone::from_tzif(&good[..len]).is_err(), "prefix of {len}");
    }
    let mut version_1 = good.clone();
    version_1[4] = 0;
    let bad_index = tzif(&[(0, 3)], &[(0, false)], "");
    let bad_footer = tzif(&[], &[(0, false)], "EST5 junk");
    let unordered = tzif(&[(5, 0), (5, 0)], &[(0, false)], "");
    for (name, bytes) in [
        ("empty", Vec::new()),
        (
            "text",
            b"not a time zone file at all, not even close".to_vec(),
        ),
        ("version 1", version_1),
        ("type index", bad_index),
        ("footer rule", bad_footer),
        ("ascending", unordered),
    ] {
        assert!(Zone::from_tzif(&bytes).is_err(), "{name}");
    }
}
