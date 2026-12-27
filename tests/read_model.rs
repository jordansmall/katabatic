//! The read model is how Katabatic's readers see the Events database: read-only, and honest
//! about why there is nothing to show.

use std::fs;
use std::path::PathBuf;

use katabatic::read_model::{self, Unavailable};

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
}
