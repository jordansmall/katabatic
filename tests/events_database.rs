//! The Events database holds every event the Writer makes. Tests read `events_v1` only, the
//! published view, never the table underneath it.

use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, UNIX_EPOCH};

use katabatic::events::{Event, Writer};
use katabatic::removal::Removal;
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
        source: None,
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
    started_on(child_id, None)
}

fn started_on(child_id: Option<&str>, model_account: Option<&str>) -> Event {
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
        model_account: model_account.map(str::to_owned),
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
fn a_started_child_keeps_the_model_account_it_started_with() {
    let root = scratch("child-model-account");
    let mut writer = Writer::new(&root, Stdout::default()).unwrap();
    writer
        .write_as("e1", at(), &started_on(Some("child-a"), Some("work-acct")))
        .unwrap();
    writer
        .write_as("e2", at(), &started_on(Some("child-b"), None))
        .unwrap();

    let account = |id| child::<Option<String>>(&root, id, "model_account");
    assert_eq!(account("child-a").as_deref(), Some("work-acct"));
    assert_eq!(account("child-b"), None);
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
                issue: Some("#12".into()),
                source: None,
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

/// One column of one Child's `children_v2` row, read the way a reader would.
fn child_v2<T: rusqlite::types::FromSql>(root: &Path, id: &str, column: &str) -> T {
    read_only(root)
        .query_row(
            &format!("SELECT {column} FROM children_v2 WHERE id = ?1"),
            [id],
            |r| r.get(0),
        )
        .unwrap()
}

#[test]
fn a_claimed_security_child_publishes_its_source_in_children_v2() {
    let root = scratch("child-claimed-source");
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
                issue: None,
                source: Some("advisory".into()),
                record_id: Some("rec-1".into()),
            },
        )
        .unwrap();

    assert_eq!(
        child_v2::<Option<String>>(&root, "child-a", "source").as_deref(),
        Some("advisory")
    );
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn children_v2_is_children_v1_plus_source_last_and_null_for_other_kinds() {
    let root = scratch("children-v2-shape");
    let mut writer = Writer::new(&root, Stdout::default()).unwrap();
    writer
        .write_as("e1", at(), &started(Some("child-a")))
        .unwrap();
    let db = read_only(&root);
    let columns = |view: &str| -> Vec<String> {
        db.prepare(&format!("SELECT * FROM {view}"))
            .unwrap()
            .column_names()
            .map(str::to_owned)
            .collect()
    };
    let v1 = columns("children_v1");
    let v2 = columns("children_v2");
    assert!(!v1.contains(&"source".to_owned()));
    assert_eq!(v2.last().map(String::as_str), Some("source"));
    assert_eq!(&v2[..v2.len() - 1], &v1[..]);
    assert_eq!(child_v2::<Option<String>>(&root, "child-a", "source"), None);
    let _ = fs::remove_dir_all(&root);
}

fn claimed_from(child_id: &str, source: &str) -> Event {
    Event::ChildClaimed {
        project: "alpha".into(),
        slot: 2,
        child: 7,
        child_id: Some(child_id.into()),
        issue: None,
        source: Some(source.into()),
        record_id: None,
    }
}

#[test]
fn an_end_that_names_the_source_writes_it() {
    let root = scratch("child-ended-source");
    let mut writer = Writer::new(&root, Stdout::default()).unwrap();
    writer
        .write_as("e1", at(), &started(Some("child-a")))
        .unwrap();
    let mut end = ended(Some("child-a"));
    if let Event::ChildEnded { issue, source, .. } = &mut end {
        *issue = None;
        *source = Some("advisory".into());
    }
    writer.write_as("e2", after(1), &end).unwrap();

    assert_eq!(
        child_v2::<Option<String>>(&root, "child-a", "source").as_deref(),
        Some("advisory")
    );
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn an_end_without_a_source_keeps_the_one_the_claim_stored() {
    let root = scratch("child-ended-keeps-source");
    let mut writer = Writer::new(&root, Stdout::default()).unwrap();
    writer
        .write_as("e1", at(), &started(Some("child-a")))
        .unwrap();
    writer
        .write_as("e2", after(1), &claimed_from("child-a", "advisory"))
        .unwrap();
    writer
        .write_as("e3", after(2), &ended(Some("child-a")))
        .unwrap();

    assert_eq!(
        child_v2::<Option<String>>(&root, "child-a", "source").as_deref(),
        Some("advisory")
    );
    let _ = fs::remove_dir_all(&root);
}

fn adopted(child_id: &str) -> Event {
    Event::ChildAdopted {
        project: "alpha".into(),
        slot: 2,
        child: 7,
        child_id: child_id.into(),
        kind: "work".into(),
        child_log: "/log/7".into(),
        pin: "abc123".into(),
        spindrift_version: "1.2.3".into(),
        configuration_revision: Some("rev9".into()),
        model_account: Some("work-acct".into()),
        issue: Some("#12".into()),
        started_at: Some("2026-01-02T03:00:00Z".into()),
    }
}

#[test]
fn an_adopted_child_is_a_running_adopted_row_that_its_end_closes() {
    let root = scratch("child-adopted");
    let mut writer = Writer::new(&root, Stdout::default()).unwrap();
    writer
        .write_as("e1", after(60), &adopted("child-a"))
        .unwrap();

    let text = |column| child::<Option<String>>(&root, "child-a", column);
    assert_eq!(child::<i64>(&root, "child-a", "number"), 7);
    assert_eq!(child::<i64>(&root, "child-a", "slot"), 2);
    assert_eq!(text("project").as_deref(), Some("alpha"));
    assert_eq!(text("kind").as_deref(), Some("work"));
    assert_eq!(text("pin").as_deref(), Some("abc123"));
    assert_eq!(text("spindrift_version").as_deref(), Some("1.2.3"));
    assert_eq!(text("configuration_revision").as_deref(), Some("rev9"));
    assert_eq!(text("model_account").as_deref(), Some("work-acct"));
    assert_eq!(text("child_log").as_deref(), Some("/log/7"));
    assert_eq!(text("issue").as_deref(), Some("#12"));
    assert_eq!(text("state").as_deref(), Some("running"));
    assert_eq!(text("started_at").as_deref(), Some("2026-01-02T03:00:00Z"));
    assert_eq!(child::<i64>(&root, "child-a", "adopted"), 1);

    writer
        .write_as("e2", after(300), &ended(Some("child-a")))
        .unwrap();
    assert_eq!(text("state").as_deref(), Some("ended"));
    assert_eq!(text("ended_by").as_deref(), Some("katabatic"));
    assert_eq!(child::<i64>(&root, "child-a", "adopted"), 1);
    assert_eq!(text("pin").as_deref(), Some("abc123"));
    assert_eq!(child::<Option<i64>>(&root, "child-a", "seconds"), Some(545));
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn an_adopted_event_that_lacks_a_value_does_not_erase_one_an_earlier_event_filled() {
    let root = scratch("child-adopted-keeps");
    let mut writer = Writer::new(&root, Stdout::default()).unwrap();
    writer
        .write_as(
            "e1",
            after(1),
            &started_on(Some("child-a"), Some("work-acct")),
        )
        .unwrap();
    let mut bare = adopted("child-a");
    if let Event::ChildAdopted {
        configuration_revision,
        model_account,
        ..
    } = &mut bare
    {
        *configuration_revision = None;
        *model_account = None;
    }
    writer.write_as("e2", after(2), &bare).unwrap();

    let text = |column| child::<Option<String>>(&root, "child-a", column);
    assert_eq!(text("configuration_revision").as_deref(), Some("rev9"));
    assert_eq!(text("model_account").as_deref(), Some("work-acct"));
    let _ = fs::remove_dir_all(&root);
}

fn ended(child_id: Option<&str>) -> Event {
    Event::ChildEnded {
        project: "alpha".into(),
        slot: 2,
        child: 7,
        child_id: child_id.map(str::to_owned),
        issue: Some("#12".into()),
        source: None,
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

fn not_started(why: &str, error: Option<&str>) -> Event {
    Event::ChildNotStarted {
        project: "alpha".into(),
        slot: 2,
        child: 8,
        child_id: Some("child-n".into()),
        kind: "work".into(),
        why: why.into(),
        error: error.map(str::to_owned),
    }
}

#[test]
fn a_child_that_never_started_is_a_not_started_row_with_why_and_error() {
    let root = scratch("child-not-started");
    let mut writer = Writer::new(&root, Stdout::default()).unwrap();
    writer
        .write_as(
            "e1",
            at(),
            &not_started("launch-failed", Some("no such file")),
        )
        .unwrap();

    let text = |column| child::<Option<String>>(&root, "child-n", column);
    assert_eq!(text("state").as_deref(), Some("not-started"));
    assert_eq!(child::<i64>(&root, "child-n", "number"), 8);
    assert_eq!(child::<i64>(&root, "child-n", "slot"), 2);
    assert_eq!(text("project").as_deref(), Some("alpha"));
    assert_eq!(text("kind").as_deref(), Some("work"));
    assert_eq!(text("not_started_why").as_deref(), Some("launch-failed"));
    assert_eq!(text("not_started_error").as_deref(), Some("no such file"));
    assert_eq!(text("started_at"), None);
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn a_child_that_ends_after_not_starting_keeps_no_not_started_why_or_error() {
    let root = scratch("child-not-started-then-ended");
    let mut writer = Writer::new(&root, Stdout::default()).unwrap();
    writer
        .write_as(
            "e1",
            at(),
            &not_started("launch-failed", Some("no such file")),
        )
        .unwrap();
    writer
        .write_as("e2", after(1), &ended(Some("child-n")))
        .unwrap();

    let text = |column| child::<Option<String>>(&root, "child-n", column);
    assert_eq!(text("state").as_deref(), Some("ended"));
    assert_eq!(text("not_started_why"), None);
    assert_eq!(text("not_started_error"), None);
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn a_held_child_has_no_not_started_error() {
    let root = scratch("child-held");
    let mut writer = Writer::new(&root, Stdout::default()).unwrap();
    writer
        .write_as("e1", at(), &not_started("held", None))
        .unwrap();

    let text = |column| child::<Option<String>>(&root, "child-n", column);
    assert_eq!(text("state").as_deref(), Some("not-started"));
    assert_eq!(text("not_started_why").as_deref(), Some("held"));
    assert_eq!(text("not_started_error"), None);
    let _ = fs::remove_dir_all(&root);
}

fn box_started(pass_log: Option<&str>) -> Event {
    Event::BoxStarted {
        project: "alpha".into(),
        slot: 2,
        child: 7,
        child_id: Some("child-a".into()),
        issue: Some("#12".into()),
        source: None,
        phase: None,
        pass_log: pass_log.map(str::to_owned),
    }
}

#[test]
fn pass_logs_lists_each_box_started_pass_log_in_order() {
    let root = scratch("pass-logs");
    let mut writer = Writer::new(&root, Stdout::default()).unwrap();
    writer
        .write_as("e1", at(), &started(Some("child-a")))
        .unwrap();
    writer
        .write_as("e2", after(1), &box_started(Some("/log/7.1")))
        .unwrap();
    writer.write_as("e3", after(2), &box_started(None)).unwrap();
    writer
        .write_as("e4", after(3), &box_started(Some("/log/7.2")))
        .unwrap();
    writer
        .write_as("e5", after(4), &box_started(Some("/log/7.3")))
        .unwrap();

    let logs: String = child(&root, "child-a", "pass_logs");
    let logs: Vec<String> = serde_json::from_str(&logs).unwrap();
    assert_eq!(logs, ["/log/7.1", "/log/7.2", "/log/7.3"]);
    assert_eq!(child::<String>(&root, "child-a", "state"), "running");
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn a_box_started_with_no_prior_row_creates_a_running_one() {
    let root = scratch("box-started-alone");
    let mut writer = Writer::new(&root, Stdout::default()).unwrap();
    writer
        .write_as("e1", at(), &box_started(Some("/log/7.1")))
        .unwrap();

    assert_eq!(child::<String>(&root, "child-a", "state"), "running");
    assert_eq!(
        child::<String>(&root, "child-a", "pass_logs"),
        r#"["/log/7.1"]"#
    );
    let _ = fs::remove_dir_all(&root);
}

fn waiting(ended: bool) -> Event {
    if ended {
        Event::WaitingOutALimitEnded {
            project: "alpha".into(),
            slot: 2,
            child: 7,
            child_id: Some("child-a".into()),
            issue: Some("#12".into()),
            source: None,
            reset: Some("5pm".into()),
        }
    } else {
        Event::WaitingOutALimit {
            project: "alpha".into(),
            slot: 2,
            child: 7,
            child_id: Some("child-a".into()),
            issue: Some("#12".into()),
            source: None,
            reset: Some("5pm".into()),
        }
    }
}

#[test]
fn limit_waits_counts_each_wait_begun() {
    let root = scratch("limit-waits");
    let mut writer = Writer::new(&root, Stdout::default()).unwrap();
    writer
        .write_as("e1", at(), &started(Some("child-a")))
        .unwrap();
    writer.write_as("e2", after(1), &waiting(false)).unwrap();
    writer.write_as("e3", after(2), &waiting(true)).unwrap();
    assert_eq!(child::<i64>(&root, "child-a", "limit_waits"), 1);
    writer.write_as("e4", after(3), &waiting(false)).unwrap();

    assert_eq!(child::<i64>(&root, "child-a", "limit_waits"), 2);
    assert_eq!(child::<String>(&root, "child-a", "state"), "running");
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn a_wait_with_no_prior_row_creates_a_running_row_with_one_wait() {
    let root = scratch("limit-wait-alone");
    let mut writer = Writer::new(&root, Stdout::default()).unwrap();
    writer.write_as("e1", at(), &waiting(false)).unwrap();
    writer.write_as("e2", after(1), &waiting(true)).unwrap();

    assert_eq!(child::<String>(&root, "child-a", "state"), "running");
    assert_eq!(child::<i64>(&root, "child-a", "limit_waits"), 1);
    let _ = fs::remove_dir_all(&root);
}

fn recover_child_ended(child_id: &str, recover: Option<&str>) -> Event {
    let Event::ChildEnded {
        project,
        slot,
        issue,
        exit,
        child_log,
        ..
    } = ended(Some(child_id))
    else {
        unreachable!()
    };
    Event::ChildEnded {
        project,
        slot,
        child: 9,
        child_id: Some(child_id.into()),
        issue,
        source: None,
        exit,
        code: Some(0),
        signal: None,
        reason: None,
        time_limit_seconds: None,
        outcome: None,
        recover: recover.map(str::to_owned),
        note: None,
        why: None,
        settle_reason: None,
        pr_url: None,
        child_log,
        pass_logs: vec![],
        stopped_on_request: false,
    }
}

#[test]
fn a_recover_outcome_is_recorded_on_the_recover_child_that_just_ended() {
    let root = scratch("recover-outcome");
    let mut writer = Writer::new(&root, Stdout::default()).unwrap();
    // An earlier recover of the same issue, already settled.
    writer
        .write_as(
            "e1",
            at(),
            &recover_child_ended("child-old", Some("parked")),
        )
        .unwrap();
    writer
        .write_as("e2", after(10), &started(Some("child-r")))
        .unwrap();
    writer
        .write_as("e3", after(20), &recover_child_ended("child-r", None))
        .unwrap();
    assert_eq!(child::<Option<String>>(&root, "child-r", "recover"), None);
    writer
        .write_as(
            "e4",
            after(20),
            &Event::RecoverOutcome {
                project: "alpha".into(),
                issue: "#12".into(),
                outcome: "landed".into(),
            },
        )
        .unwrap();

    assert_eq!(
        child::<Option<String>>(&root, "child-r", "recover").as_deref(),
        Some("landed")
    );
    assert_eq!(
        child::<Option<String>>(&root, "child-old", "recover").as_deref(),
        Some("parked")
    );
    let _ = fs::remove_dir_all(&root);
}

fn whole_row(root: &Path, id: &str) -> Vec<rusqlite::types::Value> {
    let connection = read_only(root);
    let mut statement = connection
        .prepare("SELECT * FROM children_v1 WHERE id = ?1")
        .unwrap();
    let columns = statement.column_count();
    statement
        .query_row([id], |r| {
            (0..columns).map(|i| r.get(i)).collect::<Result<_, _>>()
        })
        .unwrap()
}

#[test]
fn replaying_a_childs_events_under_the_same_ids_leaves_its_row_unchanged() {
    let root = scratch("replay");
    let play = |writer: &mut Writer<Stdout>| {
        writer
            .write_as("e1", at(), &started(Some("child-a")))
            .unwrap();
        writer
            .write_as("e2", after(1), &box_started(Some("/log/7.1")))
            .unwrap();
        writer.write_as("e3", after(2), &waiting(false)).unwrap();
        writer.write_as("e4", after(3), &waiting(true)).unwrap();
        writer
            .write_as("e5", after(90), &ended(Some("child-a")))
            .unwrap();
    };
    let mut writer = Writer::new(&root, Stdout::default()).unwrap();
    play(&mut writer);
    let before = whole_row(&root, "child-a");

    play(&mut writer);
    assert_eq!(whole_row(&root, "child-a"), before);
    drop(writer);
    play(&mut Writer::new(&root, Stdout::default()).unwrap());
    assert_eq!(whole_row(&root, "child-a"), before);
    let _ = fs::remove_dir_all(&root);
}

fn pr_merged(child_id: Option<&str>, project: &str, issue: &str) -> Event {
    let named = child_id.is_some();
    Event::PrMerged {
        project: project.into(),
        slot: named.then_some(2),
        child: named.then_some(7),
        child_id: child_id.map(str::to_owned),
        issue: issue.into(),
        pr_url: named.then(|| "https://example.test/pr/1".into()),
        late: !named,
    }
}

#[test]
fn a_pr_merged_that_names_a_child_is_recorded_on_its_row() {
    let root = scratch("pr-merged-named");
    let mut writer = Writer::new(&root, Stdout::default()).unwrap();
    writer
        .write_as("e1", at(), &started(Some("child-a")))
        .unwrap();
    writer
        .write_as("e2", after(5), &ended(Some("child-a")))
        .unwrap();
    writer
        .write_as("e3", after(9), &pr_merged(Some("child-a"), "alpha", "#12"))
        .unwrap();

    assert_eq!(
        child::<Option<String>>(&root, "child-a", "pr_merged_at").as_deref(),
        Some("2026-01-02T03:04:14Z")
    );
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn a_pr_merged_with_no_prior_row_is_kept_when_the_child_ends() {
    let root = scratch("pr-merged-no-prior-row");
    let mut writer = Writer::new(&root, Stdout::default()).unwrap();
    writer
        .write_as("e1", after(3), &pr_merged(Some("child-a"), "alpha", "#12"))
        .unwrap();
    writer
        .write_as("e2", after(9), &ended(Some("child-a")))
        .unwrap();

    assert_eq!(
        child::<Option<String>>(&root, "child-a", "pr_merged_at").as_deref(),
        Some("2026-01-02T03:04:08Z")
    );
    let _ = fs::remove_dir_all(&root);
}

/// A Child of `project` that ended on `issue`, with or without a PR.
fn ended_on(project: &str, child_id: &str, pr_url: Option<&str>) -> Event {
    let Event::ChildEnded {
        slot,
        child,
        exit,
        child_log,
        ..
    } = ended(Some(child_id))
    else {
        unreachable!()
    };
    Event::ChildEnded {
        project: project.into(),
        slot,
        child,
        child_id: Some(child_id.into()),
        issue: Some("#12".into()),
        source: None,
        exit,
        code: None,
        signal: None,
        reason: None,
        time_limit_seconds: None,
        outcome: None,
        recover: None,
        note: None,
        why: None,
        settle_reason: None,
        pr_url: pr_url.map(str::to_owned),
        child_log,
        pass_logs: Vec::new(),
        stopped_on_request: false,
    }
}

#[test]
fn a_late_pr_merged_is_recorded_on_the_projects_latest_row_for_the_issue_with_a_pr() {
    let root = scratch("pr-merged-late");
    let mut writer = Writer::new(&root, Stdout::default()).unwrap();
    let rows = [
        ("1-old", "alpha", Some("https://example.test/pr/1")),
        (
            "2-latest-with-pr",
            "alpha",
            Some("https://example.test/pr/2"),
        ),
        ("3-no-pr", "alpha", None),
        ("4-other-project", "beta", Some("https://example.test/pr/3")),
    ];
    for (i, (id, project, pr_url)) in rows.into_iter().enumerate() {
        let i = i as u64 * 10;
        let mut start = started(Some(id));
        if let Event::ChildStarted { project: p, .. } = &mut start {
            *p = project.into();
        }
        writer.write_as(&format!("s{i}"), after(i), &start).unwrap();
        writer
            .write_as(
                &format!("e{i}"),
                after(i + 1),
                &ended_on(project, id, pr_url),
            )
            .unwrap();
    }
    writer
        .write_as("late", after(100), &pr_merged(None, "alpha", "#12"))
        .unwrap();

    let merged = |id| child::<Option<String>>(&root, id, "pr_merged_at");
    assert_eq!(
        merged("2-latest-with-pr").as_deref(),
        Some("2026-01-02T03:05:45Z")
    );
    assert_eq!(merged("1-old"), None);
    assert_eq!(merged("3-no-pr"), None);
    assert_eq!(merged("4-other-project"), None);
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn a_later_pr_merged_does_not_move_when_the_row_first_learned_its_pr_merged() {
    let root = scratch("pr-merged-twice");
    let mut writer = Writer::new(&root, Stdout::default()).unwrap();
    writer
        .write_as("e1", at(), &started(Some("child-a")))
        .unwrap();
    writer
        .write_as("e2", after(5), &ended(Some("child-a")))
        .unwrap();
    writer
        .write_as("e3", after(9), &pr_merged(Some("child-a"), "alpha", "#12"))
        .unwrap();
    writer
        .write_as("e4", after(30), &pr_merged(None, "alpha", "#12"))
        .unwrap();
    writer
        .write_as("e5", after(40), &pr_merged(Some("child-a"), "alpha", "#12"))
        .unwrap();

    assert_eq!(
        child::<Option<String>>(&root, "child-a", "pr_merged_at").as_deref(),
        Some("2026-01-02T03:04:14Z")
    );
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn a_pr_merged_that_is_not_late_and_names_no_child_touches_no_row() {
    let root = scratch("pr-merged-older-line");
    let mut writer = Writer::new(&root, Stdout::default()).unwrap();
    writer
        .write_as("e1", at(), &started(Some("child-a")))
        .unwrap();
    writer
        .write_as("e2", after(5), &ended(Some("child-a")))
        .unwrap();
    let mut older = pr_merged(None, "alpha", "#12");
    if let Event::PrMerged { late, .. } = &mut older {
        *late = false;
    }
    writer.write_as("e3", after(9), &older).unwrap();

    assert_eq!(
        child::<Option<String>>(&root, "child-a", "pr_merged_at"),
        None
    );
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn replaying_every_kind_of_child_event_under_the_same_ids_leaves_the_rows_unchanged() {
    let root = scratch("replay-every-kind");
    let play = |writer: &mut Writer<Stdout>| {
        let events = [
            (
                "e1",
                0,
                Event::ChildClaimed {
                    project: "alpha".into(),
                    slot: 2,
                    child: 7,
                    child_id: Some("child-a".into()),
                    issue: Some("#12".into()),
                    source: None,
                    record_id: Some("rec-1".into()),
                },
            ),
            ("e2", 1, started(Some("child-a"))),
            ("e3", 2, not_started("held", Some("boom"))),
            ("e4", 90, ended(Some("child-a"))),
            (
                "e5",
                91,
                Event::RecoverOutcome {
                    project: "alpha".into(),
                    issue: "#12".into(),
                    outcome: "landed".into(),
                },
            ),
            // No row yet for this Child, so the event inserts one.
            ("e6", 92, pr_merged(Some("child-p"), "alpha", "#99")),
            ("e7", 93, pr_merged(None, "alpha", "#12")),
            ("e8", 94, adopted("child-d")),
            ("e9", 95, ended(Some("child-d"))),
        ];
        for (id, seconds, event) in &events {
            writer.write_as(id, after(*seconds), event).unwrap();
        }
    };
    let rows =
        |root: &Path| ["child-a", "child-d", "child-n", "child-p"].map(|id| whole_row(root, id));
    let mut writer = Writer::new(&root, Stdout::default()).unwrap();
    play(&mut writer);
    let before = rows(&root);
    assert_eq!(
        child::<Option<String>>(&root, "child-a", "recover").as_deref(),
        Some("landed")
    );
    assert!(child::<Option<String>>(&root, "child-a", "pr_merged_at").is_some());
    assert!(child::<Option<String>>(&root, "child-p", "pr_merged_at").is_some());

    play(&mut writer);
    assert_eq!(rows(&root), before);
    drop(writer);
    play(&mut Writer::new(&root, Stdout::default()).unwrap());
    assert_eq!(rows(&root), before);
    let _ = fs::remove_dir_all(&root);
}

/// A leftover event of the given kind (`gone`, `asked`, or `ended`) for the Child `child_id`.
fn leftover(kind: &str, child_id: Option<&str>) -> Event {
    let (project, slot, child, child_id, child_log, issue) = (
        "alpha".to_string(),
        2,
        7,
        child_id.map(str::to_owned),
        "/log/7".to_string(),
        Some("#12".to_string()),
    );
    match kind {
        "gone" => Event::LeftoverChildGone {
            project,
            slot,
            child,
            child_id,
            child_log,
            issue,
            source: None,
        },
        "asked" => Event::LeftoverChildAskedToStop {
            project,
            slot,
            child,
            child_id,
            child_log,
            issue,
            source: None,
        },
        _ => Event::LeftoverChildEnded {
            project,
            slot,
            child,
            child_id,
            child_log,
            issue,
            source: None,
        },
    }
}

#[test]
fn a_leftover_event_closes_the_running_row_of_its_child_as_ended_by_a_leftover() {
    for (kind, name) in [
        ("ended", "leftover-ended"),
        ("gone", "leftover-gone"),
        ("asked", "leftover-asked"),
    ] {
        let root = scratch(name);
        let mut writer = Writer::new(&root, Stdout::default()).unwrap();
        writer
            .write_as("e1", at(), &started(Some("child-a")))
            .unwrap();
        writer
            .write_as("e2", after(30), &leftover(kind, Some("child-a")))
            .unwrap();

        let text = |column| child::<Option<String>>(&root, "child-a", column);
        assert_eq!(text("state").as_deref(), Some("ended"), "{kind}");
        assert_eq!(text("ended_by").as_deref(), Some("leftover"), "{kind}");
        assert_eq!(text("ended_at").as_deref(), Some("2026-01-02T03:04:35Z"));
        let _ = fs::remove_dir_all(&root);
    }
}

#[test]
fn a_leftover_event_after_its_childs_row_ended_changes_nothing() {
    let root = scratch("leftover-after-ended");
    let mut writer = Writer::new(&root, Stdout::default()).unwrap();
    writer
        .write_as("e1", at(), &started(Some("child-a")))
        .unwrap();
    writer
        .write_as("e2", after(10), &ended(Some("child-a")))
        .unwrap();
    let before = whole_row(&root, "child-a");
    for (i, kind) in ["asked", "ended", "gone"].into_iter().enumerate() {
        writer
            .write_as(
                &format!("l{i}"),
                after(60),
                &leftover(kind, Some("child-a")),
            )
            .unwrap();
    }

    assert_eq!(whole_row(&root, "child-a"), before);
    let text = |column| child::<Option<String>>(&root, "child-a", column);
    assert_eq!(text("ended_by").as_deref(), Some("katabatic"));
    assert_eq!(text("ended_at").as_deref(), Some("2026-01-02T03:04:15Z"));
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn a_leftover_event_for_a_child_with_no_row_creates_none() {
    let root = scratch("leftover-no-row");
    let mut writer = Writer::new(&root, Stdout::default()).unwrap();
    writer
        .write_as("e1", at(), &leftover("ended", Some("child-a")))
        .unwrap();
    writer
        .write_as("e2", at(), &leftover("gone", None))
        .unwrap();

    let rows: i64 = read_only(&root)
        .query_row("SELECT count(*) FROM children_v1", [], |r| r.get(0))
        .unwrap();
    assert_eq!(rows, 0);
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn a_database_newer_than_this_build_is_refused_and_never_written_into() {
    let root = scratch("newer");
    let path = root.join("katabatic.db");
    {
        let newer = Connection::open(&path).unwrap();
        newer
            .execute_batch(
                "CREATE TABLE events (id TEXT PRIMARY KEY, event TEXT NOT NULL);
                 INSERT INTO events VALUES ('future', 'from a later build');
                 PRAGMA user_version = 9999;",
            )
            .unwrap();
    }
    let before = fs::read(&path).unwrap();
    let out = Stdout::default();
    let mut writer = Writer::new(&root, out.clone()).unwrap();

    let error = writer.write_as("a", at(), &Event::Stopping).unwrap_err();
    drop(writer);

    let katabatic::events::WriteError::Output {
        database: Some(database),
        ..
    } = error
    else {
        panic!("expected a database error, got {error:?}");
    };
    assert!(database.to_string().contains("newer"), "{database}");
    assert_eq!(fs::read(&path).unwrap(), before);
    assert!(!root.join("katabatic.db-wal").exists());
    assert!(!root.join("katabatic.db-shm").exists());
    assert_eq!(out.lines().len(), 1);
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn a_newer_database_whose_version_is_only_in_a_leftover_wal_is_left_untouched() {
    let source = scratch("newer-wal-source");
    let root = scratch("newer-wal");
    let path = root.join("katabatic.db");
    let wal = root.join("katabatic.db-wal");
    {
        let newer = Connection::open(source.join("katabatic.db")).unwrap();
        newer
            .execute_batch(
                "PRAGMA journal_mode = WAL;
                 PRAGMA wal_autocheckpoint = 0;
                 CREATE TABLE events (id TEXT PRIMARY KEY, event TEXT NOT NULL);
                 INSERT INTO events VALUES ('future', 'from a later build');
                 PRAGMA user_version = 9999;",
            )
            .unwrap();
        // Copied while the writer is still open, as if it was killed: the frames are committed
        // but never checkpointed.
        fs::copy(source.join("katabatic.db"), &path).unwrap();
        fs::copy(source.join("katabatic.db-wal"), &wal).unwrap();
    }
    let main_before = fs::read(&path).unwrap();
    let wal_before = fs::read(&wal).unwrap();
    assert!(!wal_before.is_empty());
    let out = Stdout::default();
    let mut writer = Writer::new(&root, out.clone()).unwrap();

    let error = writer.write_as("a", at(), &Event::Stopping).unwrap_err();
    drop(writer);

    let katabatic::events::WriteError::Output {
        database: Some(database),
        ..
    } = error
    else {
        panic!("expected a database error, got {error:?}");
    };
    assert!(database.to_string().contains("newer"), "{database}");
    assert_eq!(fs::read(&path).unwrap(), main_before);
    assert_eq!(fs::read(&wal).unwrap(), wal_before);
    assert_eq!(out.lines().len(), 1);
    let _ = fs::remove_dir_all(&root);
    let _ = fs::remove_dir_all(&source);
}

/// Makes the database unopenable by putting a directory where the file goes; `heal` undoes it.
fn break_database(root: &Path) {
    fs::create_dir(root.join("katabatic.db")).unwrap();
}

fn heal_database(root: &Path) {
    fs::remove_dir(root.join("katabatic.db")).unwrap();
}

#[test]
fn events_written_while_the_database_is_unwritable_are_recorded_in_order_once_it_is() {
    let root = scratch("queued");
    break_database(&root);
    let out = Stdout::default();
    let mut writer = Writer::new(&root, out.clone()).unwrap();

    writer
        .write_as("e1", at(), &started(Some("child-a")))
        .unwrap_err();
    writer
        .write_as("e2", after(5), &ended(Some("child-a")))
        .unwrap_err();
    assert_eq!(out.lines().len(), 2);

    heal_database(&root);
    writer.write_as("e3", after(6), &Event::Stopping).unwrap();

    let ids: Vec<String> = rows(&root).into_iter().map(|row| row.0).collect();
    assert_eq!(ids, ["e1", "e2", "e3"]);
    let lines: Vec<String> = rows(&root).into_iter().map(|row| row.7).collect();
    assert_eq!(lines, out.lines());
    assert_eq!(
        child::<Option<String>>(&root, "child-a", "started_at").as_deref(),
        Some("2026-01-02T03:04:05Z")
    );
    assert_eq!(child::<i64>(&root, "child-a", "seconds"), 5);
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn flush_writes_the_queue_with_no_new_event_and_then_has_nothing_to_do() {
    let root = scratch("flush");
    break_database(&root);
    let mut writer = Writer::new(&root, Stdout::default()).unwrap();
    writer.write_as("e1", at(), &Event::Stopping).unwrap_err();
    writer.write_as("e2", at(), &child_gone()).unwrap_err();
    assert_eq!(writer.queued(), 2);
    writer.flush().unwrap_err();
    assert_eq!(writer.queued(), 2);

    heal_database(&root);
    writer.flush().unwrap();
    assert_eq!(writer.queued(), 0);
    writer.flush().unwrap();

    let ids: Vec<String> = rows(&root).into_iter().map(|row| row.0).collect();
    assert_eq!(ids, ["e1", "e2"]);
    let _ = fs::remove_dir_all(&root);
}

fn events_lost(root: &Path) -> Vec<serde_json::Value> {
    rows(root)
        .into_iter()
        .filter(|row| row.2 == "events-lost")
        .map(|row| serde_json::from_str::<serde_json::Value>(&row.7).unwrap())
        .collect()
}

#[test]
fn a_queue_past_its_limit_drops_the_oldest_and_records_the_drop() {
    let root = scratch("queue-limit");
    break_database(&root);
    let mut writer = Writer::new(&root, Stdout::default()).unwrap();
    for i in 0..10_005 {
        writer
            .write_as(&format!("e{i}"), after(i), &Event::Stopping)
            .unwrap_err();
    }
    assert_eq!(writer.queued(), 10_000);

    heal_database(&root);
    writer.flush().unwrap();
    let kept: Vec<String> = rows(&root)
        .into_iter()
        .filter(|row| row.2 != "events-lost")
        .map(|row| row.0)
        .collect();
    // `rows` is ordered by id as text.
    let mut newest: Vec<String> = (5..10_005).map(|i| format!("e{i}")).collect();
    newest.sort();
    assert_eq!(kept, newest);
    let lost = events_lost(&root);
    assert_eq!(lost.len(), 1);
    assert_eq!(lost[0]["count"], 5);
    assert_eq!(lost[0]["from"], "2026-01-02T03:04:05Z");
    assert_eq!(lost[0]["to"], "2026-01-02T03:04:09Z");
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn the_first_write_after_a_drop_records_one_events_lost_with_the_span_dropped() {
    let root = scratch("events-lost");
    break_database(&root);
    let mut writer = Writer::new(&root, Stdout::default()).unwrap();
    for i in 0..10_005 {
        writer
            .write_as(&format!("e{i}"), after(i), &Event::Stopping)
            .unwrap_err();
    }
    heal_database(&root);
    writer
        .write_as("e10005", after(10_005), &Event::Stopping)
        .unwrap();

    let all = rows(&root);
    let ids: Vec<&str> = all
        .iter()
        .filter(|row| row.2 != "events-lost")
        .map(|row| row.0.as_str())
        .collect();
    // The write that heals the database still finds the queue full and drops e5 as well.
    assert_eq!(ids.len(), 10_000);
    assert!(!ids.contains(&"e5"));
    assert!(ids.contains(&"e6") && ids.contains(&"e10005"));
    let lost = events_lost(&root);
    assert_eq!(lost.len(), 1);
    assert_eq!(lost[0]["count"], 6);
    assert_eq!(lost[0]["from"], "2026-01-02T03:04:05Z");
    assert_eq!(lost[0]["to"], "2026-01-02T03:04:10Z");
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn a_queue_that_dropped_nothing_records_no_events_lost() {
    let root = scratch("no-events-lost");
    break_database(&root);
    let mut writer = Writer::new(&root, Stdout::default()).unwrap();
    for i in 0..3 {
        writer
            .write_as(&format!("e{i}"), after(i), &Event::Stopping)
            .unwrap_err();
    }
    heal_database(&root);
    writer.write_as("e3", after(3), &Event::Stopping).unwrap();

    assert_eq!(rows(&root).len(), 4);
    assert!(events_lost(&root).is_empty());
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn a_flush_with_no_new_event_records_the_events_lost() {
    let root = scratch("events-lost-flush");
    break_database(&root);
    let mut writer = Writer::new(&root, Stdout::default()).unwrap();
    for i in 0..10_005 {
        writer
            .write_as(&format!("e{i}"), after(i), &Event::Stopping)
            .unwrap_err();
    }
    heal_database(&root);
    writer.flush().unwrap();

    let lost = events_lost(&root);
    assert_eq!(lost.len(), 1);
    assert_eq!(lost[0]["count"], 5);
    assert_eq!(writer.queued(), 0);
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn a_queued_event_the_database_already_holds_changes_nothing_when_flushed() {
    let root = scratch("queued-repeat");
    break_database(&root);
    let mut writer = Writer::new(&root, Stdout::default()).unwrap();
    writer
        .write_as("e1", at(), &started(Some("child-a")))
        .unwrap_err();

    // The first attempt's commit may have landed before it was reported failed; the Child has
    // since moved on.
    heal_database(&root);
    let mut other = Writer::new(&root, Stdout::default()).unwrap();
    other
        .write_as("e1", at(), &started(Some("child-a")))
        .unwrap();
    other
        .write_as("e2", after(5), &ended(Some("child-a")))
        .unwrap();

    writer.flush().unwrap();

    let ids: Vec<String> = rows(&root).into_iter().map(|row| row.0).collect();
    assert_eq!(ids, ["e1", "e2"]);
    assert_ne!(child::<String>(&root, "child-a", "state"), "running");
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn a_write_the_database_refuses_while_locked_is_kept_and_lands_once_it_is_free() {
    let root = scratch("locked");
    let mut writer = Writer::new(&root, Stdout::default()).unwrap();
    writer.write_as("e1", at(), &Event::Stopping).unwrap();

    let holder = Connection::open(root.join("katabatic.db")).unwrap();
    holder.execute_batch("BEGIN IMMEDIATE").unwrap();
    // Waits out the busy timeout, then fails with the connection still open.
    let error = writer.write_as("e2", at(), &Event::Stopping).unwrap_err();
    assert!(matches!(
        error,
        katabatic::events::WriteError::Output {
            database: Some(_),
            ..
        }
    ));
    assert_eq!(writer.queued(), 1);

    holder.execute_batch("ROLLBACK").unwrap();
    writer.write_as("e3", at(), &Event::Stopping).unwrap();
    assert_eq!(writer.queued(), 0);

    let ids: Vec<String> = rows(&root).into_iter().map(|row| row.0).collect();
    assert_eq!(ids, ["e1", "e2", "e3"]);
    let _ = fs::remove_dir_all(&root);
}

const DAY: u64 = 86_400;

fn pruning(root: &Path, events: Option<Duration>) -> Writer<Stdout> {
    pruning_both(root, events, None)
}

fn pruning_both(
    root: &Path,
    events: Option<Duration>,
    children: Option<Duration>,
) -> Writer<Stdout> {
    Writer::new(root, Stdout::default())
        .unwrap()
        .removing(Removal {
            events,
            logs: None,
            children,
            projects: vec![],
        })
}

fn ids(root: &Path) -> Vec<String> {
    rows(root).into_iter().map(|row| row.0).collect()
}

#[test]
fn a_new_utc_day_removes_events_older_than_the_removal_age() {
    let root = scratch("prune-turnover");
    let mut writer = pruning(&root, Some(Duration::from_secs(30 * DAY)));
    let today = after(200 * DAY);
    writer
        .write_as("young", today - Duration::from_secs(DAY), &child_gone())
        .unwrap();
    // An earlier day than the latest, so only the turnover below removes it.
    writer
        .write_as("old", today - Duration::from_secs(100 * DAY), &child_gone())
        .unwrap();
    writer.write_as("new", today, &child_gone()).unwrap();
    assert_eq!(ids(&root), ["new", "young"]);
}

#[test]
fn an_event_on_the_same_utc_day_as_the_latest_removes_nothing() {
    let root = scratch("prune-same-day");
    let mut writer = pruning(&root, Some(Duration::from_secs(30 * DAY)));
    let today = after(200 * DAY);
    writer.write_as("young", today, &child_gone()).unwrap();
    writer
        .write_as("old", today - Duration::from_secs(100 * DAY), &child_gone())
        .unwrap();
    writer
        .write_as("again", today + Duration::from_secs(60), &child_gone())
        .unwrap();
    assert_eq!(ids(&root), ["again", "old", "young"]);
}

#[test]
fn a_writer_restarted_on_the_latest_events_day_removes_nothing_but_one_restarted_later_does() {
    let root = scratch("prune-restart");
    let age = Some(Duration::from_secs(30 * DAY));
    let today = after(200 * DAY);
    // No removal here, so the old event is still there for the restarts to keep or remove.
    let mut first = Writer::new(&root, Stdout::default()).unwrap();
    first
        .write(today - Duration::from_secs(100 * DAY), &child_gone())
        .unwrap();
    first.write(today, &child_gone()).unwrap();
    pruning(&root, age)
        .write(today + Duration::from_secs(60), &child_gone())
        .unwrap();
    assert_eq!(ids(&root).len(), 3);
    pruning(&root, age)
        .write(today + Duration::from_secs(DAY), &child_gone())
        .unwrap();
    let at: Vec<String> = rows(&root).into_iter().map(|row| row.1).collect();
    assert_eq!(at.len(), 3);
    assert!(at.iter().all(|at| at.as_str() >= "2026-07"), "{at:?}");
}

#[test]
fn without_an_events_removal_age_no_event_is_removed() {
    let root = scratch("prune-off");
    let mut writer = pruning(&root, None);
    let today = after(200 * DAY);
    writer
        .write_as("old", today - Duration::from_secs(100 * DAY), &child_gone())
        .unwrap();
    writer.write_as("young", today, &child_gone()).unwrap();
    writer
        .write_as("new", today + Duration::from_secs(DAY), &child_gone())
        .unwrap();
    assert_eq!(ids(&root), ["new", "old", "young"]);
}

fn days_before(today: std::time::SystemTime, days: u64) -> std::time::SystemTime {
    today - Duration::from_secs(days * DAY)
}

#[test]
fn removing_only_events_leaves_the_children_those_events_described() {
    let root = scratch("prune-events-keep-children");
    let mut writer = pruning(&root, Some(Duration::from_secs(30 * DAY)));
    let today = after(200 * DAY);
    writer
        .write_as("e1", days_before(today, 100), &started(Some("child-a")))
        .unwrap();
    writer
        .write_as("e2", days_before(today, 99), &ended(Some("child-a")))
        .unwrap();
    writer.write_as("e3", today, &child_gone()).unwrap();
    assert_eq!(ids(&root), ["e3"]);
    assert_eq!(child::<String>(&root, "child-a", "state"), "ended");
}

#[test]
fn removing_children_drops_those_ended_long_ago_and_never_a_running_one() {
    let root = scratch("prune-children");
    let mut writer = pruning_both(&root, None, Some(Duration::from_secs(30 * DAY)));
    let today = after(200 * DAY);
    for (id, ago) in [("old", 100), ("recent", 1)] {
        writer
            .write_as(
                &format!("{id}-s"),
                days_before(today, ago + 1),
                &started(Some(id)),
            )
            .unwrap();
        writer
            .write_as(
                &format!("{id}-e"),
                days_before(today, ago),
                &ended(Some(id)),
            )
            .unwrap();
    }
    writer
        .write_as("r", days_before(today, 100), &started(Some("running")))
        .unwrap();
    writer.write(today, &child_gone()).unwrap();

    let remaining: Vec<String> = read_only(&root)
        .prepare("SELECT id FROM children_v1 ORDER BY id")
        .unwrap()
        .query_map([], |r| r.get(0))
        .unwrap()
        .map(Result::unwrap)
        .collect();
    assert_eq!(remaining, ["recent", "running"]);
    // Only childrenRemoval is on, so every event stays.
    assert_eq!(ids(&root).len(), 6);
}

#[test]
fn removal_is_followed_by_a_vacuum_that_shrinks_the_database_file() {
    let root = scratch("prune-vacuum");
    let mut writer = pruning(&root, Some(Duration::from_secs(30 * DAY)));
    let today = after(200 * DAY);
    for n in 0..500 {
        let event = Event::LeftoverChildGone {
            project: "alpha".into(),
            slot: 2,
            child: n,
            child_id: None,
            child_log: "x".repeat(2000),
            issue: None,
            source: None,
        };
        writer
            .write_as(&format!("old{n:04}"), days_before(today, 100), &event)
            .unwrap();
    }
    // The file only shrinks at a checkpoint. `before` needs one here, as the Writer's writes sit in
    // the WAL; `after` relies on the checkpoint `prune` runs itself.
    let file = root.join(katabatic::events_database::FILE_NAME);
    Connection::open(&file)
        .unwrap()
        .query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |_| Ok(()))
        .unwrap();
    let before = fs::metadata(&file).unwrap().len();
    assert!(before > 500_000, "{before}");
    writer.write_as("new", today, &child_gone()).unwrap();
    assert_eq!(ids(&root), ["new"]);
    let after = fs::metadata(&file).unwrap().len();
    assert!(after < before / 10, "{before} -> {after}");
}

#[test]
fn removal_deletes_a_backlog_larger_than_one_batch() {
    let root = scratch("prune-backlog");
    let age = Some(Duration::from_secs(30 * DAY));
    let today = after(200 * DAY);
    // Written with removal off: removal at each new day would keep the backlog under one batch.
    let mut backlog = Writer::new(&root, Stdout::default()).unwrap();
    for n in 0..1200 {
        let id = format!("old{n:04}");
        let (start, end) = (days_before(today, 101), days_before(today, 100));
        backlog
            .write_as(&format!("{id}-s"), start, &started(Some(&id)))
            .unwrap();
        backlog
            .write_as(&format!("{id}-e"), end, &ended(Some(&id)))
            .unwrap();
    }
    backlog
        .write_as("recent-s", days_before(today, 2), &started(Some("recent")))
        .unwrap();
    drop(backlog);

    // The first write of a Writer only learns the day, because the ids here are not identities and
    // the database yields no latest date; the later `new` write is the day turn that runs removal.
    let mut writer = pruning_both(&root, age, age);
    writer
        .write_as("recent-e", days_before(today, 1), &ended(Some("recent")))
        .unwrap();
    writer.write_as("new", today, &child_gone()).unwrap();

    assert_eq!(ids(&root), ["new", "recent-e", "recent-s"]);
    let remaining: Vec<String> = read_only(&root)
        .prepare("SELECT id FROM children_v1 ORDER BY id")
        .unwrap()
        .query_map([], |r| r.get(0))
        .unwrap()
        .map(Result::unwrap)
        .collect();
    assert_eq!(remaining, ["recent"]);
}

#[test]
fn a_childs_row_still_names_its_logs_after_log_removal_has_deleted_them() {
    let root = scratch("logs-removed");
    let project = root.join("projects").join("alpha");
    fs::create_dir_all(&project).unwrap();
    let day_two = after(DAY);
    let child_log = project.join("katabatic-child-7-0.log");
    let pass_log = project.join("katabatic-child-7-1.log");
    // The logs appear only after the first event, which runs removal itself on an empty database.
    let age_logs = || {
        for path in [&child_log, &pass_log] {
            fs::write(path, "x").unwrap();
            fs::File::options()
                .write(true)
                .open(path)
                .unwrap()
                .set_modified(day_two - Duration::from_secs(100 * DAY))
                .unwrap();
        }
    };
    let child_log = child_log.to_str().unwrap().to_owned();
    let pass_log = pass_log.to_str().unwrap().to_owned();
    let mut writer = Writer::new(&root, Stdout::default())
        .unwrap()
        .removing(Removal {
            events: None,
            logs: Some(Duration::from_secs(60 * DAY)),
            children: None,
            projects: vec!["alpha".into()],
        });
    let start = Event::ChildStarted {
        project: "alpha".into(),
        slot: 2,
        child: 7,
        child_id: Some("child-a".into()),
        kind: "work".into(),
        child_log: child_log.clone(),
        pin: "abc123".into(),
        spindrift_version: "1.2.3".into(),
        configuration_revision: None,
        model_account: None,
    };
    let end = Event::ChildEnded {
        project: "alpha".into(),
        slot: 2,
        child: 7,
        child_id: Some("child-a".into()),
        source: None,
        issue: None,
        exit: "exited".into(),
        code: Some(0),
        signal: None,
        reason: None,
        time_limit_seconds: None,
        outcome: None,
        recover: None,
        note: None,
        why: None,
        settle_reason: None,
        pr_url: None,
        child_log: child_log.clone(),
        pass_logs: vec![pass_log.clone()],
        stopped_on_request: false,
    };
    writer.write_as("e1", at(), &start).unwrap();
    writer
        .write_as("e2", after(1), &box_started(Some(&pass_log)))
        .unwrap();
    writer.write_as("e3", after(2), &end).unwrap();
    age_logs();
    assert!(Path::new(&child_log).exists() && Path::new(&pass_log).exists());

    // The first event of the next UTC day turns the day over, and removal runs then.
    writer.write_as("e4", day_two, &child_gone()).unwrap();

    assert!(!Path::new(&child_log).exists() && !Path::new(&pass_log).exists());
    assert_eq!(child::<String>(&root, "child-a", "child_log"), child_log);
    assert_eq!(
        child::<String>(&root, "child-a", "pass_logs"),
        format!("[\"{pass_log}\"]")
    );
}

#[test]
fn an_older_database_gains_the_indexes_the_read_model_walks() {
    let root = scratch("migrate-indexes");
    {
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
            PRAGMA user_version = 1;",
        )
        .unwrap();
    }
    let mut writer = Writer::new(&root, Stdout::default()).unwrap();
    writer.write_as("e1", at(), &child_gone()).unwrap();
    drop(writer);

    let db = read_only(&root);
    let mut named = db
        .prepare("SELECT name FROM sqlite_master WHERE type = 'index' AND name NOT LIKE 'sqlite_%'")
        .unwrap()
        .query_map([], |row| row.get::<_, String>(0))
        .unwrap()
        .collect::<Result<Vec<_>, _>>()
        .unwrap();
    named.sort();
    assert_eq!(
        named,
        [
            "children_ended",
            "children_leftover",
            "children_project_number",
            "children_state_project",
            "events_at",
            "events_child_id"
        ]
    );
    // Partial: it holds only the rows a leftover event closed, whatever the history's length.
    let leftover: String = db
        .query_row(
            "SELECT sql FROM sqlite_master WHERE name = 'children_leftover'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert!(
        leftover.ends_with("WHERE ended_by = 'leftover'"),
        "{leftover}"
    );
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn removing_events_deletes_database_rows_and_never_touches_the_events_directory() {
    let root = scratch("prune-leaves-events-dir");
    let dir = root.join("events");
    fs::create_dir_all(&dir).unwrap();
    let day_file = dir.join("2020-01-01.jsonl");
    fs::write(&day_file, "{\"old\":true}\n").unwrap();
    fs::File::options()
        .write(true)
        .open(&day_file)
        .unwrap()
        .set_modified(UNIX_EPOCH + Duration::from_secs(DAY))
        .unwrap();
    let listing = |dir: &Path| {
        let mut names: Vec<_> = fs::read_dir(dir)
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        names.sort();
        names
    };
    let before = (
        listing(&dir),
        fs::read(&day_file).unwrap(),
        fs::metadata(&day_file).unwrap().modified().unwrap(),
    );

    let mut writer = pruning(&root, Some(Duration::from_secs(30 * DAY)));
    let today = after(200 * DAY);
    writer
        .write_as("old", days_before(today, 100), &child_gone())
        .unwrap();
    writer.write_as("new", today, &child_gone()).unwrap();

    assert_eq!(ids(&root), ["new"]);
    let after = (
        listing(&dir),
        fs::read(&day_file).unwrap(),
        fs::metadata(&day_file).unwrap().modified().unwrap(),
    );
    assert_eq!(after, before);
}

/// A `children_v1` row keyed by column name, so a failure names the column that is wrong.
fn named_row(root: &Path, id: &str) -> std::collections::BTreeMap<String, rusqlite::types::Value> {
    let connection = read_only(root);
    let mut statement = connection
        .prepare("SELECT * FROM children_v1 WHERE id = ?1")
        .unwrap();
    let names: Vec<String> = statement.column_names().map(str::to_owned).collect();
    statement
        .query_row([id], |r| {
            names
                .iter()
                .enumerate()
                .map(|(i, name)| Ok((name.clone(), r.get(i)?)))
                .collect()
        })
        .unwrap()
}

/// Every column of one Child's row must be named: a column added to `children_v1`, or one left
/// unfilled, fails here rather than passing unseen.
fn assert_row(root: &Path, id: &str, expected: &[(&str, rusqlite::types::Value)]) {
    let expected: std::collections::BTreeMap<_, _> = expected
        .iter()
        .map(|(name, value)| ((*name).to_owned(), value.clone()))
        .collect();
    assert_eq!(named_row(root, id), expected, "row of {id}");
}

/// One Child-affecting event of every kind, in the order each row's columns depend on, read
/// back through `children_v1` with every column named.
///
/// Arrival order the rows rely on:
/// - `recover-outcome` names no Child: it follows the recover Child's own `child-ended` (which
///   writes `recover` itself) and lands on the latest ended row of that issue, so no later-ended
///   row of the issue may exist yet.
/// - A late `pr-merged` names no Child: it follows the `child-ended` that carries the `prUrl`.
/// - `child-not-started` precedes `child-ended`, which clears `not_started_why` and `error`.
/// - A leftover event follows the Child's start: it closes only a row that is still running.
/// - A `pr-merged` that names a Child with no row makes a `running` row with no `kind` or
///   `started_at`; that holds only because it arrives while the Child is live.
/// - `limit_waits` and `pass_logs` are not idempotent: each event is recorded once, under one id.
/// - `waiting-out-a-limit-ended` touches no column.
#[test]
fn one_event_of_every_kind_that_affects_a_child_fills_every_column_of_its_row() {
    use rusqlite::types::Value::{Integer, Null};
    let t = |s: &str| rusqlite::types::Value::Text(s.to_owned());
    let url = "https://example.test/pr/1";
    let root = scratch("every-column");
    let mut writer = Writer::new(&root, Stdout::default()).unwrap();
    let mut recorded = 0;
    let mut record = |seconds: u64, event: Event| {
        recorded += 1;
        writer
            .write_as(&format!("e{recorded:03}"), after(seconds), &event)
            .unwrap();
    };

    // child-a: claimed, started, a pass, a limit wait, a merge, ended, then its recover outcome.
    record(
        0,
        Event::ChildClaimed {
            project: "alpha".into(),
            slot: 2,
            child: 7,
            child_id: Some("child-a".into()),
            issue: Some("#12".into()),
            source: None,
            record_id: Some("rec-1".into()),
        },
    );
    record(1, started_on(Some("child-a"), Some("work-acct")));
    record(2, box_started(Some("/log/7.1")));
    record(3, waiting(false));
    record(4, waiting(true));
    record(5, pr_merged(Some("child-a"), "alpha", "#12"));
    let mut end = ended(Some("child-a"));
    // Both set, though one exit never has both, so each column has a value to lose.
    if let Event::ChildEnded { signal, .. } = &mut end {
        *signal = Some(15);
    }
    record(90, end);
    record(
        91,
        Event::RecoverOutcome {
            project: "alpha".into(),
            issue: "#12".into(),
            outcome: "landed".into(),
        },
    );
    // child-b: a Child of another Project that ended with a PR, then a late merge naming no Child.
    record(100, ended_on("beta", "child-b", Some(url)));
    record(101, pr_merged(None, "beta", "#12"));
    // child-n: never started.
    record(102, not_started("held", Some("boom")));
    // child-c: started, not started after all, then ended.
    record(103, started(Some("child-c")));
    record(
        104,
        Event::ChildNotStarted {
            project: "alpha".into(),
            slot: 2,
            child: 7,
            child_id: Some("child-c".into()),
            kind: "work".into(),
            why: "held".into(),
            error: Some("boom".into()),
        },
    );
    record(105, ended_on("alpha", "child-c", None));
    // child-d: adopted from an earlier Katabatic, then ended.
    record(106, adopted("child-d"));
    record(110, ended(Some("child-d")));
    // child-e: a merge naming a Child that has no row yet.
    record(111, pr_merged(Some("child-e"), "alpha", "#99"));
    // child-l-*: started, then closed by each leftover kind.
    for (i, kind) in ["gone", "asked", "ended"].into_iter().enumerate() {
        let id = format!("child-l-{kind}");
        record(120 + i as u64, started(Some(&id)));
        record(130 + i as u64, leftover(kind, Some(&id)));
    }
    drop(record);

    assert_row(
        &root,
        "child-a",
        &[
            ("id", t("child-a")),
            ("number", Integer(7)),
            ("project", t("alpha")),
            ("kind", t("work")), // child-started
            ("slot", Integer(2)),
            ("model_account", t("work-acct")),     // child-started
            ("pin", t("abc123")),                  // child-started
            ("spindrift_version", t("1.2.3")),     // child-started
            ("configuration_revision", t("rev9")), // child-started
            ("state", t("ended")),                 // child-ended
            ("not_started_why", Null),             // never not-started
            ("not_started_error", Null),           // never not-started
            ("started_at", t("2026-01-02T03:04:06Z")), // child-started
            ("claimed_at", t("2026-01-02T03:04:05Z")), // child-claimed
            ("ended_at", t("2026-01-02T03:05:35Z")), // child-ended
            ("seconds", Integer(89)),              // ended_at - started_at
            ("issue", t("#12")),
            ("record_id", t("rec-1")), // child-claimed
            ("exit", t("exited")),     // child-ended from here
            ("code", Integer(0)),
            ("signal", Integer(15)),
            ("reason", t("done")),
            ("time_limit_seconds", Integer(600)),
            ("stopped_on_request", Integer(1)),
            ("outcome", t("landed")),
            ("note", t("a note")),
            ("why", t("because")),
            ("recover", t("landed")), // recover-outcome, over child-ended's
            ("pr_url", t(url)),       // child-ended
            ("pr_merged_at", t("2026-01-02T03:04:10Z")), // pr-merged
            ("child_log", t("/log/7")),
            ("pass_logs", t(r#"["/log/7.1"]"#)), // box-started
            ("limit_waits", Integer(1)),         // waiting-out-a-limit, not its end
            ("adopted", Integer(0)),
            ("ended_by", t("katabatic")),
        ],
    );

    // Ended with no start: no kind, started_at or seconds; the late merge filled pr_merged_at.
    assert_row(
        &root,
        "child-b",
        &[
            ("id", t("child-b")),
            ("number", Integer(7)),
            ("project", t("beta")),
            ("kind", Null),
            ("slot", Integer(2)),
            ("model_account", Null),
            ("pin", Null),
            ("spindrift_version", Null),
            ("configuration_revision", Null),
            ("state", t("ended")),
            ("not_started_why", Null),
            ("not_started_error", Null),
            ("started_at", Null),
            ("claimed_at", Null),
            ("ended_at", t("2026-01-02T03:05:45Z")),
            ("seconds", Null),
            ("issue", t("#12")),
            ("record_id", Null),
            ("exit", t("exited")),
            ("code", Null),
            ("signal", Null),
            ("reason", Null),
            ("time_limit_seconds", Null),
            ("stopped_on_request", Integer(0)),
            ("outcome", Null),
            ("note", Null),
            ("why", Null),
            ("recover", Null),
            ("pr_url", t(url)),
            ("pr_merged_at", t("2026-01-02T03:05:46Z")), // late pr-merged
            ("child_log", t("/log/7")),
            ("pass_logs", t("[]")),
            ("limit_waits", Integer(0)),
            ("adopted", Integer(0)),
            ("ended_by", t("katabatic")),
        ],
    );

    // Not started: only the why and error, and nothing from a start or an end.
    assert_row(
        &root,
        "child-n",
        &[
            ("id", t("child-n")),
            ("number", Integer(8)),
            ("project", t("alpha")),
            ("kind", t("work")),
            ("slot", Integer(2)),
            ("model_account", Null),
            ("pin", Null),
            ("spindrift_version", Null),
            ("configuration_revision", Null),
            ("state", t("not-started")),
            ("not_started_why", t("held")),
            ("not_started_error", t("boom")),
            ("started_at", Null),
            ("claimed_at", Null),
            ("ended_at", Null),
            ("seconds", Null),
            ("issue", Null),
            ("record_id", Null),
            ("exit", Null),
            ("code", Null),
            ("signal", Null),
            ("reason", Null),
            ("time_limit_seconds", Null),
            ("stopped_on_request", Null),
            ("outcome", Null),
            ("note", Null),
            ("why", Null),
            ("recover", Null),
            ("pr_url", Null),
            ("pr_merged_at", Null),
            ("child_log", Null),
            ("pass_logs", t("[]")),
            ("limit_waits", Integer(0)),
            ("adopted", Integer(0)),
            ("ended_by", Null),
        ],
    );

    // Not-started, then ended: the end clears the why and error the not-started event set.
    assert_row(
        &root,
        "child-c",
        &[
            ("id", t("child-c")),
            ("number", Integer(7)),
            ("project", t("alpha")),
            ("kind", t("work")),
            ("slot", Integer(2)),
            ("model_account", Null),
            ("pin", t("abc123")),
            ("spindrift_version", t("1.2.3")),
            ("configuration_revision", t("rev9")),
            ("state", t("ended")),
            ("not_started_why", Null),   // cleared by child-ended
            ("not_started_error", Null), // cleared by child-ended
            ("started_at", t("2026-01-02T03:05:48Z")),
            ("claimed_at", Null),
            ("ended_at", t("2026-01-02T03:05:50Z")),
            ("seconds", Integer(2)),
            ("issue", t("#12")),
            ("record_id", Null),
            ("exit", t("exited")),
            ("code", Null),
            ("signal", Null),
            ("reason", Null),
            ("time_limit_seconds", Null),
            ("stopped_on_request", Integer(0)),
            ("outcome", Null),
            ("note", Null),
            ("why", Null),
            ("recover", Null),
            ("pr_url", Null),
            ("pr_merged_at", Null),
            ("child_log", t("/log/7")),
            ("pass_logs", t("[]")),
            ("limit_waits", Integer(0)),
            ("adopted", Integer(0)),
            ("ended_by", t("katabatic")),
        ],
    );

    // Adopted: started_at is the earlier Katabatic's, not the adoption's time.
    assert_row(
        &root,
        "child-d",
        &[
            ("id", t("child-d")),
            ("number", Integer(7)),
            ("project", t("alpha")),
            ("kind", t("work")),
            ("slot", Integer(2)),
            ("model_account", t("work-acct")),
            ("pin", t("abc123")),
            ("spindrift_version", t("1.2.3")),
            ("configuration_revision", t("rev9")),
            ("state", t("ended")),
            ("not_started_why", Null),
            ("not_started_error", Null),
            ("started_at", t("2026-01-02T03:00:00Z")), // child-adopted's startedAt
            ("claimed_at", Null),
            ("ended_at", t("2026-01-02T03:05:55Z")),
            ("seconds", Integer(355)),
            ("issue", t("#12")),
            ("record_id", Null),
            ("exit", t("exited")),
            ("code", Integer(0)),
            ("signal", Null),
            ("reason", t("done")),
            ("time_limit_seconds", Integer(600)),
            ("stopped_on_request", Integer(1)),
            ("outcome", t("landed")),
            ("note", t("a note")),
            ("why", t("because")),
            ("recover", t("released")),
            ("pr_url", t(url)),
            ("pr_merged_at", Null),
            ("child_log", t("/log/7")),
            ("pass_logs", t("[]")),
            ("limit_waits", Integer(0)),
            ("adopted", Integer(1)), // child-adopted
            ("ended_by", t("katabatic")),
        ],
    );

    // A merge naming a Child with no row: running, with no kind or started_at.
    assert_row(
        &root,
        "child-e",
        &[
            ("id", t("child-e")),
            ("number", Integer(7)),
            ("project", t("alpha")),
            ("kind", Null),
            ("slot", Integer(2)),
            ("model_account", Null),
            ("pin", Null),
            ("spindrift_version", Null),
            ("configuration_revision", Null),
            ("state", t("running")),
            ("not_started_why", Null),
            ("not_started_error", Null),
            ("started_at", Null),
            ("claimed_at", Null),
            ("ended_at", Null),
            ("seconds", Null),
            ("issue", t("#99")),
            ("record_id", Null),
            ("exit", Null),
            ("code", Null),
            ("signal", Null),
            ("reason", Null),
            ("time_limit_seconds", Null),
            ("stopped_on_request", Null),
            ("outcome", Null),
            ("note", Null),
            ("why", Null),
            ("recover", Null),
            ("pr_url", t(url)),
            ("pr_merged_at", t("2026-01-02T03:05:56Z")),
            ("child_log", Null),
            ("pass_logs", t("[]")),
            ("limit_waits", Integer(0)),
            ("adopted", Integer(0)),
            ("ended_by", Null),
        ],
    );

    // Each leftover kind closes a running row alike; the issue, which a start never sets, stays NULL.
    for (i, kind) in ["gone", "asked", "ended"].into_iter().enumerate() {
        let id = format!("child-l-{kind}");
        assert_row(
            &root,
            &id,
            &[
                ("id", t(&id)),
                ("number", Integer(7)),
                ("project", t("alpha")),
                ("kind", t("work")),
                ("slot", Integer(2)),
                ("model_account", Null),
                ("pin", t("abc123")),
                ("spindrift_version", t("1.2.3")),
                ("configuration_revision", t("rev9")),
                ("state", t("ended")),
                ("not_started_why", Null),
                ("not_started_error", Null),
                ("started_at", t(&format!("2026-01-02T03:06:{:02}Z", 5 + i))),
                ("claimed_at", Null),
                ("ended_at", t(&format!("2026-01-02T03:06:{:02}Z", 15 + i))),
                ("seconds", Integer(10)),
                ("issue", Null),
                ("record_id", Null),
                ("exit", Null),
                ("code", Null),
                ("signal", Null),
                ("reason", Null),
                ("time_limit_seconds", Null),
                ("stopped_on_request", Null),
                ("outcome", Null),
                ("note", Null),
                ("why", Null),
                ("recover", Null),
                ("pr_url", Null),
                ("pr_merged_at", Null),
                ("child_log", t("/log/7")),
                ("pass_logs", t("[]")),
                ("limit_waits", Integer(0)),
                ("adopted", Integer(0)),
                ("ended_by", t("leftover")),
            ],
        );
    }
    let _ = fs::remove_dir_all(&root);
}

fn waiting_on_ci(child_id: Option<&str>, pr_url: &str) -> Event {
    Event::WaitingOnCi {
        project: "alpha".into(),
        slot: 2,
        child: 7,
        child_id: child_id.map(str::to_owned),
        issue: "42".into(),
        pr_url: pr_url.into(),
        run_url: None,
    }
}

#[test]
fn a_running_child_that_waited_on_ci_has_that_pr() {
    let root = scratch("waiting-on-ci-pr");
    let mut writer = Writer::new(&root, Stdout::default()).unwrap();
    writer
        .write_as("e1", at(), &started(Some("child-a")))
        .unwrap();
    writer
        .write_as(
            "e2",
            at(),
            &waiting_on_ci(Some("child-a"), "https://example.test/pr/1"),
        )
        .unwrap();
    writer
        .write_as(
            "e3",
            at(),
            &waiting_on_ci(Some("child-a"), "https://example.test/pr/2"),
        )
        .unwrap();

    assert_eq!(
        child::<Option<String>>(&root, "child-a", "pr_url").as_deref(),
        Some("https://example.test/pr/1")
    );
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn a_child_ended_with_no_pr_keeps_the_pr_its_pr_merged_named() {
    let root = scratch("ended-keeps-merged-pr");
    let mut writer = Writer::new(&root, Stdout::default()).unwrap();
    // Only a `pr-merged` that creates the row records its PR, so it comes first.
    let mut merged = pr_merged(Some("child-a"), "alpha", "#12");
    if let Event::PrMerged { pr_url, .. } = &mut merged {
        *pr_url = Some("https://example.test/pr/merged".into());
    }
    writer.write_as("e1", at(), &merged).unwrap();
    writer
        .write_as("e2", after(2), &ended_on("alpha", "child-a", None))
        .unwrap();

    assert_eq!(
        child::<Option<String>>(&root, "child-a", "pr_url").as_deref(),
        Some("https://example.test/pr/merged")
    );
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn a_waiting_on_ci_that_names_no_child_changes_no_row() {
    let root = scratch("waiting-on-ci-unnamed");
    let mut writer = Writer::new(&root, Stdout::default()).unwrap();
    writer
        .write_as(
            "e1",
            at(),
            &waiting_on_ci(None, "https://example.test/pr/1"),
        )
        .unwrap();

    let count: i64 = read_only(&root)
        .query_row("SELECT COUNT(*) FROM children", [], |r| r.get(0))
        .unwrap();
    assert_eq!(count, 0);
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn a_waiting_on_ci_before_any_row_makes_a_running_child_with_that_pr() {
    let root = scratch("waiting-on-ci-first");
    let mut writer = Writer::new(&root, Stdout::default()).unwrap();
    writer
        .write_as(
            "e1",
            at(),
            &waiting_on_ci(Some("child-a"), "https://example.test/pr/1"),
        )
        .unwrap();

    assert_eq!(child::<String>(&root, "child-a", "state"), "running");
    assert_eq!(
        child::<Option<String>>(&root, "child-a", "started_at"),
        None
    );
    assert_eq!(
        child::<Option<String>>(&root, "child-a", "pr_url").as_deref(),
        Some("https://example.test/pr/1")
    );
    let _ = fs::remove_dir_all(&root);
}

fn started_recover(child_id: &str) -> Event {
    let mut event = started(Some(child_id));
    if let Event::ChildStarted { kind, .. } = &mut event {
        *kind = "recover".into();
    }
    event
}

fn waiting_on_ci_for(child_id: &str, issue: &str, pr_url: &str) -> Event {
    let mut event = waiting_on_ci(Some(child_id), pr_url);
    if let Event::WaitingOnCi { issue: i, .. } = &mut event {
        *i = issue.into();
    }
    event
}

#[test]
fn a_recover_child_that_waited_on_ci_keeps_that_pr_when_it_ends_with_none() {
    let root = scratch("recover-ci-pr");
    let mut writer = Writer::new(&root, Stdout::default()).unwrap();
    writer
        .write_as("e1", at(), &started_recover("child-a"))
        .unwrap();
    writer
        .write_as(
            "e2",
            after(1),
            &waiting_on_ci_for("child-a", "#12", "https://example.test/pr/9"),
        )
        .unwrap();
    writer
        .write_as("e3", after(2), &ended_on("alpha", "child-a", None))
        .unwrap();

    assert_eq!(
        child::<Option<String>>(&root, "child-a", "pr_url").as_deref(),
        Some("https://example.test/pr/9")
    );
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn the_pr_a_child_ended_with_wins_over_the_one_it_waited_on_in_either_order() {
    let ci = |child_id: &str| waiting_on_ci_for(child_id, "#12", "https://example.test/pr/9");
    let root = scratch("ended-pr-beats-ci-pr");
    let mut writer = Writer::new(&root, Stdout::default()).unwrap();
    for id in ["child-a", "child-b"] {
        writer.write_as(id, at(), &started(Some(id))).unwrap();
    }
    let end = ended_on("alpha", "child-a", Some("https://example.test/pr/10"));
    writer.write_as("a1", after(1), &ci("child-a")).unwrap();
    writer.write_as("a2", after(2), &end).unwrap();
    let end = ended_on("alpha", "child-b", Some("https://example.test/pr/10"));
    writer.write_as("b1", after(1), &end).unwrap();
    writer.write_as("b2", after(2), &ci("child-b")).unwrap();

    for id in ["child-a", "child-b"] {
        assert_eq!(
            child::<Option<String>>(&root, id, "pr_url").as_deref(),
            Some("https://example.test/pr/10"),
            "{id}"
        );
    }
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn a_late_pr_merged_skips_a_recover_child_that_only_waited_on_the_pr() {
    let root = scratch("late-pr-merged-skips-recover");
    let mut writer = Writer::new(&root, Stdout::default()).unwrap();
    let pr = "https://example.test/pr/9";
    writer
        .write_as("s1", at(), &started(Some("child-a")))
        .unwrap();
    writer
        .write_as("e1", after(1), &ended_on("alpha", "child-a", Some(pr)))
        .unwrap();
    writer
        .write_as("s2", after(2), &started_recover("child-b"))
        .unwrap();
    writer
        .write_as("w2", after(3), &waiting_on_ci_for("child-b", "#12", pr))
        .unwrap();
    writer
        .write_as("e2", after(4), &ended_on("alpha", "child-b", None))
        .unwrap();
    writer
        .write_as("late", after(100), &pr_merged(None, "alpha", "#12"))
        .unwrap();

    let merged = |id| child::<Option<String>>(&root, id, "pr_merged_at");
    assert!(merged("child-a").is_some());
    assert_eq!(merged("child-b"), None);
    assert_eq!(
        child::<Option<String>>(&root, "child-b", "pr_url").as_deref(),
        Some(pr)
    );
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn opening_an_older_database_gives_a_child_the_pr_it_waited_on_ci_for() {
    let root = scratch("migrate-ci-pr");
    {
        Writer::new(&root, Stdout::default())
            .unwrap()
            .write_as("seed", at(), &Event::Stopping)
            .unwrap();
        // Back to the layout before `ci_pr_url`, holding Children as that version recorded them.
        let old = Connection::open(root.join("katabatic.db")).unwrap();
        old.execute_batch(
            "DROP VIEW children_v1;
            DROP VIEW children_v2;
            ALTER TABLE children DROP COLUMN ci_pr_url;
            ALTER TABLE children DROP COLUMN source;
            PRAGMA user_version = 3;
            INSERT INTO children (id, state) VALUES ('waited', 'ended'), ('merged', 'ended'),
                ('never', 'ended');
            UPDATE children SET pr_url = 'https://example.test/pull/9' WHERE id = 'merged';
            INSERT INTO events (id, at, kind, child_id, event) VALUES
                ('w2', '2026-01-02T00:00:00Z', 'waiting-on-ci', 'waited',
                 '{\"event\":\"waiting-on-ci\",\"prUrl\":\"https://example.test/pull/2\"}'),
                ('w1', '2026-01-01T00:00:00Z', 'waiting-on-ci', 'waited',
                 '{\"event\":\"waiting-on-ci\",\"prUrl\":\"https://example.test/pull/1\"}'),
                ('m1', '2026-01-01T00:00:00Z', 'waiting-on-ci', 'merged',
                 '{\"event\":\"waiting-on-ci\",\"prUrl\":\"https://example.test/pull/3\"}');",
        )
        .unwrap();
    }
    Writer::new(&root, Stdout::default())
        .unwrap()
        .write_as("after", at(), &Event::Stopping)
        .unwrap();

    let pr = |id| child::<Option<String>>(&root, id, "pr_url");
    assert_eq!(pr("waited").as_deref(), Some("https://example.test/pull/1"));
    assert_eq!(pr("merged").as_deref(), Some("https://example.test/pull/9"));
    assert_eq!(pr("never"), None);
    let _ = fs::remove_dir_all(&root);
}
