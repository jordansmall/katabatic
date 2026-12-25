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
