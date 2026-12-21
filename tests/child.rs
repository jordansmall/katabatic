use std::collections::BTreeMap;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use katabatic::child::{self, Child, Exit, Kind, Message, Outcome};
use katabatic::launch::{Host, Project};
use serde_json::Value;

static COUNTER: AtomicU64 = AtomicU64::new(0);

fn stand_in() -> PathBuf {
    let exe = std::env::current_exe().unwrap();
    let path = exe
        .parent()
        .and_then(Path::parent)
        .unwrap()
        .join("examples")
        .join("stand_in");
    assert!(
        path.is_file(),
        "stand-in launcher missing at {}; build it with `cargo build --examples`",
        path.display()
    );
    path
}

struct Fixture {
    root: PathBuf,
    host: Host,
    project: Project,
}

impl Fixture {
    fn new(label: &str) -> Fixture {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir().join(format!(
            "katabatic-child-{label}-{}-{}-{nanos}",
            std::process::id(),
            COUNTER.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&root).unwrap();
        let mut extra_vars = BTreeMap::new();
        extra_vars.insert(
            "STAND_IN_RECORD".to_string(),
            root.join("record.json").to_str().unwrap().to_string(),
        );
        let host = Host {
            state_root: root.join("state"),
            katabatic_bins: vec![],
            extra_vars,
            secrets_file: None,
        };
        let project = Project {
            name: "demo".into(),
            launcher: stand_in(),
            runtime_bin: root.join("runtime-bin"),
            helper_bins: vec![],
            credential_names: vec![],
            secrets_file: None,
        };
        Fixture {
            root,
            host,
            project,
        }
    }

    fn set_var(&mut self, key: &str, value: &str) {
        self.host.extra_vars.insert(key.into(), value.into());
    }

    fn start(&self, kind: Kind) -> Receiver<Message> {
        let (tx, rx) = mpsc::channel();
        child::start(
            &self.host,
            &self.project,
            Child {
                slot: 1,
                kind,
                time_limit: Duration::from_secs(30),
            },
            tx,
        )
        .unwrap();
        rx
    }

    fn record(&self) -> Value {
        let path = self.root.join("record.json");
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        loop {
            if let Ok(text) = fs::read_to_string(&path) {
                return serde_json::from_str(&text).unwrap();
            }
            assert!(
                std::time::Instant::now() < deadline,
                "the stand-in never recorded"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
    }
}

fn strings(value: &Value) -> Vec<String> {
    value
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap().to_owned())
        .collect()
}

#[test]
fn a_child_is_invoked_for_one_issue_with_the_box_build_off_and_a_report_pipe() {
    for (kind, name) in [(Kind::Work, "dispatch"), (Kind::Research, "research")] {
        let fx = Fixture::new(name);
        let _rx = fx.start(kind);
        let record = fx.record();
        assert_eq!(
            strings(&record["args"]),
            [
                name,
                "--max-jobs",
                "1",
                "--max-parallel",
                "1",
                "--continuous-dispatch=0",
                "--no-build"
            ]
        );
        assert_eq!(record["env"]["SPINDRIFT_SKIP_LATE_MERGE_SWEEP"], "1");
        assert_eq!(record["env"]["SPINDRIFT_REPORT_FD"], "3");
        assert!(record["fds"].as_array().unwrap().iter().any(|fd| fd == 3));
        assert_eq!(record["report_fd_is_pipe"], true);
    }
}

const BOX: &str = r#"{"v":1,"event":"box","issue":"4242","phase":"initial","pass_log":".spindrift/logs/issue-4242.log","record_id":"work:4242@2026-03-14T09:26:53.000Z"}"#;
const SETTLED_COMPLETE: &str = r#"{"v":1,"event":"settled","issue":"4242","state":"complete","note":"merged after one fix pass","record_id":"work:4242@2026-03-14T09:26:53.000Z","pr_url":"https://github.com/example/repo/pull/77"}"#;
const RECORD_ID: &str = "work:4242@2026-03-14T09:26:53.000Z";

fn next(rx: &Receiver<Message>) -> Message {
    rx.recv_timeout(Duration::from_secs(10))
        .expect("no message from the Child")
}

#[test]
fn the_claim_is_sent_when_the_box_record_is_read_not_when_the_child_exits() {
    let mut fx = Fixture::new("claim");
    let gate = fx.root.join("gate");
    fx.set_var("STAND_IN_REPORT", &format!("{BOX}\n"));
    fx.set_var("STAND_IN_WAIT_FOR", gate.to_str().unwrap());
    let rx = fx.start(Kind::Work);
    assert!(matches!(next(&rx), Message::Started { .. }));
    let Message::Claimed {
        project,
        slot,
        kind,
        issue,
        record_id,
        ..
    } = next(&rx)
    else {
        panic!("expected Claimed after Started");
    };
    assert_eq!(
        (project.as_str(), slot, kind, issue.as_str()),
        ("demo", 1, Kind::Work, "4242")
    );
    assert_eq!(record_id.as_deref(), Some(RECORD_ID));
    fs::write(&gate, "").unwrap();
}

#[test]
fn a_settled_complete_record_ends_the_child_with_that_outcome() {
    let mut fx = Fixture::new("complete");
    let gate = fx.root.join("gate");
    fx.set_var("STAND_IN_REPORT", &format!("{BOX}\n"));
    fx.set_var("STAND_IN_WAIT_FOR", gate.to_str().unwrap());
    fx.set_var("STAND_IN_REPORT_AFTER", &format!("{SETTLED_COMPLETE}\n"));
    let rx = fx.start(Kind::Work);
    let Message::Started {
        start, child_log, ..
    } = next(&rx)
    else {
        panic!("expected Started first");
    };
    let Message::Claimed { at: claimed_at, .. } = next(&rx) else {
        panic!("expected Claimed second");
    };
    assert!(rx.try_recv().is_err(), "nothing else while the Child waits");
    fs::write(&gate, "").unwrap();
    let Message::Ended(end) = next(&rx) else {
        panic!("expected Ended last");
    };
    assert_eq!(end.project, "demo");
    assert_eq!((end.slot, end.kind), (1, Kind::Work));
    assert_eq!(end.issue.as_deref(), Some("4242"));
    assert_eq!(end.start, start);
    assert_eq!(end.claim, Some(claimed_at));
    assert_eq!(
        end.exit,
        Exit::Exited {
            code: Some(0),
            signal: None
        }
    );
    assert_eq!(end.record_id.as_deref(), Some(RECORD_ID));
    assert_eq!(
        end.pr_url.as_deref(),
        Some("https://github.com/example/repo/pull/77")
    );
    assert_eq!(end.child_log, child_log);
    assert_eq!(end.outcome, Some(Outcome::Complete));
    assert!(rx.recv_timeout(Duration::from_millis(200)).is_err());
}

#[test]
fn the_childs_stdout_and_stderr_are_in_the_file_started_named() {
    let mut fx = Fixture::new("log");
    fx.set_var("STAND_IN_STDOUT", "said on stdout\n");
    fx.set_var("STAND_IN_STDERR", "said on stderr\n");
    let rx = fx.start(Kind::Research);
    let Message::Started { child_log, .. } = next(&rx) else {
        panic!("expected Started first");
    };
    assert!(child_log.is_absolute());
    assert!(child_log.starts_with(fx.host.state_root.join("projects").join("demo")));
    let Message::Ended(_) = next(&rx) else {
        panic!("expected Ended");
    };
    let log = fs::read_to_string(&child_log).unwrap();
    assert!(log.contains("said on stdout"), "{log:?}");
    assert!(log.contains("said on stderr"), "{log:?}");
}

#[test]
fn a_held_project_sends_held_and_never_started() {
    let mut fx = Fixture::new("held");
    let secrets = fx.root.join("host.secrets");
    fs::write(&secrets, "OTHER=1\n").unwrap();
    fs::set_permissions(&secrets, fs::Permissions::from_mode(0o600)).unwrap();
    fx.host.secrets_file = Some(secrets);
    fx.project.credential_names = vec!["GH_TOKEN".into()];
    let rx = fx.start(Kind::Work);
    assert_eq!(
        next(&rx),
        Message::Held {
            project: "demo".into(),
            slot: 1,
            missing: vec!["GH_TOKEN".into()],
            files: vec![],
        }
    );
    assert!(rx.recv_timeout(Duration::from_millis(200)).is_err());
    assert!(!fx.root.join("record.json").exists());
}

#[test]
fn the_child_log_path_is_absolute_even_for_a_relative_state_root() {
    let mut fx = Fixture::new("relative");
    // Tests run with the package root as the working directory.
    let relative = PathBuf::from("target").join(fx.root.file_name().unwrap());
    fx.host.state_root = relative.join("state");
    let rx = fx.start(Kind::Work);
    let Message::Started { child_log, .. } = next(&rx) else {
        panic!("expected Started first");
    };
    assert!(child_log.is_absolute(), "{}", child_log.display());
    let Message::Ended(_) = next(&rx) else {
        panic!("expected Ended");
    };
    assert!(child_log.is_file());
    let _ = fs::remove_dir_all(relative);
}

#[test]
fn a_later_box_is_no_second_claim_and_the_exit_never_decides_the_outcome() {
    let mut fx = Fixture::new("retry");
    let retry = BOX.replace(r#""phase":"initial""#, r#""phase":"retry""#);
    let settled = SETTLED_COMPLETE.replace(r#""state":"complete""#, r#""state":"recoverable""#);
    fx.set_var("STAND_IN_REPORT", &format!("{BOX}\n{retry}\n{settled}\n"));
    fx.set_var("STAND_IN_EXIT", "1");
    let rx = fx.start(Kind::Work);
    assert!(matches!(next(&rx), Message::Started { .. }));
    assert!(matches!(next(&rx), Message::Claimed { .. }));
    let Message::Ended(end) = next(&rx) else {
        panic!("expected Ended, not a second Claimed");
    };
    assert_eq!(end.outcome, Some(Outcome::Recoverable));
    assert_eq!(
        end.exit,
        Exit::Exited {
            code: Some(1),
            signal: None
        }
    );

    let mut fx = Fixture::new("silent");
    fx.set_var("STAND_IN_EXIT", "0");
    let rx = fx.start(Kind::Work);
    assert!(matches!(next(&rx), Message::Started { .. }));
    let Message::Ended(end) = next(&rx) else {
        panic!("expected Ended without a Claimed");
    };
    assert_eq!((end.issue, end.claim, end.outcome), (None, None, None));
}
