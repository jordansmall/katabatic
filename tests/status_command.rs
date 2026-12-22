//! `katabatic status --json` run as a separate process against a State root, asserting only on
//! its exit code, stdout and stderr, and on what it leaves on disk.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::Value;

static COUNTER: AtomicU64 = AtomicU64::new(0);

fn scratch(label: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!(
        "katabatic-status-command-{label}-{}-{}-{nanos}",
        std::process::id(),
        COUNTER.fetch_add(1, Ordering::Relaxed)
    ));
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn fixture_status() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/status/status.json")
}

/// A State root holding only the committed status fixture.
fn root_with_status(label: &str) -> PathBuf {
    let root = scratch(label);
    fs::copy(fixture_status(), root.join("status.json")).unwrap();
    root
}

fn status_json(root: &Path) -> Output {
    Command::new(env!("CARGO_BIN_EXE_katabatic"))
        .env_clear()
        .args(["status", "--json", "--state-root"])
        .arg(root)
        .output()
        .unwrap()
}

#[test]
fn with_no_lock_holder_the_json_is_the_status_file_plus_two_facts() {
    let root = root_with_status("idle");
    let output = status_json(&root);
    assert!(output.status.success(), "{output:?}");

    let document: Value = serde_json::from_slice(&output.stdout).unwrap();
    let keys: Vec<&String> = document.as_object().unwrap().keys().collect();
    assert_eq!(keys, ["ageSeconds", "running", "schema", "status"]);
    assert_eq!(document["schema"], 1);
    assert_eq!(document["running"], false);
    let file: Value =
        serde_json::from_str(&fs::read_to_string(root.join("status.json")).unwrap()).unwrap();
    assert_eq!(document["status"], file);
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn the_age_is_the_time_since_the_status_was_written() {
    // The fixture's `at`: 2026-01-02T03:04:05Z
    let at = 1_767_323_045;
    let root = root_with_status("age");
    let secs = |time: SystemTime| time.duration_since(UNIX_EPOCH).unwrap().as_secs();
    let before = secs(SystemTime::now());
    let output = status_json(&root);
    let after = secs(SystemTime::now());
    assert!(output.status.success(), "{output:?}");

    let document: Value = serde_json::from_slice(&output.stdout).unwrap();
    let age = document["ageSeconds"].as_u64().unwrap();
    assert!((before - at..=after - at).contains(&age), "{age}");
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn the_schema_marker_comes_first_in_the_text() {
    let root = root_with_status("order");
    let output = status_json(&root);
    let text = String::from_utf8(output.stdout).unwrap();
    let keys: Vec<&str> = text
        .lines()
        .filter(|line| line.starts_with("  \""))
        .map(|line| line.trim_start().split('"').nth(1).unwrap())
        .collect();
    assert_eq!(keys, ["schema", "running", "ageSeconds", "status"]);
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn a_katabatic_holding_the_lock_is_reported_as_running() {
    let root = root_with_status("held");
    let _lock = katabatic::lock::acquire(&root).unwrap();
    let output = status_json(&root);
    assert!(output.status.success(), "{output:?}");

    let document: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(document["running"], true);
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn with_no_status_file_it_says_so_and_fails() {
    let root = scratch("missing");
    let output = status_json(&root);
    assert!(!output.status.success(), "{output:?}");
    assert!(output.stdout.is_empty(), "{output:?}");
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert!(stderr.contains("no status file"), "{stderr}");
    assert!(
        stderr.contains(root.join("status.json").to_str().unwrap()),
        "{stderr}"
    );
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn a_state_root_that_does_not_exist_is_not_created() {
    let root = scratch("absent").join("not-there");
    let output = status_json(&root);
    assert!(!output.status.success(), "{output:?}");
    assert!(!root.exists());
}

#[test]
fn reading_the_status_leaves_the_state_root_as_it_was() {
    let root = root_with_status("untouched");
    let listing = |root: &Path| -> Vec<(String, u64)> {
        let mut found: Vec<_> = fs::read_dir(root)
            .unwrap()
            .map(|entry| {
                let entry = entry.unwrap();
                (
                    entry.file_name().to_string_lossy().into_owned(),
                    entry.metadata().unwrap().len(),
                )
            })
            .collect();
        found.sort();
        found
    };
    let before = listing(&root);
    let output = status_json(&root);
    assert!(output.status.success(), "{output:?}");
    assert_eq!(listing(&root), before);
    assert!(!root.join("katabatic.lock").exists());
    let _ = fs::remove_dir_all(&root);
}
