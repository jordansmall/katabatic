use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use katabatic::events::{ClaimedIssue, Event, HeldCause, HoldEndedCause, Writer};
use katabatic::removal::Removal;
use katabatic::requests;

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
fn an_event_is_one_line_on_the_sink_and_no_file_is_written_under_events() {
    let root = scratch("one");
    let mut sink = Vec::new();
    let mut writer = Writer::new(&root, &mut sink).unwrap();
    writer.write_as(AN_ID, jan_2(), &Event::Stopping).unwrap();
    drop(writer);

    let line = format!(
        "{{\"schema\":1,\"id\":\"{AN_ID}\",\"at\":\"2026-01-02T03:04:05Z\",\"event\":\"stopping\"}}\n"
    );
    assert_eq!(String::from_utf8(sink).unwrap(), line);
    assert!(!root.join("events").exists());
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

const DAY: u64 = 86_400;

/// Records an event as of `at` in `root`'s database, as an earlier run of the program would have.
fn seed(root: &Path, at: SystemTime) {
    Writer::new(root, Vec::new())
        .unwrap()
        .write(at, &Event::Stopping)
        .unwrap();
}

fn removing_logs(root: &Path) -> Writer<Vec<u8>> {
    Writer::new(root, Vec::new()).unwrap().removing(Removal {
        logs: Some(Duration::from_secs(DAY)),
        events: None,
        children: None,
        projects: vec!["alpha".into()],
    })
}

/// Makes an old log that removal would take, where one may already have been.
fn write_old_log(root: &Path) -> PathBuf {
    let log = root.join("projects/alpha/katabatic-child-1-0.log");
    fs::create_dir_all(log.parent().unwrap()).unwrap();
    fs::write(&log, "x").unwrap();
    fs::File::options()
        .write(true)
        .open(&log)
        .unwrap()
        .set_modified(UNIX_EPOCH)
        .unwrap();
    log
}

#[test]
fn removal_runs_on_a_day_turnover_and_at_no_other_time() {
    let root = scratch("removal");
    // 2026-01-02T23:59:59Z, then one second later.
    let before = UNIX_EPOCH + Duration::from_secs(1_767_398_399);
    let after = before + Duration::from_secs(1);
    seed(&root, before);
    let old = write_old_log(&root);
    let young = root.join("projects/alpha/katabatic-child-2-0.log");
    fs::write(&young, "x").unwrap();
    let mut writer = removing_logs(&root);

    writer.write(before, &Event::Stopping).unwrap();
    writer.write(before, &Event::Stopping).unwrap();
    assert!(old.exists());

    writer.write(after, &Event::Stopping).unwrap();
    assert!(!old.exists());
    assert!(young.exists());

    let old = write_old_log(&root);
    writer.write(after, &Event::Stopping).unwrap();
    assert!(old.exists());
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn a_writer_restarted_on_the_day_of_the_databases_latest_event_removes_nothing() {
    let root = scratch("removal-same-day");
    seed(&root, jan_2());
    let log = write_old_log(&root);
    let mut writer = removing_logs(&root);

    writer.write(jan_2(), &Event::Stopping).unwrap();

    assert!(log.exists());
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn a_writer_whose_first_write_is_a_day_after_the_databases_latest_removes_old_files() {
    let root = scratch("removal-restart");
    // The program stopped after the previous day's last event.
    seed(&root, jan_2() - Duration::from_secs(DAY));
    let log = write_old_log(&root);
    let mut writer = removing_logs(&root);

    writer.write(jan_2(), &Event::Stopping).unwrap();

    assert!(!log.exists());
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn a_writer_on_an_empty_database_removes_old_files_on_its_first_write() {
    let root = scratch("removal-fresh");
    let log = write_old_log(&root);
    let mut writer = removing_logs(&root);

    writer.write(jan_2(), &Event::Stopping).unwrap();

    assert!(!log.exists());
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn a_step_back_to_an_earlier_day_removes_nothing() {
    let root = scratch("removal-back");
    seed(&root, jan_2());
    let log = write_old_log(&root);
    let mut writer = removing_logs(&root);

    writer
        .write(jan_2() - Duration::from_secs(DAY), &Event::Stopping)
        .unwrap();

    assert!(log.exists());
    let _ = fs::remove_dir_all(&root);
}

/// A database that cannot be opened, as a directory where the file goes.
fn unopenable_database(root: &Path) {
    fs::create_dir(root.join(katabatic::events_database::FILE_NAME)).unwrap();
}

#[test]
fn a_database_that_cannot_be_opened_still_removes_old_files() {
    let root = scratch("removal-unopenable");
    unopenable_database(&root);
    let log = write_old_log(&root);
    let mut writer = removing_logs(&root);

    let written = writer.write(jan_2(), &Event::Stopping);

    assert!(written.is_err());
    assert!(!log.exists());
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn a_database_that_keeps_failing_removes_once_a_date() {
    let root = scratch("removal-unopenable-twice");
    unopenable_database(&root);
    let mut writer = removing_logs(&root);
    let log = write_old_log(&root);
    assert!(writer.write(jan_2(), &Event::Stopping).is_err());
    assert!(!log.exists());
    write_old_log(&root);

    let same_day = writer.write(jan_2() + Duration::from_secs(1), &Event::Stopping);
    assert!(same_day.is_err());
    assert!(log.exists());

    let next_day = writer.write(jan_2() + Duration::from_secs(DAY), &Event::Stopping);
    assert!(next_day.is_err());
    assert!(!log.exists());
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn every_line_carries_a_uuid_v7_id_and_the_sink_has_each() {
    let root = scratch("id");
    let mut sink = Vec::new();
    let mut writer = Writer::new(&root, &mut sink).unwrap();
    writer.write(jan_2(), &Event::Stopping).unwrap();
    writer.write(jan_2(), &Event::Stopping).unwrap();
    drop(writer);

    let text = String::from_utf8(sink).unwrap();
    let mut ids = Vec::new();
    for line in text.lines() {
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
    assert!(text.starts_with(&format!("{{\"schema\":1,\"id\":\"{}\",\"at\":", ids[0])));
    let _ = fs::remove_dir_all(&root);
}

/// Events the scheduling core hands over whole, so the line each writes is fixed here, byte for
/// byte, as the stored and the printed line.
fn core_published_events() -> Vec<(Event, &'static str)> {
    vec![
        (
            Event::BackingOff {
                project: "demo".into(),
            },
            r#"{"schema":1,"id":"01927f3e-8a5c-7b2d-9e41-5c6d7e8f9a0b","at":"2026-01-02T03:04:05Z","event":"backing-off","project":"demo"}"#,
        ),
        (
            Event::BackingOffEnded {
                project: "demo".into(),
            },
            r#"{"schema":1,"id":"01927f3e-8a5c-7b2d-9e41-5c6d7e8f9a0b","at":"2026-01-02T03:04:05Z","event":"backing-off-ended","project":"demo"}"#,
        ),
        (
            Event::PoolResized { from: 2, to: 4 },
            r#"{"schema":1,"id":"01927f3e-8a5c-7b2d-9e41-5c6d7e8f9a0b","at":"2026-01-02T03:04:05Z","event":"pool-resized","from":2,"to":4}"#,
        ),
        (
            Event::RecoverOutcome {
                project: "demo".into(),
                issue: "7".into(),
                outcome: "landed".into(),
            },
            r#"{"schema":1,"id":"01927f3e-8a5c-7b2d-9e41-5c6d7e8f9a0b","at":"2026-01-02T03:04:05Z","event":"recover-outcome","project":"demo","issue":"7","outcome":"landed"}"#,
        ),
        (
            Event::ModelAccountLimited {
                acct: Some("work".into()),
            },
            r#"{"schema":1,"id":"01927f3e-8a5c-7b2d-9e41-5c6d7e8f9a0b","at":"2026-01-02T03:04:05Z","event":"model-account-limited","account":"work"}"#,
        ),
        (
            Event::ModelAccountReleased { acct: None },
            r#"{"schema":1,"id":"01927f3e-8a5c-7b2d-9e41-5c6d7e8f9a0b","at":"2026-01-02T03:04:05Z","event":"model-account-released"}"#,
        ),
        (
            Event::ProjectAsleep {
                project: "demo".into(),
            },
            r#"{"schema":1,"id":"01927f3e-8a5c-7b2d-9e41-5c6d7e8f9a0b","at":"2026-01-02T03:04:05Z","event":"project-asleep","project":"demo"}"#,
        ),
        (
            Event::ProjectAwake {
                project: "demo".into(),
            },
            r#"{"schema":1,"id":"01927f3e-8a5c-7b2d-9e41-5c6d7e8f9a0b","at":"2026-01-02T03:04:05Z","event":"project-awake","project":"demo"}"#,
        ),
        (
            Event::RequestAccepted {
                request: "r1".into(),
                kind: requests::Kind::CheckNow.into(),
                target: "demo".into(),
                origin: requests::Origin::Cli {
                    user: "alice".into(),
                }
                .into(),
            },
            r#"{"schema":1,"id":"01927f3e-8a5c-7b2d-9e41-5c6d7e8f9a0b","at":"2026-01-02T03:04:05Z","event":"request-accepted","request":"r1","kind":"check-now","target":"demo","origin":{"via":"cli","user":"alice"}}"#,
        ),
        (
            Event::RequestRefused {
                request: "r1".into(),
                kind: Some(requests::Kind::CheckNow.into()),
                target: Some("demo".into()),
                origin: Some(requests::Origin::Dashboard.into()),
                reason: requests::Refusal::NotBackingOff.into(),
            },
            r#"{"schema":1,"id":"01927f3e-8a5c-7b2d-9e41-5c6d7e8f9a0b","at":"2026-01-02T03:04:05Z","event":"request-refused","request":"r1","kind":"check-now","target":"demo","origin":{"via":"dashboard"},"reason":"not-backing-off"}"#,
        ),
        (
            Event::TrialBroughtForward {
                project: "demo".into(),
                request: "r1".into(),
            },
            r#"{"schema":1,"id":"01927f3e-8a5c-7b2d-9e41-5c6d7e8f9a0b","at":"2026-01-02T03:04:05Z","event":"trial-brought-forward","project":"demo","request":"r1"}"#,
        ),
        (
            Event::Held {
                project: "demo".into(),
                cause: HeldCause::ForeignClaim {
                    issues: vec![ClaimedIssue {
                        kind: "work".into(),
                        issue: "8".into(),
                    }],
                    history: "not-katabatic".into(),
                    stamped_at: Some("2023-11-14T22:13:20Z".into()),
                }
                .into(),
            },
            r#"{"schema":1,"id":"01927f3e-8a5c-7b2d-9e41-5c6d7e8f9a0b","at":"2026-01-02T03:04:05Z","event":"held","project":"demo","cause":"foreign-claim","issues":[{"kind":"work","issue":"8"}],"history":"not-katabatic","stampedAt":"2023-11-14T22:13:20Z"}"#,
        ),
        (
            Event::ForeignClaimsChanged {
                project: "demo".into(),
                issues: vec![ClaimedIssue {
                    kind: "research".into(),
                    issue: "7".into(),
                }],
            },
            r#"{"schema":1,"id":"01927f3e-8a5c-7b2d-9e41-5c6d7e8f9a0b","at":"2026-01-02T03:04:05Z","event":"foreign-claims-changed","project":"demo","issues":[{"kind":"research","issue":"7"}]}"#,
        ),
        (
            Event::HoldEnded {
                project: "demo".into(),
                cause: HoldEndedCause::ForeignClaim {
                    issues: vec![ClaimedIssue {
                        kind: "work".into(),
                        issue: "8".into(),
                    }],
                }
                .into(),
            },
            r#"{"schema":1,"id":"01927f3e-8a5c-7b2d-9e41-5c6d7e8f9a0b","at":"2026-01-02T03:04:05Z","event":"hold-ended","project":"demo","cause":"foreign-claim","issues":[{"kind":"work","issue":"8"}]}"#,
        ),
        (
            Event::BoxBuilt {
                project: "demo".into(),
                result: "timed-out".into(),
                output: "demo-build.log".into(),
                seconds: 7,
            },
            r#"{"schema":1,"id":"01927f3e-8a5c-7b2d-9e41-5c6d7e8f9a0b","at":"2026-01-02T03:04:05Z","event":"box-built","project":"demo","result":"timed-out","output":"demo-build.log","seconds":7}"#,
        ),
        (
            Event::Held {
                project: "demo".into(),
                cause: HeldCause::Box.into(),
            },
            r#"{"schema":1,"id":"01927f3e-8a5c-7b2d-9e41-5c6d7e8f9a0b","at":"2026-01-02T03:04:05Z","event":"held","project":"demo","cause":"box"}"#,
        ),
        (
            Event::HoldEnded {
                project: "demo".into(),
                cause: HoldEndedCause::Box {
                    output: "demo-build.log".into(),
                }
                .into(),
            },
            r#"{"schema":1,"id":"01927f3e-8a5c-7b2d-9e41-5c6d7e8f9a0b","at":"2026-01-02T03:04:05Z","event":"hold-ended","project":"demo","cause":"box","output":"demo-build.log"}"#,
        ),
        (
            Event::Held {
                project: "demo".into(),
                cause: HeldCause::Runtime {
                    reason: r"no docker\n\u{1b}[31m".into(),
                }
                .into(),
            },
            r#"{"schema":1,"id":"01927f3e-8a5c-7b2d-9e41-5c6d7e8f9a0b","at":"2026-01-02T03:04:05Z","event":"held","project":"demo","cause":"runtime","reason":"no docker\\n\\u{1b}[31m"}"#,
        ),
        (
            Event::HoldEnded {
                project: "demo".into(),
                cause: HoldEndedCause::Runtime {
                    reason: "no docker".into(),
                }
                .into(),
            },
            r#"{"schema":1,"id":"01927f3e-8a5c-7b2d-9e41-5c6d7e8f9a0b","at":"2026-01-02T03:04:05Z","event":"hold-ended","project":"demo","cause":"runtime","reason":"no docker"}"#,
        ),
        (
            Event::ProbeFailed {
                project: "demo".into(),
                cause: "timed-out".into(),
                code: None,
                signal: None,
                class: None,
                message: None,
                time_limit_seconds: Some(90),
                output: None,
            },
            r#"{"schema":1,"id":"01927f3e-8a5c-7b2d-9e41-5c6d7e8f9a0b","at":"2026-01-02T03:04:05Z","event":"probe-failed","project":"demo","cause":"timed-out","timeLimitSeconds":90}"#,
        ),
        (
            Event::ProbeFailed {
                project: "demo".into(),
                cause: "undecodable".into(),
                code: None,
                signal: None,
                class: None,
                message: None,
                time_limit_seconds: None,
                output: None,
            },
            r#"{"schema":1,"id":"01927f3e-8a5c-7b2d-9e41-5c6d7e8f9a0b","at":"2026-01-02T03:04:05Z","event":"probe-failed","project":"demo","cause":"undecodable"}"#,
        ),
        (
            Event::ProbeFailed {
                project: "demo".into(),
                cause: "exited".into(),
                code: None,
                signal: Some(9),
                class: None,
                message: None,
                time_limit_seconds: None,
                output: Some("/state/demo/probe.log".into()),
            },
            r#"{"schema":1,"id":"01927f3e-8a5c-7b2d-9e41-5c6d7e8f9a0b","at":"2026-01-02T03:04:05Z","event":"probe-failed","project":"demo","cause":"exited","signal":9,"output":"/state/demo/probe.log"}"#,
        ),
        (
            Event::ProbeRateLimited {
                project: "demo".into(),
                reset: None,
                output: "/state/demo/probe.log".into(),
            },
            r#"{"schema":1,"id":"01927f3e-8a5c-7b2d-9e41-5c6d7e8f9a0b","at":"2026-01-02T03:04:05Z","event":"probe-rate-limited","project":"demo","output":"/state/demo/probe.log"}"#,
        ),
        (
            Event::ProbeRateLimited {
                project: "demo".into(),
                reset: Some("2026-06-21T10:00:00Z".into()),
                output: "/state/demo/probe.log".into(),
            },
            r#"{"schema":1,"id":"01927f3e-8a5c-7b2d-9e41-5c6d7e8f9a0b","at":"2026-01-02T03:04:05Z","event":"probe-rate-limited","project":"demo","reset":"2026-06-21T10:00:00Z","output":"/state/demo/probe.log"}"#,
        ),
        (
            Event::ProbeRecovered {
                project: "demo".into(),
            },
            r#"{"schema":1,"id":"01927f3e-8a5c-7b2d-9e41-5c6d7e8f9a0b","at":"2026-01-02T03:04:05Z","event":"probe-recovered","project":"demo"}"#,
        ),
        (
            Event::SweepFailed {
                project: "demo".into(),
                output: Some("/state/demo/katabatic-late-merge-sweep-1-0.log".into()),
            },
            r#"{"schema":1,"id":"01927f3e-8a5c-7b2d-9e41-5c6d7e8f9a0b","at":"2026-01-02T03:04:05Z","event":"sweep-failed","project":"demo","output":"/state/demo/katabatic-late-merge-sweep-1-0.log"}"#,
        ),
        (
            Event::SweepFailed {
                project: "demo".into(),
                output: None,
            },
            r#"{"schema":1,"id":"01927f3e-8a5c-7b2d-9e41-5c6d7e8f9a0b","at":"2026-01-02T03:04:05Z","event":"sweep-failed","project":"demo"}"#,
        ),
        (
            Event::SweepRecovered {
                project: "demo".into(),
            },
            r#"{"schema":1,"id":"01927f3e-8a5c-7b2d-9e41-5c6d7e8f9a0b","at":"2026-01-02T03:04:05Z","event":"sweep-recovered","project":"demo"}"#,
        ),
    ]
}

#[test]
fn each_event_the_core_publishes_prints_and_stores_the_same_line_byte_for_byte() {
    for (event, golden) in core_published_events() {
        let root = scratch("golden");
        let mut sink = Vec::new();
        let mut writer = Writer::new(&root, &mut sink).unwrap();
        writer.write_as(AN_ID, jan_2(), &event).unwrap();
        drop(writer);

        let printed = String::from_utf8(sink).unwrap();
        assert_eq!(printed, format!("{golden}\n"));

        let stored: String = rusqlite::Connection::open_with_flags(
            root.join("katabatic.db"),
            rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
        )
        .unwrap()
        .query_row("SELECT event FROM events_v1 WHERE id = ?1", [AN_ID], |r| {
            r.get(0)
        })
        .unwrap();
        assert_eq!(format!("{stored}\n"), printed);
        let _ = fs::remove_dir_all(&root);
    }
}
