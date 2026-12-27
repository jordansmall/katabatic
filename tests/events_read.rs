//! An event line reads back into the library's `Event`, and a line that will not read is
//! reported with the line as written.

use std::io::{self, Write};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, UNIX_EPOCH};

use katabatic::events::{
    CredentialFile, Event, HeldCause, HoldEndedCause, NotRead, Recorded, Writer, read,
};

#[derive(Clone, Default)]
struct Stdout(Arc<Mutex<Vec<u8>>>);

impl Write for Stdout {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(bytes);
        Ok(bytes.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

fn child_started() -> Event {
    Event::ChildStarted {
        project: "alpha".into(),
        slot: 2,
        child: 41,
        child_id: Some("c-1".into()),
        kind: "work".into(),
        child_log: "/log".into(),
        pin: "abc".into(),
        spindrift_version: "1.2.3".into(),
        configuration_revision: None,
        model_account: Some("acct".into()),
    }
}

fn written(event: &Event) -> String {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    let root = std::env::temp_dir().join(format!(
        "katabatic-events-read-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    let out = Stdout::default();
    let mut writer = Writer::new(&root, out.clone()).unwrap();
    writer
        .write_as("a", UNIX_EPOCH + Duration::from_secs(1_767_323_045), event)
        .unwrap();
    let bytes = out.0.lock().unwrap().clone();
    String::from_utf8(bytes).unwrap().trim_end().to_owned()
}

#[test]
fn a_written_line_reads_back_as_the_same_event() {
    let line = written(&child_started());
    assert_eq!(
        read(&line),
        Ok(Recorded {
            id: "a".into(),
            at: UNIX_EPOCH + Duration::from_secs(1_767_323_045),
            event: child_started(),
        })
    );
}

#[test]
fn a_kind_this_build_does_not_know_is_reported_with_its_line() {
    let line = written(&child_started()).replace("\"child-started\"", "\"something-new\"");
    assert_eq!(
        read(&line),
        Err(NotRead::UnknownKind {
            kind: "something-new".into(),
            line,
        })
    );
}

#[test]
fn a_line_that_is_not_an_event_is_reported_with_its_line() {
    for line in ["not json", "{\"schema\":1}", "[]", ""] {
        assert_eq!(read(line), Err(NotRead::Unreadable { line: line.into() }));
    }
}

#[test]
fn a_line_of_another_schema_is_unreadable() {
    let line = written(&child_started()).replace("\"schema\":1", "\"schema\":2");
    assert_eq!(read(&line), Err(NotRead::Unreadable { line }));
}

#[test]
fn a_bad_time_or_unreadable_fields_are_unreadable_not_unknown() {
    let good = written(&child_started());
    for line in [
        good.replace("2026-01-02T03:04:05Z", "yesterday"),
        good.replace("\"slot\":2", "\"slot\":\"two\""),
        good.replace("\"project\":\"alpha\",", ""),
    ] {
        assert_eq!(read(&line), Err(NotRead::Unreadable { line }));
    }
}

#[test]
fn events_with_a_flattened_cause_read_back() {
    for event in [
        Event::Held {
            project: "alpha".into(),
            cause: HeldCause::Credentials {
                need: vec![vec!["A".into(), "B".into()]],
                files: vec![CredentialFile {
                    path: "/p".into(),
                    problem: "malformed".into(),
                    line: Some(3),
                }],
            },
        },
        Event::Held {
            project: "alpha".into(),
            cause: HeldCause::Box,
        },
        Event::HoldEnded {
            project: "alpha".into(),
            cause: HoldEndedCause::Box {
                output: "/o".into(),
            },
        },
        Event::Stopping,
    ] {
        let line = written(&event);
        assert_eq!(read(&line).map(|r| r.event), Ok(event), "{line}");
    }
}
