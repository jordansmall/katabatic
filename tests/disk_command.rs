//! `katabatic disk` run as a separate process against a State root, in both its forms, asserting
//! only on its exit code, stdout and stderr, and on what it leaves on disk.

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

fn disk(description: &Path, root: &Path, json: bool) -> Output {
    let mut command = Command::new(env!("CARGO_BIN_EXE_katabatic"));
    command
        .env_clear()
        .arg("--description")
        .arg(description)
        .args(["disk", "--state-root"])
        .arg(root);
    if json {
        command.arg("--json");
    }
    command.output().unwrap()
}

/// Removes what `build` and `scratch` made for a test: the description's directory and the State
/// root.
fn clean(description: &Path, root: &Path) {
    let _ = fs::remove_dir_all(description.parent().unwrap());
    let _ = fs::remove_dir_all(root);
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

    let output = disk(&description, &root, true);
    assert!(output.status.success(), "{output:?}");

    let report: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(
        report,
        json!({
            "schema": 2,
            "projects": [
                { "name": "demo", "katabaticBytes": 15, "spindriftBytes": 1100 },
                { "name": "off", "katabaticBytes": 0, "spindriftBytes": 0 },
            ],
            "eventsBytes": 50,
            "leftovers": [{ "name": "gone", "bytes": 10 }],
        })
    );
    clean(&description, &root);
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

    let output = disk(&description, &root, true);
    assert!(output.status.success(), "{output:?}");

    assert_eq!(snapshot(&root), before);
    assert!(!root.join("katabatic.lock").exists());
    clean(&description, &root);
}

#[test]
fn a_disabled_projects_directory_is_not_a_leftover() {
    let description = build("disabled");
    let root = scratch("disabled");
    write(&root.join("projects/off/pass-1.log"), 40);

    let output = disk(&description, &root, true);
    assert!(output.status.success(), "{output:?}");

    let report: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(report["leftovers"], json!([]));
    assert_eq!(report["projects"][1]["name"], "off");
    assert_eq!(report["projects"][1]["spindriftBytes"], 40);
    clean(&description, &root);
}

#[test]
fn a_state_root_that_does_not_exist_is_an_error_and_is_not_created() {
    let description = build("absent");
    let root = scratch("absent").join("not-there");

    let output = disk(&description, &root, true);

    assert_eq!(output.status.code(), Some(1), "{output:?}");
    assert!(output.stdout.is_empty(), "{output:?}");
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert!(stderr.starts_with("katabatic: no State root"), "{stderr}");
    assert!(!root.exists());
    clean(&description, root.parent().unwrap());
}

#[test]
fn a_state_root_that_is_a_regular_file_is_an_error_and_is_left_alone() {
    let description = build("file-root");
    let root = scratch("file-root").join("status.json");
    write(&root, 5);

    let output = disk(&description, &root, true);

    assert_eq!(output.status.code(), Some(1), "{output:?}");
    assert!(output.stdout.is_empty(), "{output:?}");
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert!(stderr.starts_with("katabatic: no State root"), "{stderr}");
    assert_eq!(std::fs::read(&root).unwrap().len(), 5);
    clean(&description, root.parent().unwrap());
}

#[test]
fn a_state_root_under_a_regular_file_is_reported_as_missing() {
    let description = build("file-parent");
    let file = scratch("file-parent").join("status.json");
    write(&file, 5);

    let output = disk(&description, &file.join("sub"), true);

    assert_eq!(output.status.code(), Some(1), "{output:?}");
    assert!(output.stdout.is_empty(), "{output:?}");
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert!(
        stderr.starts_with("katabatic: no State root at "),
        "{stderr}"
    );
    clean(&description, file.parent().unwrap());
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
        eprintln!(
            "skipped: directory permissions are not enforced (running as root), so Error::Read is unchecked"
        );
        fs::set_permissions(&locked, fs::Permissions::from_mode(0o755)).unwrap();
        clean(&description, &root);
        return;
    }
    let output = disk(&description, &root, true);
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o755)).unwrap();

    assert_eq!(output.status.code(), Some(1), "{output:?}");
    assert!(output.stdout.is_empty(), "{output:?}");
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert!(stderr.starts_with("katabatic: cannot measure "), "{stderr}");
    assert!(stderr.contains(&locked.display().to_string()), "{stderr}");
    clean(&description, &root);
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

    let output = disk(&description, &root, true);
    assert!(output.status.success(), "{output:?}");

    let report: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(report["projects"][0]["spindriftBytes"], 100);
    assert_eq!(report["leftovers"], json!([]));
    clean(&description, &root);
    let _ = fs::remove_dir_all(&outside);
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
    clean(&description, &root);
}

#[test]
fn disk_without_a_state_root_prints_the_usage_and_exits_2() {
    let description = build("usage");
    for args in [&["disk", "--json"][..], &["disk"]] {
        let output = Command::new(env!("CARGO_BIN_EXE_katabatic"))
            .env_clear()
            .arg("--description")
            .arg(&description)
            .args(args)
            .output()
            .unwrap();

        assert_eq!(output.status.code(), Some(2), "{args:?}: {output:?}");
        assert!(output.stdout.is_empty(), "{args:?}: {output:?}");
        let stderr = String::from_utf8(output.stderr).unwrap();
        assert!(stderr.starts_with("usage: katabatic "), "{stderr}");
        assert!(
            stderr.contains("disk [--json] --state-root <dir>"),
            "{stderr}"
        );
    }
    let _ = fs::remove_dir_all(description.parent().unwrap());
}

#[test]
fn without_json_it_prints_each_project_the_events_files_and_the_leftovers_in_words() {
    let description = build("human");
    let root = scratch("human");
    write(&root.join("projects/demo/katabatic-child-1-0.log"), 10);
    write(&root.join("projects/demo/pass-1.log"), 2048);
    write(&root.join("projects/gone/old.log"), 7);
    write(&root.join("events/2026-01-02.jsonl"), 20);
    write(&root.join("events/2026-01-03.jsonl"), 30);

    let output = disk(&description, &root, false);
    assert!(output.status.success(), "{output:?}");

    let stdout = String::from_utf8(output.stdout).unwrap();
    assert_eq!(
        stdout,
        "Projects\n  \
         demo: Katabatic 10 B, spindrift 2.0 KiB\n  \
         off: Katabatic 0 B, spindrift 0 B\n\
         Events files: 50 B\n\
         Leftovers\n  \
         gone (matches no Project): 7 B\n"
    );
    clean(&description, &root);
}

#[test]
fn an_invalid_description_fails_the_command() {
    let description = scratch("invalid").join("description.json");
    fs::write(&description, "not json").unwrap();
    let root = scratch("invalid-root");

    let output = disk(&description, &root, true);

    assert_eq!(output.status.code(), Some(1), "{output:?}");
    assert!(output.stdout.is_empty());
    let _ = fs::remove_dir_all(description.parent().unwrap());
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn a_leftover_name_with_a_terminal_escape_is_printed_escaped() {
    let description = build("escape");
    let root = scratch("escape");
    write(&root.join("projects/evil\x1b[31m/old.log"), 7);

    let output = disk(&description, &root, false);
    assert!(output.status.success(), "{output:?}");

    let stdout = String::from_utf8(output.stdout).unwrap();
    assert!(!stdout.contains('\x1b'), "{stdout:?}");
    assert!(
        stdout.contains("evil\\u{1b}[31m (matches no Project): 7 B"),
        "{stdout:?}"
    );
    clean(&description, &root);
}

#[test]
fn sizes_are_printed_in_the_largest_unit_that_keeps_the_number_under_1024() {
    let description = build("units");
    let root = scratch("units");
    let sparse = |path: PathBuf, length: u64| {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::File::create(path).unwrap().set_len(length).unwrap();
    };
    sparse(root.join("projects/demo/katabatic-x.log"), 1024 * 1024 - 1);
    sparse(root.join("projects/demo/pass.log"), 5 * 1024 * 1024 * 1024);
    sparse(
        root.join("events/2026-01-02.jsonl"),
        3 * 1024 * 1024 * 1024 * 1024,
    );

    let output = disk(&description, &root, false);
    assert!(output.status.success(), "{output:?}");

    let stdout = String::from_utf8(output.stdout).unwrap();
    assert!(
        stdout.contains("demo: Katabatic 1.0 MiB, spindrift 5.0 GiB\n"),
        "{stdout}"
    );
    assert!(stdout.contains("Events files: 3.0 TiB\n"), "{stdout}");
    clean(&description, &root);
}

#[test]
fn the_events_database_counts_its_write_ahead_log_and_the_other_files_beside_it() {
    let description = build("database");
    let root = scratch("database");
    let db = root.join("katabatic.db");
    // Held open so the -wal and -shm files stay on disk while the command measures.
    let connection = rusqlite::Connection::open(&db).unwrap();
    connection
        .pragma_update(None, "journal_mode", "WAL")
        .unwrap();
    connection
        .execute_batch("CREATE TABLE t (x TEXT); INSERT INTO t VALUES ('a'), ('b'), ('c');")
        .unwrap();
    let wal = root.join("katabatic.db-wal");
    assert!(fs::metadata(&wal).unwrap().len() > 0);

    let output = disk(&description, &root, true);
    assert!(output.status.success(), "{output:?}");

    let expected: u64 = ["katabatic.db", "katabatic.db-wal", "katabatic.db-shm"]
        .iter()
        .map(|name| fs::metadata(root.join(name)).unwrap().len())
        .sum();
    let report: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(report["eventsDatabaseBytes"], json!(expected));
    drop(connection);
    clean(&description, &root);
}

#[test]
fn a_rollback_journal_beside_the_database_is_counted_too() {
    let description = build("sidecars");
    let root = scratch("sidecars");
    write(&root.join("katabatic.db"), 100);
    write(&root.join("katabatic.db-wal"), 30);
    write(&root.join("katabatic.db-shm"), 7);
    write(&root.join("katabatic.db-journal"), 3);

    let output = disk(&description, &root, true);
    assert!(output.status.success(), "{output:?}");

    let report: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(report["eventsDatabaseBytes"], json!(140));
    clean(&description, &root);
}

#[test]
fn without_database_files_nothing_is_said_of_the_events_database() {
    let description = build("no-database");
    let root = scratch("no-database");
    write(&root.join("events/2026-01-02.jsonl"), 20);

    let json_output = disk(&description, &root, true);
    let human_output = disk(&description, &root, false);

    assert!(json_output.status.success(), "{json_output:?}");
    let report: Value = serde_json::from_slice(&json_output.stdout).unwrap();
    assert!(report.get("eventsDatabaseBytes").is_none(), "{report}");
    let stdout = String::from_utf8(human_output.stdout).unwrap();
    assert!(!stdout.contains("Events database"), "{stdout}");
    clean(&description, &root);
}

#[test]
fn a_directory_named_like_the_database_is_not_an_events_database() {
    let description = build("database-dir");
    let root = scratch("database-dir");
    write(&root.join("katabatic.db/inside"), 20);

    let output = disk(&description, &root, true);
    assert!(output.status.success(), "{output:?}");

    let report: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert!(report.get("eventsDatabaseBytes").is_none(), "{report}");
    clean(&description, &root);
}

#[test]
fn the_human_form_shows_the_events_database_before_the_events_files() {
    let description = build("human-database");
    let root = scratch("human-database");
    write(&root.join("katabatic.db"), 100);
    write(&root.join("katabatic.db-wal"), 30);
    write(&root.join("events/2026-01-02.jsonl"), 20);

    let output = disk(&description, &root, false);
    assert!(output.status.success(), "{output:?}");

    let stdout = String::from_utf8(output.stdout).unwrap();
    assert_eq!(
        stdout,
        "Projects\n  \
         demo: Katabatic 0 B, spindrift 0 B\n  \
         off: Katabatic 0 B, spindrift 0 B\n\
         Events database: 130 B\n\
         Events files: 20 B\n"
    );
    clean(&description, &root);
}

#[test]
fn without_an_events_directory_nothing_is_said_of_the_events_files() {
    let description = build("no-events-dir");
    let root = scratch("no-events-dir");
    write(&root.join("katabatic.db"), 100);

    let json_output = disk(&description, &root, true);
    let human_output = disk(&description, &root, false);

    assert!(json_output.status.success(), "{json_output:?}");
    let report: Value = serde_json::from_slice(&json_output.stdout).unwrap();
    assert_eq!(report["eventsDatabaseBytes"], json!(100));
    assert!(report.get("eventsBytes").is_none(), "{report}");
    let stdout = String::from_utf8(human_output.stdout).unwrap();
    assert!(stdout.contains("Events database: 100 B\n"), "{stdout}");
    assert!(!stdout.contains("Events files"), "{stdout}");
    clean(&description, &root);
}

#[test]
fn with_a_database_and_an_events_directory_both_are_reported() {
    let description = build("both");
    let root = scratch("both");
    write(&root.join("katabatic.db"), 100);
    write(&root.join("events/2026-01-02.jsonl"), 20);

    let json_output = disk(&description, &root, true);
    let human_output = disk(&description, &root, false);

    assert!(json_output.status.success(), "{json_output:?}");
    let report: Value = serde_json::from_slice(&json_output.stdout).unwrap();
    assert_eq!(report["eventsDatabaseBytes"], json!(100));
    assert_eq!(report["eventsBytes"], json!(20));
    let stdout = String::from_utf8(human_output.stdout).unwrap();
    assert!(stdout.contains("Events database: 100 B\n"), "{stdout}");
    assert!(stdout.contains("Events files: 20 B\n"), "{stdout}");
    clean(&description, &root);
}
