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

/// The fixture's `at`: 2026-01-02T03:04:05Z
const FIXTURE_AT: u64 = 1_767_323_045;

fn secs(time: SystemTime) -> u64 {
    time.duration_since(UNIX_EPOCH).unwrap().as_secs()
}

fn status(root: &Path, json: bool) -> Output {
    let mut command = Command::new(env!("CARGO_BIN_EXE_katabatic"));
    command.env_clear().arg("status");
    if json {
        command.arg("--json");
    }
    command.arg("--state-root").arg(root).output().unwrap()
}

#[test]
fn with_no_lock_holder_the_json_is_the_status_file_plus_two_facts() {
    let root = root_with_status("idle");
    let output = status(&root, true);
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
    let root = root_with_status("age");
    let before = secs(SystemTime::now());
    let output = status(&root, true);
    let after = secs(SystemTime::now());
    assert!(output.status.success(), "{output:?}");

    let document: Value = serde_json::from_slice(&output.stdout).unwrap();
    let age = document["ageSeconds"].as_u64().unwrap();
    assert!(
        (before - FIXTURE_AT..=after - FIXTURE_AT).contains(&age),
        "{age}"
    );
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn the_schema_marker_comes_first_in_the_text() {
    let root = root_with_status("order");
    let output = status(&root, true);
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
    let output = status(&root, true);
    assert!(output.status.success(), "{output:?}");

    let document: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(document["running"], true);
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn with_no_status_file_it_says_so_and_fails() {
    let root = scratch("missing");
    let output = status(&root, true);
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
    let output = status(&root, true);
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
    let output = status(&root, true);
    assert!(output.status.success(), "{output:?}");
    assert_eq!(listing(&root), before);
    assert!(!root.join("katabatic.lock").exists());
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn the_human_form_shows_the_last_status_of_a_katabatic_that_is_not_running() {
    let root = root_with_status("human");
    let output = status(&root, false);
    assert!(output.status.success(), "{output:?}");
    let text = String::from_utf8(output.stdout).unwrap();

    assert!(text.contains("Katabatic is not running"), "{text}");
    assert!(text.contains("Pool: 3 Slots"), "{text}");
    let slot_2 = text.lines().find(|l| l.contains("Slot 2")).unwrap();
    assert!(
        slot_2.contains("Child 3 (leftover, issue 17, asked to stop)"),
        "{text}"
    );
    assert!(text.contains("Older build: Child 3 in Slot 2, "), "{text}");
    for project in ["demo", "locked", "quiet"] {
        assert!(text.contains(project), "{text}");
    }
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn the_human_form_reports_when_the_status_was_written_and_how_long_ago() {
    let root = root_with_status("human-age");
    let before = secs(SystemTime::now());
    let output = status(&root, false);
    let after = secs(SystemTime::now());
    assert!(output.status.success(), "{output:?}");
    let text = String::from_utf8(output.stdout).unwrap();

    assert!(text.contains("2026-01-02T03:04:05Z"), "{text}");
    let line = text.lines().find(|l| l.contains("ago")).unwrap();
    let days = |now: u64| format!(" {}d ", (now - FIXTURE_AT) / 86_400);
    assert!(
        line.contains(&days(before)) || line.contains(&days(after)),
        "{line}"
    );
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn the_human_form_names_the_process_holding_the_lock() {
    let root = root_with_status("human-held");
    let _lock = katabatic::lock::acquire(&root).unwrap();
    let output = status(&root, false);
    assert!(output.status.success(), "{output:?}");
    let text = String::from_utf8(output.stdout).unwrap();

    assert!(text.contains("Katabatic is running"), "{text}");
    assert!(!text.contains("not running"), "{text}");
    assert!(
        text.contains(&format!("process {}", std::process::id())),
        "{text}"
    );
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn the_human_form_with_no_status_file_says_so_and_fails() {
    let root = scratch("human-missing");
    let output = status(&root, false);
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
fn a_status_file_that_is_not_a_status_document_fails_naming_the_problem() {
    let fixture = fs::read_to_string(fixture_status()).unwrap();
    let cases = [
        ("truncated", &fixture[..fixture.len() / 2], "not JSON"),
        ("no-schema", r#"{"at": "2026-01-02T03:04:05Z"}"#, "schema"),
        (
            "text-schema",
            r#"{"schema": "1", "at": "2026-01-02T03:04:05Z"}"#,
            "schema",
        ),
        ("no-at", r#"{"schema": 1}"#, "\"at\""),
        ("bad-at", r#"{"schema": 1, "at": "yesterday"}"#, "\"at\""),
    ];
    for (label, contents, problem) in cases {
        let root = scratch(label);
        fs::write(root.join("status.json"), contents).unwrap();
        for (form, output) in [
            ("--json", status(&root, true)),
            ("human", status(&root, false)),
        ] {
            assert!(!output.status.success(), "{label} {form}: {output:?}");
            assert!(output.stdout.is_empty(), "{label} {form}: {output:?}");
            let stderr = String::from_utf8(output.stderr).unwrap();
            assert!(stderr.contains(problem), "{label} {form}: {stderr}");
            let path = root.join("status.json");
            assert!(
                stderr.contains(path.to_str().unwrap()),
                "{label} {form}: {stderr}"
            );
        }
        let _ = fs::remove_dir_all(&root);
    }
}

#[test]
fn json_may_follow_the_state_root() {
    let root = root_with_status("json-after");
    let output = Command::new(env!("CARGO_BIN_EXE_katabatic"))
        .env_clear()
        .args(["status", "--state-root"])
        .arg(&root)
        .arg("--json")
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    let document: Value = serde_json::from_slice(&output.stdout).unwrap();
    let keys: Vec<&String> = document.as_object().unwrap().keys().collect();
    assert_eq!(keys, ["ageSeconds", "running", "schema", "status"]);
    let _ = fs::remove_dir_all(&root);
}

/// A build's `bin/katabatic`, which like the Nix build's always runs the program on the build's
/// own description. `description` is that file's content, or `None` to leave it missing.
fn build_with(label: &str, description: Option<&[u8]>) -> PathBuf {
    let build = scratch(label);
    fs::create_dir_all(build.join("bin")).unwrap();
    if let Some(description) = description {
        fs::write(build.join("description.json"), description).unwrap();
    }
    let source = build.join("katabatic.src");
    fs::write(
        &source,
        format!(
            "#!/bin/sh\nexec '{}' --description '{}' \"$@\"\n",
            env!("CARGO_BIN_EXE_katabatic"),
            build.join("description.json").display()
        ),
    )
    .unwrap();
    // `install` writes the executable in its own process: a concurrent test's fork would
    // otherwise inherit our write fd, and exec of a file open for writing fails ETXTBSY.
    let installed = Command::new("install")
        .args(["-m", "755"])
        .arg(&source)
        .arg(build.join("bin").join("katabatic"))
        .status()
        .unwrap();
    assert!(installed.success());
    build
}

/// `stdout` with the age blanked, in either form: two runs a second apart report different ages.
fn without_age(stdout: &[u8]) -> String {
    String::from_utf8_lossy(stdout)
        .lines()
        .map(|line| match line.split_once("\"ageSeconds\":") {
            Some((indent, _)) => format!("{indent}\"ageSeconds\": AGE,"),
            None => match line
                .strip_prefix("Status written ")
                .and_then(|l| l.strip_suffix(" ago."))
                .and_then(|l| l.rsplit_once(", "))
            {
                Some((at, _)) => format!("Status written {at}, AGE ago."),
                None => line.to_owned(),
            },
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn status_through(program: &Path, root: &Path, flags: &[&str]) -> Output {
    Command::new(program)
        .env_clear()
        .arg("status")
        .args(flags)
        .arg("--state-root")
        .arg(root)
        .output()
        .unwrap()
}

#[test]
fn a_builds_own_program_reports_status_as_the_bare_program_does_without_reading_its_description() {
    let build = build_with("own-program", None);
    let program = build.join("bin/katabatic");
    let with_status = root_with_status("own-program-status");
    let without_status = scratch("own-program-empty");

    for root in [&with_status, &without_status] {
        for json in [false, true] {
            let flags: &[&str] = if json { &["--json"] } else { &[] };
            let own = status_through(&program, root, flags);
            let bare = status_through(Path::new(env!("CARGO_BIN_EXE_katabatic")), root, flags);
            assert_eq!(own.status.code(), bare.status.code(), "{own:?}");
            assert_eq!(without_age(&own.stdout), without_age(&bare.stdout));
            assert_eq!(own.stderr, bare.stderr);
        }
    }
    assert!(status_through(&program, &with_status, &[]).status.success());
    assert_eq!(
        status_through(&program, &without_status, &[]).status.code(),
        Some(1)
    );
    for dir in [&build, &with_status, &without_status] {
        let _ = fs::remove_dir_all(dir);
    }
}

#[test]
fn the_flags_of_status_may_come_in_either_order_through_a_builds_own_program() {
    let build = build_with("own-program-order", None);
    let root = root_with_status("own-program-order-root");

    let output = Command::new(build.join("bin/katabatic"))
        .env_clear()
        .arg("status")
        .arg("--state-root")
        .arg(&root)
        .arg("--json")
        .output()
        .unwrap();

    assert!(output.status.success(), "{output:?}");
    assert_eq!(
        without_age(&output.stdout),
        without_age(&status(&root, true).stdout)
    );
    let _ = fs::remove_dir_all(&build);
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn the_applied_build_reports_status_through_its_own_program() {
    let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/description.json");
    let mut description: serde_json::Value =
        serde_json::from_slice(&fs::read(fixture).unwrap()).unwrap();
    // The fixture's zone file is a placeholder store path that is not on disk, and apply's
    // self-check refuses a build whose zone file is unreadable.
    description["host"]["timeZoneFile"] = serde_json::Value::Null;
    let build = build_with("applied", Some(description.to_string().as_bytes()));
    let root = root_with_status("applied-root");
    let applied = Command::new(env!("CARGO_BIN_EXE_katabatic"))
        .arg("apply")
        .arg(&build)
        .arg("--state-root")
        .arg(&root)
        .output()
        .unwrap();
    assert!(applied.status.success(), "{applied:?}");

    let output = status_through(&root.join("applied/bin/katabatic"), &root, &["--json"]);

    assert!(output.status.success(), "{output:?}");
    assert_eq!(
        without_age(&output.stdout),
        without_age(&status(&root, true).stdout)
    );
    let _ = fs::remove_dir_all(&build);
    let _ = fs::remove_dir_all(&root);
}
