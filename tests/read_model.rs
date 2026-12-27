//! The read model is how Katabatic's readers see the Events database: read-only, and honest
//! about why there is nothing to show.

use std::fs;
use std::path::PathBuf;

use katabatic::events_database::FILE_NAME;
use katabatic::read_model::{self, Unavailable};
use rusqlite::Connection;

fn scratch(name: &str) -> PathBuf {
    let root = std::env::temp_dir().join(format!(
        "katabatic-read-model-{name}-{}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(&root).unwrap();
    root
}

#[test]
fn a_state_root_without_an_events_database_is_missing() {
    let root = scratch("missing");

    let opened = read_model::open(&root);

    assert_eq!(opened.err(), Some(Unavailable::Missing));
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn a_directory_where_the_events_database_goes_is_unopenable() {
    let root = scratch("unopenable");
    fs::create_dir(root.join(FILE_NAME)).unwrap();

    let opened = read_model::open(&root);

    match opened.err() {
        Some(Unavailable::Unopenable(why)) => assert!(!why.is_empty(), "keeps why it failed"),
        other => panic!("expected Unopenable, got {other:?}"),
    }
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn an_events_database_without_the_views_has_no_views() {
    let root = scratch("no-views");
    Connection::open(root.join(FILE_NAME))
        .unwrap()
        .execute_batch("CREATE TABLE unrelated (x INTEGER);")
        .unwrap();

    let opened = read_model::open(&root);

    assert_eq!(opened.err(), Some(Unavailable::NoViews));
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn a_read_that_fails_after_opening_is_unreadable() {
    let root = scratch("unreadable");
    // Opening only counts the views, so views over a dropped table open fine and fail on read.
    Connection::open(root.join(FILE_NAME))
        .unwrap()
        .execute_batch(
            "CREATE TABLE source (id TEXT);
             CREATE VIEW events_v1 AS SELECT id FROM source;
             CREATE VIEW children_v1 AS SELECT id FROM source;
             DROP TABLE source;",
        )
        .unwrap();
    let model = read_model::open(&root).expect("both views exist, so it opens");

    let read = model.has_event("any");

    assert!(
        matches!(read, Err(Unavailable::Unreadable(_))),
        "expected Unreadable, got {read:?}"
    );
    let _ = fs::remove_dir_all(&root);
}
