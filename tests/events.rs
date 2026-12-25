use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use katabatic::events::{Event, Writer};
use katabatic::removal::Removal;

static COUNTER: AtomicU64 = AtomicU64::new(0);

fn scratch(label: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!(
        "katabatic-events-{label}-{}-{}-{nanos}",
        std::process::id(),
        COUNTER.fetch_add(1, Ordering::Relaxed)
    ));
    fs::create_dir_all(&dir).unwrap();
    dir
}

const AN_ID: &str = "01927f3e-8a5c-7b2d-9e41-5c6d7e8f9a0b";

/// 2026-01-02T03:04:05Z
fn jan_2() -> SystemTime {
    UNIX_EPOCH + Duration::from_secs(1_767_323_045)
}

#[test]
fn an_event_is_one_line_in_the_days_file_and_on_the_sink() {
    let root = scratch("one");
    let mut sink = Vec::new();
    let mut writer = Writer::new(&root, &mut sink).unwrap();
    writer.write_as(AN_ID, jan_2(), &Event::Stopping).unwrap();
    drop(writer);

    let line = format!(
        "{{\"schema\":1,\"id\":\"{AN_ID}\",\"at\":\"2026-01-02T03:04:05Z\",\"event\":\"stopping\"}}\n"
    );
    assert_eq!(
        fs::read_to_string(root.join("events").join("2026-01-02.jsonl")).unwrap(),
        line
    );
    assert_eq!(String::from_utf8(sink).unwrap(), line);
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn an_event_after_midnight_opens_a_new_file_and_keeps_the_old_one() {
    let root = scratch("midnight");
    let mut writer = Writer::new(&root, Vec::new()).unwrap();
    // 2026-01-02T23:59:59Z, then one second later.
    let before = UNIX_EPOCH + Duration::from_secs(1_767_398_399);
    writer.write_as(AN_ID, before, &Event::Stopping).unwrap();
    writer
        .write_as(AN_ID, before + Duration::from_secs(1), &Event::Stopping)
        .unwrap();
    drop(writer);

    let read = |name: &str| fs::read_to_string(root.join("events").join(name)).unwrap();
    assert_eq!(
        read("2026-01-02.jsonl"),
        format!(
            "{{\"schema\":1,\"id\":\"{AN_ID}\",\"at\":\"2026-01-02T23:59:59Z\",\"event\":\"stopping\"}}\n"
        )
    );
    assert_eq!(
        read("2026-01-03.jsonl"),
        format!(
            "{{\"schema\":1,\"id\":\"{AN_ID}\",\"at\":\"2026-01-03T00:00:00Z\",\"event\":\"stopping\"}}\n"
        )
    );
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn a_second_writer_on_the_same_day_appends() {
    let root = scratch("append");
    for _ in 0..2 {
        let mut writer = Writer::new(&root, Vec::new()).unwrap();
        writer.write(jan_2(), &Event::Stopping).unwrap();
    }

    let text = fs::read_to_string(root.join("events").join("2026-01-02.jsonl")).unwrap();
    assert_eq!(text.lines().count(), 2);
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn a_written_time_parses_back_to_the_same_second() {
    // The epoch, a leap day, the end of a year, and the year 2100 (not a leap year).
    for secs in [
        0,
        951_782_400,
        1_709_208_000,
        1_767_323_045,
        1_798_761_599,
        4_107_542_400,
    ] {
        let time = UNIX_EPOCH + Duration::from_secs(secs);
        let text = katabatic::events::rfc3339(time).unwrap();
        assert_eq!(
            katabatic::events::parse_rfc3339(&text),
            Some(time),
            "{text}"
        );
    }
}

#[test]
fn text_that_is_not_a_written_time_does_not_parse() {
    for text in [
        "",
        "yesterday",
        "2026-01-02 03:04:05Z",
        "2026-13-02T03:04:05Z",
        "2026-02-30T03:04:05Z",
        "2026-01-02T24:04:05Z",
        "2026-01-02T03:04:05",
        "2026-01-02T03:04:05+01:00",
    ] {
        assert_eq!(katabatic::events::parse_rfc3339(text), None, "{text}");
    }
}

#[test]
fn removal_runs_when_the_file_rolls_over_to_a_new_day_and_at_no_other_time() {
    const DAY: u64 = 86_400;
    let root = scratch("removal");
    // 2026-01-02T23:59:59Z, then one second later.
    let before = UNIX_EPOCH + Duration::from_secs(1_767_398_399);
    let after = before + Duration::from_secs(1);
    let aged = |path: PathBuf, days: u64| {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, "x").unwrap();
        fs::File::options()
            .write(true)
            .open(&path)
            .unwrap()
            .set_modified(after - Duration::from_secs(days * DAY))
            .unwrap();
        path
    };
    let project = root.join("projects").join("alpha");
    let old_log = aged(project.join("katabatic-child-1-0.log"), 100);
    let young_log = aged(project.join("katabatic-child-2-0.log"), 1);
    let old_events = aged(root.join("events").join("2025-01-01.jsonl"), 100);
    let young_events = aged(root.join("events").join("2025-12-31.jsonl"), 1);
    // The first day's file exists already, as after a same-day restart.
    aged(root.join("events").join("2026-01-02.jsonl"), 0);
    let mut writer = Writer::new(&root, Vec::new()).unwrap().removing(Removal {
        logs: Some(Duration::from_secs(60 * DAY)),
        events: Some(Duration::from_secs(30 * DAY)),
        children: None,
        projects: vec!["alpha".into()],
    });

    writer.write(before, &Event::Stopping).unwrap();
    writer.write(before, &Event::Stopping).unwrap();
    assert!(old_log.exists() && old_events.exists());

    writer.write(after, &Event::Stopping).unwrap();
    assert!(!old_log.exists());
    assert!(!old_events.exists());
    assert!(young_log.exists());
    assert!(young_events.exists());
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn a_writer_that_opens_an_existing_days_file_removes_nothing() {
    let root = scratch("removal-existing");
    let log = root.join("projects/alpha/katabatic-child-1-0.log");
    fs::create_dir_all(log.parent().unwrap()).unwrap();
    fs::write(&log, "x").unwrap();
    fs::File::options()
        .write(true)
        .open(&log)
        .unwrap()
        .set_modified(UNIX_EPOCH)
        .unwrap();
    fs::create_dir_all(root.join("events")).unwrap();
    fs::write(root.join("events/2026-01-02.jsonl"), "x").unwrap();
    let mut writer = Writer::new(&root, Vec::new()).unwrap().removing(Removal {
        logs: Some(Duration::from_secs(86_400)),
        events: None,
        children: None,
        projects: vec!["alpha".into()],
    });

    writer.write(jan_2(), &Event::Stopping).unwrap();

    assert!(log.exists());
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn a_writer_whose_first_write_starts_the_days_file_removes_old_files() {
    let root = scratch("removal-restart");
    let log = root.join("projects/alpha/katabatic-child-1-0.log");
    fs::create_dir_all(log.parent().unwrap()).unwrap();
    fs::write(&log, "x").unwrap();
    fs::File::options()
        .write(true)
        .open(&log)
        .unwrap()
        .set_modified(UNIX_EPOCH)
        .unwrap();
    // The program stopped after the previous day's last event.
    fs::create_dir_all(root.join("events")).unwrap();
    fs::write(root.join("events/2026-01-01.jsonl"), "x").unwrap();
    let mut writer = Writer::new(&root, Vec::new()).unwrap().removing(Removal {
        logs: Some(Duration::from_secs(86_400)),
        events: None,
        children: None,
        projects: vec!["alpha".into()],
    });

    writer.write(jan_2(), &Event::Stopping).unwrap();

    assert!(!log.exists());
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn a_step_back_to_a_day_whose_file_exists_removes_nothing() {
    let root = scratch("removal-back");
    // 2026-01-02T23:59:59Z, then one second later.
    let before = UNIX_EPOCH + Duration::from_secs(1_767_398_399);
    let after = before + Duration::from_secs(1);
    let mut writer = Writer::new(&root, Vec::new()).unwrap().removing(Removal {
        logs: Some(Duration::from_secs(86_400)),
        events: None,
        children: None,
        projects: vec!["alpha".into()],
    });
    writer.write(before, &Event::Stopping).unwrap();
    writer.write(after, &Event::Stopping).unwrap();
    let log = root.join("projects/alpha/katabatic-child-1-0.log");
    fs::create_dir_all(log.parent().unwrap()).unwrap();
    fs::write(&log, "x").unwrap();
    fs::File::options()
        .write(true)
        .open(&log)
        .unwrap()
        .set_modified(UNIX_EPOCH)
        .unwrap();

    writer.write(before, &Event::Stopping).unwrap();

    assert!(log.exists());
    let _ = fs::remove_dir_all(&root);
}

/// A Writer whose events path is a regular file, so no day's file can be made, and an old log
/// that removal would take.
fn writer_with_unmakeable_events_dir(root: &Path) -> (Writer<Vec<u8>>, PathBuf) {
    fs::write(root.join("events"), "x").unwrap();
    let writer = Writer::new(root, Vec::new()).unwrap().removing(Removal {
        logs: Some(Duration::from_secs(86_400)),
        events: None,
        children: None,
        projects: vec!["alpha".into()],
    });
    (writer, root.join("projects/alpha/katabatic-child-1-0.log"))
}

fn write_old_log(log: &Path) {
    fs::create_dir_all(log.parent().unwrap()).unwrap();
    fs::write(log, "x").unwrap();
    fs::File::options()
        .write(true)
        .open(log)
        .unwrap()
        .set_modified(UNIX_EPOCH)
        .unwrap();
}

#[test]
fn a_days_file_that_cannot_be_made_still_removes_old_files() {
    let root = scratch("removal-unmakeable");
    let (mut writer, log) = writer_with_unmakeable_events_dir(&root);
    write_old_log(&log);

    let written = writer.write(jan_2(), &Event::Stopping);

    assert!(written.is_err());
    assert!(!log.exists());
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn a_days_file_that_keeps_failing_removes_once_that_day() {
    let root = scratch("removal-unmakeable-twice");
    let (mut writer, log) = writer_with_unmakeable_events_dir(&root);
    write_old_log(&log);
    assert!(writer.write(jan_2(), &Event::Stopping).is_err());
    assert!(!log.exists());
    write_old_log(&log);

    let written = writer.write(jan_2() + Duration::from_secs(1), &Event::Stopping);

    assert!(written.is_err());
    assert!(log.exists());
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn every_line_carries_a_uuid_v7_id_and_the_file_and_sink_agree() {
    let root = scratch("id");
    let mut sink = Vec::new();
    let mut writer = Writer::new(&root, &mut sink).unwrap();
    writer.write(jan_2(), &Event::Stopping).unwrap();
    writer.write(jan_2(), &Event::Stopping).unwrap();
    drop(writer);

    let file = fs::read_to_string(root.join("events").join("2026-01-02.jsonl")).unwrap();
    assert_eq!(String::from_utf8(sink).unwrap(), file);
    let mut ids = Vec::new();
    for line in file.lines() {
        let value: serde_json::Value = serde_json::from_str(line).unwrap();
        assert_eq!(value["schema"], 1);
        let id = value["id"].as_str().unwrap();
        let bytes = id.as_bytes();
        assert_eq!(bytes.len(), 36, "{id}");
        assert!([8, 13, 18, 23].iter().all(|&i| bytes[i] == b'-'), "{id}");
        assert_eq!(bytes[14], b'7', "{id}");
        assert!(matches!(bytes[19], b'8' | b'9' | b'a' | b'b'), "{id}");
        assert!(
            id.bytes()
                .all(|b| b == b'-' || b.is_ascii_digit() || (b'a'..=b'f').contains(&b)),
            "{id}"
        );
        ids.push(id.to_owned());
    }
    assert_eq!(ids.len(), 2);
    assert_ne!(ids[0], ids[1]);
    assert!(file.starts_with(&format!("{{\"schema\":1,\"id\":\"{}\",\"at\":", ids[0])));
    let _ = fs::remove_dir_all(&root);
}
