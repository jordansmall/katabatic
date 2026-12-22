use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use katabatic::events::{Event, Writer};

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

/// 2026-01-02T03:04:05Z
fn jan_2() -> SystemTime {
    UNIX_EPOCH + Duration::from_secs(1_767_323_045)
}

#[test]
fn an_event_is_one_line_in_the_days_file_and_on_the_sink() {
    let root = scratch("one");
    let mut sink = Vec::new();
    let mut writer = Writer::new(&root, &mut sink).unwrap();
    writer.write(jan_2(), &Event::Stopping).unwrap();
    drop(writer);

    let line = "{\"schema\":1,\"at\":\"2026-01-02T03:04:05Z\",\"event\":\"stopping\"}\n";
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
    writer.write(before, &Event::Stopping).unwrap();
    writer
        .write(before + Duration::from_secs(1), &Event::Stopping)
        .unwrap();
    drop(writer);

    let read = |name: &str| fs::read_to_string(root.join("events").join(name)).unwrap();
    assert_eq!(
        read("2026-01-02.jsonl"),
        "{\"schema\":1,\"at\":\"2026-01-02T23:59:59Z\",\"event\":\"stopping\"}\n"
    );
    assert_eq!(
        read("2026-01-03.jsonl"),
        "{\"schema\":1,\"at\":\"2026-01-03T00:00:00Z\",\"event\":\"stopping\"}\n"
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
