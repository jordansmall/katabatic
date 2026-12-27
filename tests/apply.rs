//! `katabatic apply`, run as a separate process against a State root in a temp directory.

use std::fs;
use std::os::unix::fs::symlink;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicU32, Ordering};

static COUNTER: AtomicU32 = AtomicU32::new(0);

/// A fresh directory no other test uses.
fn scratch_dir(label: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "katabatic-apply-{label}-{}-{}",
        std::process::id(),
        COUNTER.fetch_add(1, Ordering::Relaxed)
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

/// A build directory holding `description` and a `bin/katabatic` that, like the Nix build's, runs
/// the program on that description.
fn build_with(label: &str, description: &[u8]) -> PathBuf {
    let build = scratch_dir(label);
    fs::create_dir_all(build.join("bin")).unwrap();
    fs::write(build.join("description.json"), description).unwrap();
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

/// A build of the fixture description with its `host.timeZoneFile` set to `zone_file`.
fn build_with_zone_file(label: &str, zone_file: Option<&Path>) -> PathBuf {
    let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/description.json");
    let mut description: serde_json::Value =
        serde_json::from_slice(&fs::read(fixture).unwrap()).unwrap();
    description["host"]["timeZoneFile"] = serde_json::json!(zone_file);
    build_with(label, description.to_string().as_bytes())
}

/// The fixture's own zone file is a placeholder store path that is not on disk, so a valid build
/// names no zone.
fn valid_build(label: &str) -> PathBuf {
    build_with_zone_file(label, None)
}

fn apply(build: &Path, state_root: &Path) -> Output {
    Command::new(env!("CARGO_BIN_EXE_katabatic"))
        .arg("apply")
        .arg(build)
        .arg("--state-root")
        .arg(state_root)
        .output()
        .unwrap()
}

/// A State root whose `applied` link already points at a build of its own.
fn state_root_applied_to(label: &str) -> (PathBuf, PathBuf) {
    let previous = valid_build(&format!("{label}-previous"));
    let root = scratch_dir(&format!("{label}-state"));
    symlink(&previous, root.join("applied")).unwrap();
    (root, previous)
}

fn link(root: &Path) -> Option<PathBuf> {
    fs::read_link(root.join("applied")).ok()
}

#[test]
fn a_path_holding_no_build_description_is_refused_and_nothing_changes() {
    let (root, previous) = state_root_applied_to("no-description");
    let empty = scratch_dir("no-description-build");

    let output = apply(&empty, &root);

    assert_eq!(output.status.code(), Some(1));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.starts_with("katabatic: ") && stderr.contains(empty.to_str().unwrap()),
        "{stderr}"
    );
    assert_eq!(link(&root), Some(previous));
}

#[test]
fn a_build_whose_self_check_fails_is_refused_with_its_reason_and_nothing_changes() {
    let (root, previous) = state_root_applied_to("self-check");
    let build = build_with("self-check-build", b"not json");

    let output = apply(&build, &root);

    assert_eq!(output.status.code(), Some(1));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.starts_with("katabatic: "), "{stderr}");
    assert!(stderr.contains("cannot read the description"), "{stderr}");
    assert_eq!(link(&root), Some(previous));
}

#[test]
fn a_build_that_reads_neither_its_description_nor_the_records_gives_a_message_for_each() {
    let (root, previous) = state_root_applied_to("self-check-both");
    fs::write(root.join("children"), b"not a directory").unwrap();
    let build = build_with("self-check-both-build", b"not json");

    let output = apply(&build, &root);

    assert_eq!(output.status.code(), Some(1));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(stderr.lines().count(), 2, "{stderr}");
    assert!(stderr.contains("cannot read the description"), "{stderr}");
    assert!(stderr.contains("cannot list the Child records"), "{stderr}");
    assert_eq!(link(&root), Some(previous));
}

#[test]
fn a_build_whose_time_zone_file_cannot_be_read_is_refused_and_nothing_changes() {
    let (root, previous) = state_root_applied_to("zone-file");
    let missing = scratch_dir("zone-file-dir").join("no-such-zone");
    let build = build_with_zone_file("zone-file-build", Some(&missing));

    let output = apply(&build, &root);

    assert_eq!(output.status.code(), Some(1));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.starts_with("katabatic: ")
            && stderr.contains("cannot read the time zone file ")
            && stderr.contains(missing.to_str().unwrap()),
        "{stderr}"
    );
    assert_eq!(link(&root), Some(previous));
}

fn stdout(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).into_owned()
}

#[test]
fn with_nothing_applied_the_link_is_made_and_nothing_is_said_to_be_running() {
    let build = valid_build("first");
    let root = scratch_dir("first-state").join("not/yet/there");

    let output = apply(&build, &root);

    assert_eq!(output.status.code(), Some(0), "{output:?}");
    assert_eq!(link(&root), Some(build.canonicalize().unwrap()));
    let stdout = stdout(&output);
    assert!(
        stdout.contains("Katabatic is not running with the State root"),
        "{stdout}"
    );
    assert!(stdout.contains(build.to_str().unwrap()), "{stdout}");
    assert!(stdout.contains(root.to_str().unwrap()), "{stdout}");
}

#[test]
fn with_nothing_running_the_link_moves_from_one_build_to_another_and_says_so() {
    let (root, previous) = state_root_applied_to("move");
    let build = valid_build("move-next");

    let output = apply(&build, &root);

    assert_eq!(output.status.code(), Some(0), "{output:?}");
    assert_eq!(link(&root), Some(build.canonicalize().unwrap()));
    assert_ne!(link(&root), Some(previous));
    let stdout = stdout(&output);
    assert!(
        stdout.contains("Katabatic is not running with the State root"),
        "{stdout}"
    );
    assert!(!root.join("applied.new").exists());
}

#[test]
fn applying_the_applied_build_says_nothing_changed_and_leaves_the_link_alone() {
    let build = valid_build("same");
    let scratch = scratch_dir("same-state");
    let root = scratch.join("state");
    fs::create_dir_all(&root).unwrap();
    // A relative target: only the same link, not a rewritten one, still reads back like this.
    let relative = Path::new("..").join("build");
    symlink(&build, scratch.join("build")).unwrap();
    symlink(&relative, root.join("applied")).unwrap();

    let output = apply(&build, &root);

    assert_eq!(output.status.code(), Some(0), "{output:?}");
    assert_eq!(link(&root), Some(relative));
    let stdout = stdout(&output);
    assert!(stdout.contains("nothing changed"), "{stdout}");
    assert!(stdout.contains("already the Applied build"), "{stdout}");
}

#[test]
fn a_build_whose_secrets_file_does_not_exist_is_still_applied() {
    let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/description.json");
    let missing = scratch_dir("secrets-dir").join("katabatic.env");
    let description = fs::read_to_string(fixture)
        .unwrap()
        .replace("/run/secrets/katabatic.env", missing.to_str().unwrap())
        .replace(
            "\"/nix/store/00000000000000000000000000000000-tzdata-VERSION/share/zoneinfo/Europe/London\"",
            "null",
        );
    assert!(description.contains(missing.to_str().unwrap()));
    let build = build_with("secrets-build", description.as_bytes());
    let root = scratch_dir("secrets-state");

    let output = apply(&build, &root);

    assert_eq!(output.status.code(), Some(0), "{output:?}");
    assert!(!missing.exists());
    assert_eq!(link(&root), Some(build.canonicalize().unwrap()));
}

#[test]
fn concurrent_applies_to_one_state_root_all_succeed() {
    let builds = [valid_build("race-a"), valid_build("race-b")];
    let root = scratch_dir("race-state");

    let failures: Vec<String> = std::thread::scope(|scope| {
        let workers: Vec<_> = (0..8)
            .map(|worker| {
                let (builds, root) = (&builds, &root);
                scope.spawn(move || {
                    (0..25)
                        .filter_map(|round| {
                            let output = apply(&builds[(worker + round) % 2], root);
                            (output.status.code() != Some(0))
                                .then(|| String::from_utf8_lossy(&output.stderr).into_owned())
                        })
                        .collect::<Vec<_>>()
                })
            })
            .collect();
        workers
            .into_iter()
            .flat_map(|worker| worker.join().unwrap())
            .collect()
    });

    assert!(failures.is_empty(), "{failures:?}");
}

#[test]
fn a_builds_own_program_applies_exactly_as_the_bare_program_does() {
    let build = valid_build("own-program");
    let bare_root = scratch_dir("own-program-bare").join("state");
    let own_root = scratch_dir("own-program-own").join("state");

    let bare = apply(&build, &bare_root);
    let own = Command::new(build.join("bin/katabatic"))
        .arg("apply")
        .arg(&build)
        .arg("--state-root")
        .arg(&own_root)
        .output()
        .unwrap();

    assert_eq!(bare.status.code(), Some(0), "{bare:?}");
    assert_eq!(own.status.code(), bare.status.code(), "{own:?}");
    let same_root = |text: String, root: &Path| text.replace(root.to_str().unwrap(), "<root>");
    assert_eq!(
        same_root(stdout(&own), &own_root),
        same_root(stdout(&bare), &bare_root)
    );
    assert_eq!(own.stderr, bare.stderr);
    assert_eq!(link(&own_root), Some(build.canonicalize().unwrap()));
}

#[test]
fn a_builds_own_program_fails_exactly_as_the_bare_program_does() {
    let build = valid_build("own-program-failure");
    let program = build.join("bin/katabatic");
    let empty = scratch_dir("own-program-failure-empty");
    let bare_root = scratch_dir("own-program-failure-bare").join("state");
    let own_root = scratch_dir("own-program-failure-own").join("state");

    let bare = apply(&empty, &bare_root);
    let own = Command::new(&program)
        .arg("apply")
        .arg(&empty)
        .arg("--state-root")
        .arg(&own_root)
        .output()
        .unwrap();

    assert_eq!(bare.status.code(), Some(1), "{bare:?}");
    assert_eq!(own.status.code(), bare.status.code(), "{own:?}");
    let same_root = |text: String, root: &Path| text.replace(root.to_str().unwrap(), "<root>");
    assert_eq!(
        same_root(stdout(&own), &own_root),
        same_root(stdout(&bare), &bare_root)
    );
    let stderr = |output: &Output| String::from_utf8_lossy(&output.stderr).into_owned();
    assert_eq!(
        same_root(stderr(&own), &own_root),
        same_root(stderr(&bare), &bare_root)
    );
    assert_eq!(link(&own_root), None);
    assert_eq!(link(&bare_root), None);

    let bare_usage = Command::new(env!("CARGO_BIN_EXE_katabatic"))
        .arg("apply")
        .output()
        .unwrap();
    let own_usage = Command::new(&program).arg("apply").output().unwrap();
    assert_eq!(bare_usage.status.code(), Some(2), "{bare_usage:?}");
    assert_eq!(own_usage.status.code(), Some(2), "{own_usage:?}");
    assert_eq!(own_usage.stderr, bare_usage.stderr);

    for dir in [
        build.as_path(),
        &empty,
        bare_root.parent().unwrap(),
        own_root.parent().unwrap(),
    ] {
        let _ = fs::remove_dir_all(dir);
    }
}
