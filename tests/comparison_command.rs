//! `katabatic compare`: the real binary run over the builder-produced descriptions committed in
//! `tests/fixtures/comparison-builds/`. Only its output is asserted on.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::{Value, json};

static COUNTER: AtomicU64 = AtomicU64::new(0);

fn scratch() -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!(
        "katabatic-compare-{}-{}-{nanos}",
        std::process::id(),
        COUNTER.fetch_add(1, Ordering::Relaxed)
    ));
    fs::create_dir_all(&dir).unwrap();
    dir
}

/// A build directory holding the named fixture as its `description.json`.
fn build(fixture: &str) -> PathBuf {
    let dir = scratch();
    let source = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/comparison-builds")
        .join(format!("{fixture}.json"));
    fs::copy(source, dir.join("description.json")).unwrap();
    dir
}

fn compare(old: &Path, new: &Path, flags: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_katabatic"))
        .env_clear()
        .arg("compare")
        .arg(old)
        .arg(new)
        .args(flags)
        .output()
        .unwrap()
}

/// The `--json` document of comparing two fixtures.
fn document(old: &str, new: &str) -> Value {
    let (old, new) = (build(old), build(new));
    let output = compare(&old, &new, &["--json"]);
    let _ = fs::remove_dir_all(&old);
    let _ = fs::remove_dir_all(&new);
    assert!(output.status.success(), "{output:?}");
    serde_json::from_slice(&output.stdout).unwrap()
}

#[test]
fn identical_builds_are_unchanged() {
    let document = document("base", "base");
    assert_eq!(document["schema"], 1);
    let projects = document["projects"].as_array().unwrap();
    assert_eq!(projects.len(), 1);
    let demo = &projects[0];
    assert_eq!(demo["name"], "demo");
    assert_eq!(demo["change"], "unchanged");
    assert_eq!(demo["pin"]["old"], demo["pin"]["new"]);
    assert_eq!(demo["host"], json!([]));
    assert_eq!(demo["box"], json!([]));
}

#[test]
fn a_pin_and_a_box_only_setting_change() {
    let document = document("base", "box-only");
    let demo = &document["projects"][0];
    assert_eq!(demo["change"], "changed");
    assert_eq!(
        demo["pin"],
        json!({
            "old": "0123456789abcdef0123456789abcdef01234567",
            "new": "89abcdef0123456789abcdef0123456789abcdef",
        })
    );
    assert_eq!(demo["host"], json!([]));
    assert_eq!(
        demo["box"],
        json!([{ "setting": "AUTO_LINT", "old": "", "new": "1" }])
    );
}

#[test]
fn a_setting_present_in_one_build_is_null_in_the_other() {
    let removed = document("base", "no-secrets-file");
    assert_eq!(
        removed["projects"][0]["host"],
        json!([{ "setting": "secretsFile", "old": "/srv/secrets/demo.env", "new": null }])
    );
    let added = document("no-secrets-file", "base");
    assert_eq!(
        added["projects"][0]["host"],
        json!([{ "setting": "secretsFile", "old": null, "new": "/srv/secrets/demo.env" }])
    );
}

#[test]
fn the_human_form_is_produced() {
    let (old, new) = (build("base"), build("changed"));
    let output = compare(&old, &new, &[]);
    let _ = fs::remove_dir_all(&old);
    let _ = fs::remove_dir_all(&new);
    assert!(output.status.success(), "{output:?}");
    assert!(!output.stdout.is_empty());
}

#[test]
fn an_unreadable_build_is_an_error_naming_it() {
    let good = build("base");
    let empty = scratch();
    let garbage = scratch();
    fs::write(garbage.join("description.json"), "not json").unwrap();
    for bad in [&empty, &garbage] {
        let output = compare(&good, bad, &["--json"]);
        assert_eq!(output.status.code(), Some(1), "{output:?}");
        assert!(output.stdout.is_empty());
        let stderr = String::from_utf8(output.stderr).unwrap();
        assert!(stderr.contains(&bad.display().to_string()), "{stderr}");
        assert!(stderr.contains("new build"), "{stderr}");
    }
    let output = compare(&empty, &good, &[]);
    assert_eq!(output.status.code(), Some(1));
    assert!(
        String::from_utf8(output.stderr)
            .unwrap()
            .contains("old build")
    );
    for dir in [good, empty, garbage] {
        let _ = fs::remove_dir_all(dir);
    }
}

#[test]
fn bad_usage_exits_2() {
    let output = Command::new(env!("CARGO_BIN_EXE_katabatic"))
        .env_clear()
        .args(["compare", "only-one"])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(2));
}
