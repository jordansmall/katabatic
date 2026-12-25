use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use katabatic::pauses::{self, Found, Pause};
use katabatic::requests::Origin;

static COUNTER: AtomicU64 = AtomicU64::new(0);

fn scratch() -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!(
        "katabatic-pauses-{}-{}-{nanos}",
        std::process::id(),
        COUNTER.fetch_add(1, Ordering::Relaxed)
    ));
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn at(secs: u64) -> SystemTime {
    UNIX_EPOCH + Duration::from_secs(1_800_000_000 + secs)
}

fn pause(ends: u64) -> Pause {
    Pause {
        made: at(0),
        origin: Origin::Cli {
            user: "alice".to_string(),
        },
        ends: at(ends),
    }
}

#[test]
fn a_written_pause_reads_back() {
    let root = scratch();
    pauses::write(&root, "alpha", &pause(3600)).unwrap();
    assert_eq!(
        pauses::read(&root, "alpha"),
        Some(Found::Known(pause(3600)))
    );
}

#[test]
fn removing_a_pause_removes_it_and_removing_again_is_fine() {
    let root = scratch();
    pauses::write(&root, "alpha", &pause(3600)).unwrap();
    assert!(pauses::remove(&root, "alpha").unwrap());
    assert_eq!(pauses::read(&root, "alpha"), None);
    assert!(!pauses::remove(&root, "alpha").unwrap());
}

#[test]
fn removing_where_no_project_directory_exists_is_fine() {
    let root = scratch();
    assert!(!pauses::remove(&root, "alpha").unwrap());
    assert!(!root.join("projects").exists());
}

#[test]
fn pausing_again_replaces_the_end() {
    let root = scratch();
    pauses::write(&root, "alpha", &pause(3600)).unwrap();
    pauses::write(&root, "alpha", &pause(60)).unwrap();
    assert_eq!(pauses::read(&root, "alpha"), Some(Found::Known(pause(60))));
}

#[test]
fn an_unknown_schema_is_honoured_to_the_end_it_can_read() {
    let root = scratch();
    pauses::write(&root, "alpha", &pause(3600)).unwrap();
    fs::write(
        pauses::path(&root, "alpha"),
        r#"{"schema": 99, "ends": "2027-01-15T08:00:00Z", "reason": {"new": true}}"#,
    )
    .unwrap();
    let found = pauses::read(&root, "alpha").unwrap();
    assert_eq!(
        found,
        Found::Partial {
            ends: UNIX_EPOCH + Duration::from_secs(1_800_000_000)
        }
    );
    assert_eq!(
        found.ends(),
        UNIX_EPOCH + Duration::from_secs(1_800_000_000)
    );
}

#[test]
fn an_unknown_schema_with_no_readable_end_is_ignored() {
    let root = scratch();
    pauses::write(&root, "alpha", &pause(3600)).unwrap();
    for body in [
        r#"{"schema": 99}"#,
        r#"{"schema": 99, "ends": 5}"#,
        r#"{"schema": 99, "ends": "tomorrow"}"#,
    ] {
        fs::write(pauses::path(&root, "alpha"), body).unwrap();
        assert_eq!(pauses::read(&root, "alpha"), None, "{body}");
    }
}

#[test]
fn a_file_that_is_not_a_pause_is_ignored() {
    let root = scratch();
    pauses::write(&root, "alpha", &pause(3600)).unwrap();
    for body in ["", "not json", "[]", "null", "\u{0}\u{1}"] {
        fs::write(pauses::path(&root, "alpha"), body).unwrap();
        assert_eq!(pauses::read(&root, "alpha"), None, "{body:?}");
    }
    fs::write(pauses::path(&root, "alpha"), [0xff, 0xfe]).unwrap();
    assert_eq!(pauses::read(&root, "alpha"), None);
}

#[test]
fn a_known_schema_with_a_damaged_field_is_still_honoured_to_its_end() {
    let root = scratch();
    pauses::write(&root, "alpha", &pause(3600)).unwrap();
    fs::write(
        pauses::path(&root, "alpha"),
        r#"{"schema": 1, "made": "never", "origin": {"via": "cli", "user": "a"}, "ends": "2027-01-15T08:00:00Z"}"#,
    )
    .unwrap();
    assert!(matches!(
        pauses::read(&root, "alpha"),
        Some(Found::Partial { .. })
    ));
}

#[test]
fn a_pause_never_made_reads_as_none() {
    let root = scratch();
    assert_eq!(pauses::read(&root, "alpha"), None);
}

#[test]
fn writing_into_a_fresh_state_root_leaves_a_stamped_directory() {
    let root = scratch();
    let file = pauses::write(&root, "alpha", &pause(3600)).unwrap();
    let directory = file.parent().unwrap();
    assert_eq!(directory, root.join("projects").join("alpha"));
    assert!(directory.join("katabatic-stamp.json").is_file());
}

#[test]
fn writing_into_an_existing_unstamped_directory_leaves_it_unstamped() {
    let root = scratch();
    let directory = root.join("projects").join("alpha");
    fs::create_dir_all(&directory).unwrap();
    pauses::write(&root, "alpha", &pause(3600)).unwrap();
    assert!(!directory.join("katabatic-stamp.json").exists());
}

#[test]
fn a_write_leaves_no_temporary_file_behind() {
    let root = scratch();
    let file = pauses::write(&root, "alpha", &pause(3600)).unwrap();
    let mut names: Vec<_> = fs::read_dir(file.parent().unwrap())
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .collect();
    names.sort();
    assert_eq!(names, ["katabatic-stamp.json", "pause.json"]);
}

fn fixture() -> katabatic::description::Description {
    katabatic::description::read(
        &PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/description.json"),
    )
    .unwrap()
}

#[test]
fn a_pause_defaults_to_the_longest_and_writes_it() {
    let (root, description) = (scratch(), fixture());
    let origin = Origin::Cli {
        user: "alice".into(),
    };
    let made = pauses::pause(
        &root,
        &description,
        "demo",
        None,
        origin,
        at(0) + Duration::from_millis(900),
    )
    .unwrap();
    assert_eq!(made.made, at(0));
    assert_eq!(made.ends, at(0) + description.host_settings.pause_longest);
    assert_eq!(pauses::read(&root, "demo"), Some(Found::Known(made)));
}

#[test]
fn a_pause_longer_than_the_longest_or_for_an_undeclared_project_is_refused() {
    let (root, description) = (scratch(), fixture());
    let origin = Origin::Cli {
        user: "alice".into(),
    };
    let longest = description.host_settings.pause_longest;
    let too_long = pauses::pause(
        &root,
        &description,
        "demo",
        Some(longest + Duration::from_secs(1)),
        origin.clone(),
        at(0),
    );
    assert!(matches!(too_long, Err(pauses::Refused::TooLong { .. })));
    let undeclared = pauses::pause(&root, &description, "nope", None, origin, at(0));
    assert!(matches!(
        undeclared,
        Err(pauses::Refused::Undeclared { .. })
    ));
    assert_eq!(pauses::read(&root, "demo"), None);
    assert!(matches!(
        pauses::resume(&root, &description, "nope"),
        Err(pauses::Refused::Undeclared { .. })
    ));
}

#[test]
fn a_pause_whose_end_cannot_be_represented_is_refused_not_a_panic() {
    let (root, mut description) = (scratch(), fixture());
    description.host_settings.pause_longest = Duration::MAX;
    let origin = Origin::Cli {
        user: "alice".into(),
    };
    for length in [None, Some(Duration::MAX)] {
        let refused = pauses::pause(&root, &description, "demo", length, origin.clone(), at(0));
        assert!(matches!(refused, Err(pauses::Refused::EndsTooFar { .. })));
    }
    assert_eq!(pauses::read(&root, "demo"), None);
}
