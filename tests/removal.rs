use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use katabatic::child_record::{self, Record, Token};
use katabatic::removal::{self, Removal};

static COUNTER: AtomicU64 = AtomicU64::new(0);

const DAY: u64 = 86_400;

fn scratch(label: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!(
        "katabatic-removal-{label}-{}-{}-{nanos}",
        std::process::id(),
        COUNTER.fetch_add(1, Ordering::Relaxed)
    ));
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn now() -> SystemTime {
    UNIX_EPOCH + Duration::from_secs(1_800_000_000)
}

/// Writes `path` (and its directory), last modified `days` days before [`now`].
fn file(path: &Path, days: u64) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, "x").unwrap();
    let file = fs::File::options().write(true).open(path).unwrap();
    file.set_modified(now() - Duration::from_secs(days * DAY))
        .unwrap();
}

fn removal(logs: Option<u64>, events: Option<u64>) -> Removal {
    Removal {
        logs: logs.map(|d| Duration::from_secs(d * DAY)),
        events: events.map(|d| Duration::from_secs(d * DAY)),
        children: None,
        projects: vec!["alpha".into()],
    }
}

fn project_dir(root: &Path, name: &str) -> PathBuf {
    root.join("projects").join(name)
}

#[test]
fn nothing_is_removed_by_default() {
    let root = scratch("default");
    let log = project_dir(&root, "alpha").join("katabatic-child-1-1.log");
    let events = root.join("events").join("2020-01-01.jsonl");
    file(&log, 1000);
    file(&events, 1000);

    let failed = removal::run(&root, now(), &removal(None, None));

    assert!(failed.is_empty());
    assert!(log.exists());
    assert!(events.exists());
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn logs_older_than_the_age_are_removed_and_newer_ones_kept() {
    let root = scratch("logs");
    let dir = project_dir(&root, "alpha");
    for prefix in [
        "katabatic-child",
        "katabatic-demand",
        "katabatic-late-merge-sweep",
        "katabatic-box-build",
        "katabatic-runtime-check",
    ] {
        file(&dir.join(format!("{prefix}-1700000000000000000-0.log")), 61);
        file(&dir.join(format!("{prefix}-1700000000000000001-1.log")), 59);
    }

    let failed = removal::run(&root, now(), &removal(Some(60), None));

    assert!(failed.is_empty());
    for prefix in [
        "katabatic-child",
        "katabatic-demand",
        "katabatic-late-merge-sweep",
        "katabatic-box-build",
        "katabatic-runtime-check",
    ] {
        assert!(
            !dir.join(format!("{prefix}-1700000000000000000-0.log"))
                .exists(),
            "{prefix}"
        );
        assert!(
            dir.join(format!("{prefix}-1700000000000000001-1.log"))
                .exists(),
            "{prefix}"
        );
    }
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn removing_events_never_touches_the_events_directory() {
    let root = scratch("events");
    let old = root.join("events").join("2020-01-01.jsonl");
    file(&old, 1000);

    let failed = removal::run(&root, now(), &removal(None, Some(120)));

    assert!(failed.is_empty());
    assert!(old.exists());
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn the_log_of_a_running_child_is_kept_however_old() {
    let root = scratch("running");
    let dir = project_dir(&root, "alpha");
    let live = dir.join("katabatic-child-1700000000000000002-2.log");
    let dead = dir.join("katabatic-child-1700000000000000003-3.log");
    file(&live, 500);
    file(&dead, 500);
    // Another Project's Child with the same log name does not protect this one's.
    let other = project_dir(&root, "beta").join("katabatic-child-1700000000000000002-2.log");
    file(&other, 500);
    child_record::write(
        &root,
        &Record {
            id: 1,
            child_id: None,
            project: "alpha".into(),
            kind: "work".into(),
            slot: 0,
            build: "/builds/one".into(),
            launcher_pid: 4242,
            launcher_token: Token(99),
            started_at: 1_700_000_000,
            claimed: false,
            issue: None,
            source: None,
            log: live.clone(),
            pin: "abc123".into(),
            spindrift_version: "1.2.3".into(),
            model_acct: None,
            configuration_revision: None,
            crossing: None,
        },
    )
    .unwrap();
    let mut both = removal(Some(60), None);
    both.projects.push("beta".into());

    removal::run(&root, now(), &both);

    assert!(live.exists());
    assert!(!dead.exists());
    assert!(!other.exists());
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn no_log_is_removed_while_a_child_record_cannot_be_read() {
    let root = scratch("unreadable-record");
    let log = project_dir(&root, "alpha").join("katabatic-child-1700000000000000002-2.log");
    let events = root.join("events").join("2020-01-01.jsonl");
    file(&log, 500);
    file(&events, 500);
    let records = root.join("children");
    fs::create_dir_all(&records).unwrap();
    fs::write(records.join("1.json"), "{ not json").unwrap();

    removal::run(&root, now(), &removal(Some(60), Some(60)));

    assert!(log.exists());
    assert!(events.exists());
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn files_that_are_not_katabatics_logs_are_untouched() {
    let root = scratch("untouched");
    let dir = project_dir(&root, "alpha");
    let kept = [
        dir.join("katabatic-stamp.json"),
        dir.join("katabatic-demand-old.log"),
        dir.join("pass-1.log"),
        dir.join("katabatic-child-1-1.txt"),
        dir.join("trace").join("katabatic-child-1-1.log"),
        project_dir(&root, "stranger").join("katabatic-child-1-1.log"),
        root.join("events").join("2020-01-01.jsonl"),
        root.join("events").join("notes.txt"),
        root.join("events").join("2026-01-01.jsonl.bak"),
        root.join("katabatic-child-1-1.log"),
    ];
    for path in &kept {
        file(path, 1000);
    }

    let failed = removal::run(&root, now(), &removal(Some(60), Some(120)));

    assert!(failed.is_empty());
    for path in &kept {
        assert!(path.exists(), "{}", path.display());
    }
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn a_file_modified_in_the_future_is_not_old() {
    let root = scratch("future");
    let log = project_dir(&root, "alpha").join("katabatic-child-1-1.log");
    file(&log, 0);
    fs::File::options()
        .write(true)
        .open(&log)
        .unwrap()
        .set_modified(now() + Duration::from_secs(DAY))
        .unwrap();

    removal::run(&root, now(), &removal(Some(0), None));

    assert!(log.exists());
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn a_removal_of_a_description_covers_its_disabled_projects() {
    let root = scratch("disabled");
    let path = root.join("description.json");
    let mut text: serde_json::Value =
        serde_json::from_str(&fs::read_to_string("tests/fixtures/description.json").unwrap())
            .unwrap();
    text["projects"]["off"] = serde_json::json!({ "enabled": false });
    fs::write(&path, text.to_string()).unwrap();
    let description = katabatic::description::read(&path).unwrap();
    let off = project_dir(&root, "off").join("katabatic-child-1-1.log");
    let demo = project_dir(&root, "demo").join("katabatic-child-1-1.log");
    let young = project_dir(&root, "off").join("katabatic-child-2-1.log");
    file(&off, 1000);
    file(&demo, 1000);
    file(&young, 1);

    let failed = removal::run(&root, now(), &Removal::of(&description));

    assert!(failed.is_empty());
    assert!(!off.exists());
    assert!(!demo.exists());
    assert!(young.exists());
    let _ = fs::remove_dir_all(&root);
}
