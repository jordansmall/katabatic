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

fn valid_build(label: &str) -> PathBuf {
    let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/description.json");
    build_with(label, &fs::read(fixture).unwrap())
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
