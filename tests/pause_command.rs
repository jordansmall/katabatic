//! `katabatic pause` and `katabatic resume` run as separate processes against a State root whose
//! Applied build declares the Projects, with no Katabatic running.

use std::fs;
use std::os::unix::fs::symlink;
use std::path::PathBuf;
use std::process::{Command, Output};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime};

use katabatic::events;
use katabatic::pauses::{self, Found};
use serde_json::{Value, json};

static COUNTER: AtomicU64 = AtomicU64::new(0);

/// The fixture description's `pause.longest`.
const LONGEST: u64 = 86401;

struct Fixture {
    dir: PathBuf,
    root: PathBuf,
}

impl Fixture {
    fn new(label: &str) -> Fixture {
        let dir = std::env::temp_dir().join(format!(
            "katabatic-pause-command-{label}-{}-{}",
            std::process::id(),
            COUNTER.fetch_add(1, Ordering::Relaxed)
        ));
        let root = dir.join("root");
        let build = dir.join("build");
        fs::create_dir_all(&root).unwrap();
        fs::create_dir_all(&build).unwrap();
        let fixture =
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/description.json");
        fs::copy(fixture, build.join("description.json")).unwrap();
        symlink(&build, root.join("applied")).unwrap();
        Fixture { dir, root }
    }

    fn edit_description(&self, change: impl FnOnce(&mut Value)) {
        let path = self.dir.join("build/description.json");
        let mut description: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        change(&mut description);
        fs::write(path, description.to_string()).unwrap();
    }

    fn run(&self, args: &[&str]) -> Output {
        Command::new(env!("CARGO_BIN_EXE_katabatic"))
            .env_clear()
            .args(args)
            .arg("--state-root")
            .arg(&self.root)
            .output()
            .unwrap()
    }

    fn pause(&self, args: &[&str]) -> Output {
        let mut all = vec!["pause"];
        all.extend(args);
        self.run(&all)
    }

    fn resume(&self, project: &str) -> Output {
        self.run(&["resume", project])
    }

    fn found(&self, project: &str) -> Option<Found> {
        pauses::read(&self.root, project)
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
}

fn stderr(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

/// Asserts `ends` is `length` after now, within the seconds the command and the test took.
fn assert_ends_in(ends: SystemTime, length: u64) {
    let from_now = ends
        .duration_since(SystemTime::now())
        .unwrap_or_default()
        .as_secs();
    assert!(
        (length.saturating_sub(10)..=length).contains(&from_now),
        "ends {from_now}s from now, wanted about {length}s"
    );
}

#[test]
fn a_pause_given_no_length_ends_the_longest_pause_on() {
    let fx = Fixture::new("no-length");

    let output = fx.pause(&["demo"]);

    assert_eq!(output.status.code(), Some(0), "{output:?}");
    let Some(Found::Known(pause)) = fx.found("demo") else {
        panic!("no pause: {output:?}");
    };
    assert_ends_in(pause.ends, LONGEST);
    assert!(
        pause
            .made
            .elapsed()
            .is_ok_and(|e| e < Duration::from_secs(10))
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.starts_with("Paused: demo until "), "{stdout:?}");
}

#[test]
fn a_pause_given_a_length_ends_that_long_on_and_replaces_one_already_there() {
    let fx = Fixture::new("length");
    assert_eq!(fx.pause(&["demo"]).status.code(), Some(0));

    let output = fx.pause(&["demo", "90m"]);

    assert_eq!(output.status.code(), Some(0), "{output:?}");
    let ends = fx.found("demo").unwrap().ends();
    assert_ends_in(ends, 90 * 60);
    let stdout = String::from_utf8_lossy(&output.stdout);
    let until = events::rfc3339(ends).unwrap();
    assert_eq!(stdout.trim_end(), format!("Paused: demo until {until}."));
}

#[test]
fn a_pause_longer_than_the_longest_is_refused_with_the_limit_and_leaves_the_pause_as_it_was() {
    let fx = Fixture::new("too-long");
    assert_eq!(fx.pause(&["demo", "1h"]).status.code(), Some(0));
    let before = fx.found("demo");

    let output = fx.pause(&["demo", &format!("{}s", LONGEST + 1)]);

    assert_eq!(output.status.code(), Some(1), "{output:?}");
    assert!(output.stdout.is_empty(), "{output:?}");
    assert_eq!(
        stderr(&output),
        format!(
            "katabatic: a pause of {} seconds is longer than the longest, {LONGEST} seconds\n",
            LONGEST + 1
        )
    );
    assert_eq!(fx.found("demo"), before);
    assert_eq!(
        fx.pause(&["demo", &format!("{LONGEST}s")]).status.code(),
        Some(0)
    );
}

#[test]
fn a_pause_for_an_undeclared_or_a_disabled_project_is_refused_and_writes_nothing() {
    let fx = Fixture::new("refused");
    fx.edit_description(|d| d["projects"]["off"] = json!({ "enabled": false }));

    for (project, why) in [
        ("nobody", "there is no Project named nobody"),
        ("off", "off is disabled"),
    ] {
        let output = fx.pause(&[project]);

        assert_eq!(output.status.code(), Some(1), "{output:?}");
        assert!(output.stdout.is_empty(), "{output:?}");
        assert_eq!(stderr(&output), format!("katabatic: {why}\n"));
        assert!(!pauses::path(&fx.root, project).exists());
        assert!(!fx.root.join("projects").join(project).exists());
    }
}

#[test]
fn a_zero_or_unreadable_length_is_refused_and_writes_nothing() {
    let fx = Fixture::new("bad-length");

    for length in [
        "0",
        "0h",
        "soon",
        "-5m",
        "1.5h",
        "h",
        "",
        "99999999999999999999d",
    ] {
        let output = fx.pause(&["demo", length]);

        assert_eq!(output.status.code(), Some(1), "{length:?}: {output:?}");
        assert!(output.stdout.is_empty(), "{output:?}");
        assert!(
            stderr(&output).starts_with(&format!("katabatic: {length:?} is not a length")),
            "{}",
            stderr(&output)
        );
        assert_eq!(fx.found("demo"), None);
    }
}

#[test]
fn resume_removes_the_pause_at_once() {
    let fx = Fixture::new("resume");
    assert_eq!(fx.pause(&["demo"]).status.code(), Some(0));

    let output = fx.resume("demo");

    assert_eq!(output.status.code(), Some(0), "{output:?}");
    assert_eq!(
        String::from_utf8_lossy(&output.stdout).trim_end(),
        "Resumed: demo is no longer Paused."
    );
    assert_eq!(fx.found("demo"), None);
    assert!(!pauses::path(&fx.root, "demo").exists());
}

#[test]
fn resume_of_a_project_that_is_not_paused_says_so_and_succeeds_but_an_undeclared_one_is_refused() {
    let fx = Fixture::new("resume-none");

    let output = fx.resume("demo");

    assert_eq!(output.status.code(), Some(0), "{output:?}");
    assert_eq!(
        String::from_utf8_lossy(&output.stdout).trim_end(),
        "demo was not Paused."
    );

    let output = fx.resume("../demo");

    assert_eq!(output.status.code(), Some(1), "{output:?}");
    assert!(output.stdout.is_empty(), "{output:?}");
    assert_eq!(
        stderr(&output),
        "katabatic: there is no Project named ../demo\n"
    );
}

#[test]
fn resume_refuses_a_disabled_project_and_leaves_its_pause_in_place() {
    let fx = Fixture::new("resume-disabled");
    assert_eq!(fx.pause(&["demo"]).status.code(), Some(0));
    fx.edit_description(|d| d["projects"]["demo"] = json!({ "enabled": false }));

    let output = fx.resume("demo");

    assert_eq!(output.status.code(), Some(1), "{output:?}");
    assert!(output.stdout.is_empty(), "{output:?}");
    assert_eq!(stderr(&output), "katabatic: demo is disabled\n");
    assert!(pauses::path(&fx.root, "demo").exists());
}

#[test]
fn the_commands_refuse_a_missing_root_or_name_with_the_usage_and_exit_2() {
    for args in [&["pause"][..], &["resume"], &["resume", "demo", "5m"]] {
        let output = Command::new(env!("CARGO_BIN_EXE_katabatic"))
            .env_clear()
            .args(args)
            .output()
            .unwrap();

        assert_eq!(output.status.code(), Some(2), "{args:?}: {output:?}");
        assert!(stderr(&output).contains("katabatic pause <project>"));
    }
}
