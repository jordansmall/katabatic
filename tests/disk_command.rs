//! `katabatic disk --json` run as a separate process against a State root, asserting only on its
//! exit code, stdout and stderr, and on what it leaves on disk.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::{Value, json};

static COUNTER: AtomicU64 = AtomicU64::new(0);

fn scratch(label: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!(
        "katabatic-disk-command-{label}-{}-{}-{nanos}",
        std::process::id(),
        COUNTER.fetch_add(1, Ordering::Relaxed)
    ));
    fs::create_dir_all(&dir).unwrap();
    dir
}

/// A build whose description is the committed fixture (one enabled Project, `demo`) plus a
/// disabled Project `off`.
fn build(label: &str) -> PathBuf {
    let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/description.json");
    let mut text: Value = serde_json::from_slice(&fs::read(fixture).unwrap()).unwrap();
    text["projects"]["off"] = json!({ "enabled": false });
    let path = scratch(label).join("description.json");
    fs::write(&path, text.to_string()).unwrap();
    path
}

fn write(path: &Path, bytes: usize) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, vec![b'x'; bytes]).unwrap();
}

fn disk(description: &Path, root: &Path) -> Output {
    Command::new(env!("CARGO_BIN_EXE_katabatic"))
        .env_clear()
        .arg("--description")
        .arg(description)
        .args(["disk", "--json", "--state-root"])
        .arg(root)
        .output()
        .unwrap()
}

#[test]
fn sizes_are_split_between_katabatic_and_spindrift_per_project_with_events_and_leftovers() {
    let description = build("sizes");
    let root = scratch("sizes");
    let demo = root.join("projects/demo");
    write(&demo.join("katabatic-child-1-0.log"), 10);
    write(&demo.join("katabatic-stamp.json"), 5);
    write(&demo.join("pass-1.log"), 100);
    write(&demo.join(".spindrift/db/state"), 1000);
    write(&root.join("projects/gone/old.log"), 7);
    write(&root.join("projects/gone/sub/more"), 3);
    write(&root.join("events/2026-01-02.jsonl"), 20);
    write(&root.join("events/2026-01-03.jsonl"), 30);

    let output = disk(&description, &root);
    assert!(output.status.success(), "{output:?}");

    let report: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(
        report,
        json!({
            "schema": 1,
            "projects": [
                { "name": "demo", "katabaticBytes": 15, "spindriftBytes": 1100 },
                { "name": "off", "katabaticBytes": 0, "spindriftBytes": 0 },
            ],
            "eventsBytes": 50,
            "leftovers": [{ "name": "gone", "bytes": 10 }],
        })
    );
}

/// Every path under `root` with its kind and, for files, its contents.
fn snapshot(root: &Path) -> Vec<(PathBuf, String)> {
    fn walk(path: &Path, found: &mut Vec<(PathBuf, String)>) {
        let metadata = fs::symlink_metadata(path).unwrap();
        let what = if metadata.is_dir() {
            "dir".to_string()
        } else if metadata.is_file() {
            format!("file {:?}", fs::read(path).unwrap())
        } else {
            format!("other {:?}", fs::read_link(path).unwrap())
        };
        found.push((path.to_path_buf(), what));
        if metadata.is_dir() {
            let mut children: Vec<_> = fs::read_dir(path)
                .unwrap()
                .map(|e| e.unwrap().path())
                .collect();
            children.sort();
            for child in children {
                walk(&child, found);
            }
        }
    }
    let mut found = Vec::new();
    walk(root, &mut found);
    found
}

#[test]
fn measuring_leaves_the_state_root_as_it_was() {
    let description = build("untouched");
    let root = scratch("untouched");
    write(&root.join("projects/demo/katabatic-child-1-0.log"), 10);
    write(&root.join("projects/demo/pass-1.log"), 100);
    write(&root.join("projects/gone/old.log"), 7);
    write(&root.join("events/2026-01-02.jsonl"), 20);
    let before = snapshot(&root);

    let output = disk(&description, &root);
    assert!(output.status.success(), "{output:?}");

    assert_eq!(snapshot(&root), before);
    assert!(!root.join("katabatic.lock").exists());
}

#[test]
fn a_disabled_projects_directory_is_not_a_leftover() {
    let description = build("disabled");
    let root = scratch("disabled");
    write(&root.join("projects/off/pass-1.log"), 40);

    let output = disk(&description, &root);
    assert!(output.status.success(), "{output:?}");

    let report: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(report["leftovers"], json!([]));
    assert_eq!(report["projects"][1]["name"], "off");
    assert_eq!(report["projects"][1]["spindriftBytes"], 40);
}

#[test]
fn a_state_root_that_does_not_exist_is_an_error_and_is_not_created() {
    let description = build("absent");
    let root = scratch("absent").join("not-there");

    let output = disk(&description, &root);

    assert_eq!(output.status.code(), Some(1), "{output:?}");
    assert!(output.stdout.is_empty(), "{output:?}");
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert!(stderr.starts_with("katabatic: no State root"), "{stderr}");
    assert!(!root.exists());
}

#[test]
fn a_state_root_that_is_a_regular_file_is_an_error_and_is_left_alone() {
    let description = build("file-root");
    let root = scratch("file-root").join("status.json");
    write(&root, 5);

    let output = disk(&description, &root);

    assert_eq!(output.status.code(), Some(1), "{output:?}");
    assert!(output.stdout.is_empty(), "{output:?}");
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert!(stderr.starts_with("katabatic: no State root"), "{stderr}");
    assert_eq!(std::fs::read(&root).unwrap().len(), 5);
}

#[test]
fn an_unreadable_directory_under_projects_is_an_error_and_prints_nothing_on_stdout() {
    use std::os::unix::fs::PermissionsExt;

    let description = build("unreadable");
    let root = scratch("unreadable");
    let locked = root.join("projects/gone/locked");
    write(&locked.join("inside"), 5);
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o000)).unwrap();

    // Root ignores directory permissions, so there is nothing to prove.
    if fs::read_dir(&locked).is_ok() {
        fs::set_permissions(&locked, fs::Permissions::from_mode(0o755)).unwrap();
        return;
    }
    let output = disk(&description, &root);
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o755)).unwrap();

    assert_eq!(output.status.code(), Some(1), "{output:?}");
    assert!(output.stdout.is_empty(), "{output:?}");
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert!(stderr.starts_with("katabatic: cannot measure "), "{stderr}");
    assert!(stderr.contains(&locked.display().to_string()), "{stderr}");
}

#[test]
fn a_symlink_is_not_followed() {
    let description = build("symlink");
    let root = scratch("symlink");
    let outside = scratch("outside");
    write(&outside.join("big"), 500);
    write(&root.join("projects/demo/pass-1.log"), 100);
    std::os::unix::fs::symlink(&outside, root.join("projects/demo/link")).unwrap();
    std::os::unix::fs::symlink(&outside, root.join("projects/linked")).unwrap();

    let output = disk(&description, &root);
    assert!(output.status.success(), "{output:?}");

    let report: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(report["projects"][0]["spindriftBytes"], 100);
    assert_eq!(report["leftovers"], json!([]));
}

#[test]
fn the_json_flag_may_follow_the_state_root() {
    let description = build("flags");
    let root = scratch("flags");
    let output = Command::new(env!("CARGO_BIN_EXE_katabatic"))
        .env_clear()
        .arg("--description")
        .arg(&description)
        .args(["disk", "--state-root"])
        .arg(&root)
        .arg("--json")
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
}

#[test]
fn without_json_it_prints_usage_and_exits_2() {
    let description = build("usage");
    let root = scratch("usage");
    let output = Command::new(env!("CARGO_BIN_EXE_katabatic"))
        .env_clear()
        .arg("--description")
        .arg(&description)
        .args(["disk", "--state-root"])
        .arg(&root)
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(2), "{output:?}");
    assert!(output.stdout.is_empty());
}

#[test]
fn an_invalid_description_fails_the_command() {
    let description = scratch("invalid").join("description.json");
    fs::write(&description, "not json").unwrap();
    let root = scratch("invalid-root");

    let output = disk(&description, &root);

    assert_eq!(output.status.code(), Some(1), "{output:?}");
    assert!(output.stdout.is_empty());
}
