//! The Events database holds every event the Writer makes. Tests read `events_v1` only, the
//! published view, never the table underneath it.

use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, UNIX_EPOCH};

use katabatic::events::{Event, Writer};
use rusqlite::{Connection, OpenFlags};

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

impl Stdout {
    fn lines(&self) -> Vec<String> {
        let bytes = self.0.lock().unwrap().clone();
        let text = String::from_utf8(bytes).unwrap();
        text.lines().map(str::to_owned).collect()
    }
}

fn scratch(name: &str) -> PathBuf {
    let root = std::env::temp_dir().join(format!(
        "katabatic-events-database-{name}-{}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(&root).unwrap();
    root
}

fn read_only(root: &Path) -> Connection {
    Connection::open_with_flags(
        root.join("katabatic.db"),
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .unwrap()
}

/// 2026-01-02T03:04:05Z
fn at() -> std::time::SystemTime {
    UNIX_EPOCH + Duration::from_secs(1_767_323_045)
}

fn child_gone() -> Event {
    Event::LeftoverChildGone {
        project: "alpha".into(),
        slot: 2,
        child: 41,
        child_id: None,
        child_log: "/log".into(),
        issue: None,
    }
}

type Row = (
    String,
    String,
    String,
    Option<String>,
    Option<i64>,
    Option<String>,
    Option<i64>,
    String,
);

fn rows(root: &Path) -> Vec<Row> {
    let db = read_only(root);
    let mut statement = db
        .prepare(
            "SELECT id, at, kind, project, slot, child_id, child, event FROM events_v1 ORDER BY id",
        )
        .unwrap();
    statement
        .query_map([], |r| {
            Ok((
                r.get(0)?,
                r.get(1)?,
                r.get(2)?,
                r.get(3)?,
                r.get(4)?,
                r.get(5)?,
                r.get(6)?,
                r.get(7)?,
            ))
        })
        .unwrap()
        .map(Result::unwrap)
        .collect()
}

#[test]
fn each_event_is_one_row_whose_event_is_the_stdout_line() {
    let root = scratch("rows");
    let out = Stdout::default();
    let mut writer = Writer::new(&root, out.clone()).unwrap();
    writer.write_as("a", at(), &child_gone()).unwrap();
    writer.write_as("b", at(), &Event::Stopping).unwrap();

    let lines = out.lines();
    let rows = rows(&root);
    assert_eq!(rows.len(), 2);
    assert_eq!(
        rows[0],
        (
            "a".to_owned(),
            "2026-01-02T03:04:05Z".to_owned(),
            "leftover-child-gone".to_owned(),
            Some("alpha".to_owned()),
            Some(2),
            None,
            Some(41),
            lines[0].clone(),
        )
    );
    assert_eq!(
        rows[1],
        (
            "b".to_owned(),
            "2026-01-02T03:04:05Z".to_owned(),
            "stopping".to_owned(),
            None,
            None,
            None,
            None,
            lines[1].clone(),
        )
    );
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn an_event_written_twice_under_one_id_is_one_row() {
    let root = scratch("twice");
    let mut writer = Writer::new(&root, Stdout::default()).unwrap();
    writer.write_as("same", at(), &child_gone()).unwrap();
    writer.write_as("same", at(), &child_gone()).unwrap();
    drop(writer);

    // A second process writing the same event meets the rows the first left.
    let mut again = Writer::new(&root, Stdout::default()).unwrap();
    again.write_as("same", at(), &child_gone()).unwrap();

    assert_eq!(rows(&root).len(), 1);
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn a_database_at_an_older_version_is_migrated_at_open_and_its_views_answer() {
    let root = scratch("migrate");
    {
        let old = Connection::open(root.join("katabatic.db")).unwrap();
        old.execute_batch("CREATE VIEW events_v1 AS SELECT 1 AS id")
            .unwrap();
        assert_eq!(
            old.query_row("PRAGMA user_version", [], |r| r.get::<_, i64>(0))
                .unwrap(),
            0
        );
    }
    let out = Stdout::default();
    let mut writer = Writer::new(&root, out.clone()).unwrap();
    writer.write_as("a", at(), &child_gone()).unwrap();

    let rows = rows(&root);
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].2, "leftover-child-gone");
    assert_eq!(rows[0].7, out.lines()[0]);
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn a_version_1_database_keeps_its_events_and_gains_children_v1() {
    let root = scratch("migrate-v1");
    {
        // The `events` table exactly as version 1 defined it, with one event already in it.
        let old = Connection::open(root.join("katabatic.db")).unwrap();
        old.execute_batch(
            "CREATE TABLE events (
                id TEXT NOT NULL PRIMARY KEY,
                at TEXT NOT NULL,
                kind TEXT NOT NULL,
                project TEXT,
                slot INTEGER,
                child_id TEXT,
                child INTEGER,
                event TEXT NOT NULL
            );
            INSERT INTO events (id, at, kind, event)
                VALUES ('old', '2025-12-31T00:00:00Z', 'stopping', '{\"event\":\"stopping\"}');
            PRAGMA user_version = 1;",
        )
        .unwrap();
    }
    let mut writer = Writer::new(&root, Stdout::default()).unwrap();
    writer
        .write_as("e1", at(), &started(Some("child-a")))
        .unwrap();

    let ids: Vec<String> = rows(&root).into_iter().map(|row| row.0).collect();
    assert_eq!(ids, ["e1", "old"]);
    assert_eq!(child::<String>(&root, "child-a", "state"), "running");
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn the_database_is_in_wal_mode_with_incremental_auto_vacuum() {
    let root = scratch("modes");
    let mut writer = Writer::new(&root, Stdout::default()).unwrap();
    writer.write_as("a", at(), &Event::Stopping).unwrap();

    let db = read_only(&root);
    let journal: String = db
        .query_row("PRAGMA journal_mode", [], |r| r.get(0))
        .unwrap();
    let vacuum: i64 = db
        .query_row("PRAGMA auto_vacuum", [], |r| r.get(0))
        .unwrap();
    assert_eq!(journal, "wal");
    assert_eq!(vacuum, 2);
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn a_database_that_cannot_be_opened_still_leaves_the_line_on_stdout() {
    let root = scratch("unopenable");
    fs::create_dir(root.join("katabatic.db")).unwrap();
    let out = Stdout::default();
    let mut writer = Writer::new(&root, out.clone()).unwrap();

    let error = writer.write_as("a", at(), &Event::Stopping).unwrap_err();
    assert!(matches!(
        error,
        katabatic::events::WriteError::Output {
            database: Some(_),
            file: None,
            stdout: None
        }
    ));
    assert_eq!(out.lines().len(), 1);
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn a_new_writer_issues_identities_after_the_greatest_one_in_the_database() {
    let root = scratch("seeded");
    let future = UNIX_EPOCH + Duration::from_secs(4_000_000_000);
    {
        let mut first = Writer::new(&root, Stdout::default()).unwrap();
        first.write(future, &Event::Stopping).unwrap();
    }
    // A Handoff's exec starts a new Writer with a clock behind the one the last Writer used.
    let out = Stdout::default();
    let mut second = Writer::new(&root, out.clone()).unwrap();
    second.write(at(), &Event::Stopping).unwrap();

    let ids: Vec<String> = rows(&root).into_iter().map(|row| row.0).collect();
    assert_eq!(ids.len(), 2);
    let issued: serde_json::Value = serde_json::from_str(&out.lines()[0]).unwrap();
    assert_eq!(issued["id"], ids[1]);
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn a_writer_that_cannot_read_the_database_issues_identities_from_the_clock() {
    let root = scratch("unreadable");
    fs::create_dir(root.join("katabatic.db")).unwrap();
    let out = Stdout::default();
    let mut writer = Writer::new(&root, out.clone()).unwrap();

    // The database refuses the row; the identity is still made and the other targets get it.
    let _ = writer.write(at(), &Event::Stopping);

    let line: serde_json::Value = serde_json::from_str(&out.lines()[0]).unwrap();
    let id = line["id"].as_str().unwrap();
    let millis = at().duration_since(UNIX_EPOCH).unwrap().as_millis();
    assert_eq!(id[..8], format!("{millis:012x}")[..8]);
    assert_eq!(id[9..13], format!("{millis:012x}")[8..]);
    assert_eq!(&id[14..15], "7");
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn a_caller_id_that_sorts_above_every_identity_does_not_hide_the_seed() {
    let root = scratch("seeded-past-caller-id");
    let future = UNIX_EPOCH + Duration::from_secs(4_000_000_000);
    let future_id = {
        let out = Stdout::default();
        let mut first = Writer::new(&root, out.clone()).unwrap();
        first.write(future, &Event::Stopping).unwrap();
        // 's' sorts above every hex digit, so this row is the table's max(id).
        first.write_as("same", at(), &Event::Stopping).unwrap();
        let line: serde_json::Value = serde_json::from_str(&out.lines()[0]).unwrap();
        line["id"].as_str().unwrap().to_owned()
    };
    let out = Stdout::default();
    let mut second = Writer::new(&root, out.clone()).unwrap();
    second.write(at(), &Event::Stopping).unwrap();

    let line: serde_json::Value = serde_json::from_str(&out.lines()[0]).unwrap();
    assert!(line["id"].as_str().unwrap() > future_id.as_str());
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn a_writer_whose_seed_read_fails_after_the_open_still_writes_with_a_clock_identity() {
    let root = scratch("seed-read-fails");
    {
        let mut first = Writer::new(&root, Stdout::default()).unwrap();
        first.write_as("a", at(), &Event::Stopping).unwrap();
        let db = Connection::open(root.join("katabatic.db")).unwrap();
        // A BLOB id of the right shape passes the seed's filter, but `max(id)` then comes back
        // as a BLOB, which cannot be read as the text the seed wants.
        db.execute(
            "INSERT INTO events (id, at, kind, event)
             VALUES (CAST('ffffffff-ffff-7fff-8fff-ffffffffffff' AS BLOB), '', '', '')",
            [],
        )
        .unwrap();
    }
    let out = Stdout::default();
    let mut writer = Writer::new(&root, out.clone()).unwrap();

    // The database opened, so the row must land even though the seed could not be read.
    writer.write(at(), &Event::Stopping).unwrap();

    let line: serde_json::Value = serde_json::from_str(&out.lines()[0]).unwrap();
    let id = line["id"].as_str().unwrap();
    let millis = at().duration_since(UNIX_EPOCH).unwrap().as_millis();
    assert_eq!(id[..8], format!("{millis:012x}")[..8]);
    assert_eq!(id[9..13], format!("{millis:012x}")[8..]);
    assert_eq!(&id[14..15], "7");
    let stored: i64 = read_only(&root)
        .query_row("SELECT count(*) FROM events_v1 WHERE id = ?1", [id], |r| {
            r.get(0)
        })
        .unwrap();
    assert_eq!(stored, 1);
    let _ = fs::remove_dir_all(&root);
}

fn started(child_id: Option<&str>) -> Event {
    Event::ChildStarted {
        project: "alpha".into(),
        slot: 2,
        child: 7,
        child_id: child_id.map(str::to_owned),
        kind: "work".into(),
        child_log: "/log/7".into(),
        pin: "abc123".into(),
        spindrift_version: "1.2.3".into(),
        configuration_revision: Some("rev9".into()),
    }
}

/// One column of one Child's `children_v1` row, read the way a reader would.
fn child<T: rusqlite::types::FromSql>(root: &Path, id: &str, column: &str) -> T {
    read_only(root)
        .query_row(
            &format!("SELECT {column} FROM children_v1 WHERE id = ?1"),
            [id],
            |r| r.get(0),
        )
        .unwrap()
}

fn after(seconds: u64) -> std::time::SystemTime {
    at() + Duration::from_secs(seconds)
}

#[test]
fn a_started_child_is_one_running_row() {
    let root = scratch("child-started");
    let mut writer = Writer::new(&root, Stdout::default()).unwrap();
    writer
        .write_as("e1", at(), &started(Some("child-a")))
        .unwrap();

    let text = |column| child::<Option<String>>(&root, "child-a", column);
    assert_eq!(child::<i64>(&root, "child-a", "number"), 7);
    assert_eq!(child::<i64>(&root, "child-a", "slot"), 2);
    assert_eq!(text("project").as_deref(), Some("alpha"));
    assert_eq!(text("kind").as_deref(), Some("work"));
    assert_eq!(text("pin").as_deref(), Some("abc123"));
    assert_eq!(text("spindrift_version").as_deref(), Some("1.2.3"));
    assert_eq!(text("configuration_revision").as_deref(), Some("rev9"));
    assert_eq!(text("child_log").as_deref(), Some("/log/7"));
    assert_eq!(text("state").as_deref(), Some("running"));
    assert_eq!(text("started_at").as_deref(), Some("2026-01-02T03:04:05Z"));
    assert_eq!(text("pass_logs").as_deref(), Some("[]"));
    assert_eq!(child::<Option<i64>>(&root, "child-a", "seconds"), None);
    assert_eq!(child::<i64>(&root, "child-a", "limit_waits"), 0);
    assert_eq!(child::<i64>(&root, "child-a", "adopted"), 0);
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn a_claimed_child_records_its_issue_record_and_when() {
    let root = scratch("child-claimed");
    let mut writer = Writer::new(&root, Stdout::default()).unwrap();
    writer
        .write_as("e1", at(), &started(Some("child-a")))
        .unwrap();
    writer
        .write_as(
            "e2",
            after(3),
            &Event::ChildClaimed {
                project: "alpha".into(),
                slot: 2,
                child: 7,
                child_id: Some("child-a".into()),
                issue: "#12".into(),
                record_id: Some("rec-1".into()),
            },
        )
        .unwrap();

    let text = |column| child::<Option<String>>(&root, "child-a", column);
    assert_eq!(text("issue").as_deref(), Some("#12"));
    assert_eq!(text("record_id").as_deref(), Some("rec-1"));
    assert_eq!(text("claimed_at").as_deref(), Some("2026-01-02T03:04:08Z"));
    assert_eq!(text("state").as_deref(), Some("running"));
    assert_eq!(text("started_at").as_deref(), Some("2026-01-02T03:04:05Z"));
    let _ = fs::remove_dir_all(&root);
}

fn ended(child_id: Option<&str>) -> Event {
    Event::ChildEnded {
        project: "alpha".into(),
        slot: 2,
        child: 7,
        child_id: child_id.map(str::to_owned),
        issue: Some("#12".into()),
        exit: "exited".into(),
        code: Some(0),
        signal: None,
        reason: Some("done".into()),
        time_limit_seconds: Some(600),
        outcome: Some("landed".into()),
        recover: Some("released".into()),
        note: Some("a note".into()),
        why: Some("because".into()),
        settle_reason: None,
        pr_url: Some("https://example.test/pr/1".into()),
        child_log: "/log/7".into(),
        pass_logs: vec!["/log/7.1".into()],
        stopped_on_request: true,
    }
}

#[test]
fn an_ended_child_records_how_it_ended_and_how_long_it_ran() {
    let root = scratch("child-ended");
    let mut writer = Writer::new(&root, Stdout::default()).unwrap();
    writer
        .write_as("e1", at(), &started(Some("child-a")))
        .unwrap();
    writer
        .write_as("e2", after(90), &ended(Some("child-a")))
        .unwrap();

    let text = |column| child::<Option<String>>(&root, "child-a", column);
    assert_eq!(text("state").as_deref(), Some("ended"));
    assert_eq!(text("ended_by").as_deref(), Some("katabatic"));
    assert_eq!(text("ended_at").as_deref(), Some("2026-01-02T03:05:35Z"));
    assert_eq!(child::<Option<i64>>(&root, "child-a", "seconds"), Some(90));
    assert_eq!(text("issue").as_deref(), Some("#12"));
    assert_eq!(text("exit").as_deref(), Some("exited"));
    assert_eq!(child::<Option<i64>>(&root, "child-a", "code"), Some(0));
    assert_eq!(child::<Option<i64>>(&root, "child-a", "signal"), None);
    assert_eq!(text("reason").as_deref(), Some("done"));
    assert_eq!(
        child::<Option<i64>>(&root, "child-a", "time_limit_seconds"),
        Some(600)
    );
    assert_eq!(
        child::<Option<i64>>(&root, "child-a", "stopped_on_request"),
        Some(1)
    );
    assert_eq!(text("outcome").as_deref(), Some("landed"));
    assert_eq!(text("recover").as_deref(), Some("released"));
    assert_eq!(text("note").as_deref(), Some("a note"));
    assert_eq!(text("why").as_deref(), Some("because"));
    assert_eq!(text("pr_url").as_deref(), Some("https://example.test/pr/1"));
    assert_eq!(text("child_log").as_deref(), Some("/log/7"));
    // Box-started events own the pass logs; the ended event's copy is not appended.
    assert_eq!(text("pass_logs").as_deref(), Some("[]"));
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn an_ended_child_with_no_start_is_a_row_from_the_ended_fields_alone() {
    let root = scratch("child-ended-alone");
    let mut writer = Writer::new(&root, Stdout::default()).unwrap();
    writer
        .write_as("e1", after(90), &ended(Some("child-b")))
        .unwrap();

    let text = |column| child::<Option<String>>(&root, "child-b", column);
    assert_eq!(text("state").as_deref(), Some("ended"));
    assert_eq!(text("kind"), None);
    assert_eq!(text("started_at"), None);
    assert_eq!(child::<Option<i64>>(&root, "child-b", "seconds"), None);
    assert_eq!(text("project").as_deref(), Some("alpha"));
    assert_eq!(child::<i64>(&root, "child-b", "number"), 7);
    assert_eq!(text("child_log").as_deref(), Some("/log/7"));
    assert_eq!(text("exit").as_deref(), Some("exited"));
    let _ = fs::remove_dir_all(&root);
}
