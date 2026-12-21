use std::collections::BTreeMap;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use katabatic::child::{
    self, Child, Event, Exit, Kind, Message, NoteClass, Outcome, Reason, Settle,
};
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

/// The path of spindrift's own fixture of what its writer produces.
fn spindrift_fixture() -> PathBuf {
    let src = std::env::var("KATABATIC_SPINDRIFT_SRC").expect(
        "KATABATIC_SPINDRIFT_SRC must name the pinned spindrift source; \
         run the tests inside `nix develop .#ci`",
    );
    Path::new(&src).join("dashboard/testdata/report-pipe/records.jsonl")
}

/// The fixture line whose fields include all of `fields`.
fn fixture_line(fields: &[(&str, &str)]) -> String {
    let text = fs::read_to_string(spindrift_fixture()).unwrap();
    text.lines()
        .find(|line| {
            let record: Value = serde_json::from_str(line).unwrap();
            fields.iter().all(|(key, value)| record[*key] == *value)
        })
        .unwrap_or_else(|| panic!("no fixture line with {fields:?}"))
        .to_string()
}

fn fixture_box() -> String {
    fixture_line(&[("event", "box"), ("issue", "4242"), ("phase", "initial")])
}

fn fixture_settled() -> String {
    fixture_line(&[("event", "settled"), ("issue", "4242")])
}

fn fixture_record_id() -> String {
    let record: Value = serde_json::from_str(&fixture_box()).unwrap();
    record["record_id"].as_str().unwrap().to_string()
}

fn next(rx: &Receiver<Message>) -> Message {
    rx.recv_timeout(Duration::from_secs(10))
        .expect("no message from the Child")
}

#[test]
fn the_claim_is_sent_when_the_box_record_is_read_not_when_the_child_exits() {
    let mut fx = Fixture::new("claim");
    let expected_id = fixture_record_id();
    let box_line = fixture_box();
    let gate = fx.root.join("gate");
    fx.set_var("STAND_IN_REPORT", &format!("{box_line}\n"));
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
    assert_eq!(record_id.as_deref(), Some(expected_id.as_str()));
    fs::write(&gate, "").unwrap();
}

#[test]
fn a_settled_complete_record_ends_the_child_with_that_outcome() {
    let mut fx = Fixture::new("complete");
    let expected_id = fixture_record_id();
    let box_line = fixture_box();
    let settled_complete = fixture_settled();
    let gate = fx.root.join("gate");
    fx.set_var("STAND_IN_REPORT", &format!("{box_line}\n"));
    fx.set_var("STAND_IN_WAIT_FOR", gate.to_str().unwrap());
    fx.set_var("STAND_IN_REPORT_AFTER", &format!("{settled_complete}\n"));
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
    assert_eq!(end.record_id.as_deref(), Some(expected_id.as_str()));
    assert_eq!(
        end.pr_url.as_deref(),
        Some("https://github.com/example/repo/pull/77")
    );
    assert_eq!(end.child_log, child_log);
    assert_eq!(end.settle.and_then(|s| s.outcome), Some(Outcome::Complete));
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
    let box_line = fixture_box();
    let settled_complete = fixture_settled();
    let retry = box_line.replace(r#""phase":"initial""#, r#""phase":"retry""#);
    let settled = settled_complete.replace(r#""state":"complete""#, r#""state":"recoverable""#);
    fx.set_var(
        "STAND_IN_REPORT",
        &format!("{box_line}\n{retry}\n{settled}\n"),
    );
    fx.set_var("STAND_IN_EXIT", "1");
    let rx = fx.start(Kind::Work);
    assert!(matches!(next(&rx), Message::Started { .. }));
    assert!(matches!(next(&rx), Message::Claimed { .. }));
    assert!(matches!(next(&rx), Message::Event { .. }));
    let Message::Ended(end) = next(&rx) else {
        panic!("expected Ended, not a second Claimed");
    };
    assert_eq!(
        end.settle.and_then(|s| s.outcome),
        Some(Outcome::Recoverable)
    );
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
    assert_eq!((end.issue, end.claim, end.settle), (None, None, None));
}

#[test]
fn a_settled_failed_record_is_the_outcome_even_when_the_launcher_exits_zero() {
    let mut fx = Fixture::new("failed");
    let box_line = fixture_box();
    let settled_complete = fixture_settled();
    let settled = settled_complete.replace(r#""state":"complete""#, r#""state":"failed""#);
    fx.set_var("STAND_IN_REPORT", &format!("{box_line}\n{settled}\n"));
    fx.set_var("STAND_IN_EXIT", "0");
    let rx = fx.start(Kind::Work);
    assert!(matches!(next(&rx), Message::Started { .. }));
    assert!(matches!(next(&rx), Message::Claimed { .. }));
    let Message::Ended(end) = next(&rx) else {
        panic!("expected Ended");
    };
    assert_eq!(end.settle.and_then(|s| s.outcome), Some(Outcome::Failed));
}

#[test]
fn a_relative_pass_log_is_published_under_the_state_directory() {
    let mut fx = Fixture::new("passlog");
    let box_line = fixture_box();
    let settled_complete = fixture_settled();
    fx.set_var(
        "STAND_IN_REPORT",
        &format!("{box_line}\n{settled_complete}\n"),
    );
    let rx = fx.start(Kind::Work);
    let state = fx.host.state_root.join("projects").join("demo");
    let expected = state.join(".spindrift/logs/issue-4242.log");
    assert!(matches!(next(&rx), Message::Started { .. }));
    let Message::Claimed { pass_log, .. } = next(&rx) else {
        panic!("expected Claimed");
    };
    assert_eq!(pass_log, Some(expected.clone()));
    let Message::Ended(end) = next(&rx) else {
        panic!("expected Ended");
    };
    assert_eq!(end.pass_logs, vec![expected]);
}

#[test]
fn a_later_box_is_an_event_with_its_phase_and_pass_log_and_the_end_lists_every_pass_log() {
    let mut fx = Fixture::new("fixpass");
    let box_line = fixture_box();
    let fix = box_line
        .replace(r#""phase":"initial""#, r#""phase":"fix-pass-1""#)
        .replace("issue-4242.log", "issue-4242-fix-1.log");
    fx.set_var("STAND_IN_REPORT", &format!("{box_line}\n{fix}\n"));
    let rx = fx.start(Kind::Work);
    let logs = fx
        .host
        .state_root
        .join("projects")
        .join("demo")
        .join(".spindrift/logs");
    assert!(matches!(next(&rx), Message::Started { .. }));
    assert!(matches!(next(&rx), Message::Claimed { .. }));
    assert_eq!(
        next(&rx),
        Message::Event {
            project: "demo".into(),
            slot: 1,
            event: Event::Box {
                phase: "fix-pass-1".into(),
                pass_log: Some(logs.join("issue-4242-fix-1.log")),
            },
        }
    );
    let Message::Ended(end) = next(&rx) else {
        panic!("expected Ended");
    };
    assert_eq!(
        end.pass_logs,
        [
            logs.join("issue-4242.log"),
            logs.join("issue-4242-fix-1.log")
        ]
    );
}

fn event(event: Event) -> Message {
    Message::Event {
        project: "demo".into(),
        slot: 1,
        event,
    }
}

#[test]
fn records_that_decide_nothing_are_reported_and_change_neither_claim_nor_outcome() {
    let mut fx = Fixture::new("events");
    let box_line = fixture_box();
    let settled_complete = fixture_settled();
    let report = [
        r#"{"v":1,"event":"image_build","state":"started"}"#,
        r#"{"v":1,"event":"image_build","state":"finished"}"#,
        box_line.as_str(),
        r#"{"v":1,"event":"model","issue":"4242","model":"claude-sonnet-5-5","model_role":"main"}"#,
        settled_complete.as_str(),
    ]
    .join("\n");
    fx.set_var("STAND_IN_REPORT", &format!("{report}\n"));
    let rx = fx.start(Kind::Work);
    assert!(matches!(next(&rx), Message::Started { .. }));
    assert_eq!(next(&rx), event(Event::ImageBuildStarted));
    assert_eq!(next(&rx), event(Event::ImageBuildFinished));
    assert!(matches!(next(&rx), Message::Claimed { .. }));
    assert_eq!(
        next(&rx),
        event(Event::Model {
            model: "claude-sonnet-5-5".into(),
            role: "main".into()
        })
    );
    let Message::Ended(end) = next(&rx) else {
        panic!("expected Ended");
    };
    assert_eq!(end.issue.as_deref(), Some("4242"));
    assert_eq!(end.settle.and_then(|s| s.outcome), Some(Outcome::Complete));
}

#[test]
fn a_line_that_is_not_utf8_is_skipped_and_the_claim_still_comes() {
    let mut fx = Fixture::new("binary");
    let box_line = fixture_box();
    let settled_complete = fixture_settled();
    let file = fx.root.join("report");
    let mut bytes = b"\xff\xfe not text\n".to_vec();
    bytes.extend_from_slice(format!("{box_line}\n{settled_complete}\n").as_bytes());
    fs::write(&file, bytes).unwrap();
    fx.set_var("STAND_IN_REPORT_FILE", file.to_str().unwrap());
    let rx = fx.start(Kind::Work);
    assert!(matches!(next(&rx), Message::Started { .. }));
    assert!(matches!(next(&rx), Message::Claimed { .. }));
    let Message::Ended(end) = next(&rx) else {
        panic!("expected Ended");
    };
    assert_eq!(end.settle.and_then(|s| s.outcome), Some(Outcome::Complete));
}

#[test]
fn the_fixture_spindrifts_own_writer_produces_is_decoded() {
    let fixture = spindrift_fixture();
    let mut fx = Fixture::new("fixture");
    let expected_id = fixture_record_id();
    fx.set_var("STAND_IN_REPORT_FILE", fixture.to_str().unwrap());
    let rx = fx.start(Kind::Work);
    let logs = fx
        .host
        .state_root
        .join("projects")
        .join("demo")
        .join(".spindrift/logs");
    let log = |name: &str| logs.join(name);

    assert!(matches!(next(&rx), Message::Started { .. }));
    let Message::Claimed {
        issue,
        record_id,
        pass_log,
        ..
    } = next(&rx)
    else {
        panic!("expected Claimed");
    };
    assert_eq!(issue, "4242");
    assert_eq!(record_id.as_deref(), Some(expected_id.as_str()));
    assert_eq!(pass_log, Some(log("issue-4242.log")));

    let expected = [
        Event::Box {
            phase: "fix-pass-1".into(),
            pass_log: Some(log("issue-4242-fix-1.log")),
        },
        Event::Box {
            phase: "conflict-resolve".into(),
            pass_log: Some(log("issue-4242-conflict.log")),
        },
        Event::Model {
            model: "claude-sonnet-5-5".into(),
            role: "main".into(),
        },
        Event::CiWait {
            pr_url: "https://github.com/example/repo/pull/77".into(),
            run_url: None,
        },
        Event::CiWait {
            pr_url: "https://github.com/example/repo/pull/77".into(),
            run_url: Some("https://github.com/example/repo/actions/runs/9001".into()),
        },
        Event::ImageBuildStarted,
        Event::ImageBuildFinished,
    ];
    for want in expected {
        assert_eq!(next(&rx), event(want));
    }
    let Message::Ended(end) = next(&rx) else {
        panic!("expected Ended, with no second Claimed");
    };
    assert_eq!(end.settle.and_then(|s| s.outcome), Some(Outcome::Complete));
    assert_eq!(
        end.pr_url.as_deref(),
        Some("https://github.com/example/repo/pull/77")
    );
    assert_eq!(end.record_id.as_deref(), Some(expected_id.as_str()));
    assert_eq!(
        end.pass_logs,
        [
            log("issue-4242.log"),
            log("issue-4242-fix-1.log"),
            log("issue-4242-conflict.log")
        ]
    );
}

/// `box_line` with an unknown field sized so the line, newline included, is `total` bytes.
fn padded_to(box_line: &str, total: usize) -> String {
    let without_pad = box_line.trim_end_matches('}').to_string() + r#","pad":""}"#;
    let fill = total - 1 - without_pad.len();
    let line = without_pad.replace(r#""pad":"""#, &format!(r#""pad":"{}""#, "x".repeat(fill)));
    assert_eq!(line.len() + 1, total);
    line
}

#[test]
fn a_line_over_the_maximum_is_skipped_and_the_next_record_is_still_read() {
    let mut fx = Fixture::new("overlong");
    let box_line = fixture_box();
    let other = box_line.replace(r#""issue":"4242""#, r#""issue":"9999""#);
    let oversized = padded_to(&other, 4097);
    fx.set_var("STAND_IN_REPORT", &format!("{oversized}\n{box_line}\n"));
    let rx = fx.start(Kind::Work);
    assert!(matches!(next(&rx), Message::Started { .. }));
    let Message::Claimed { issue, .. } = next(&rx) else {
        panic!("expected Claimed");
    };
    assert_eq!(issue, "4242");
}

#[test]
fn a_line_of_exactly_the_maximum_is_still_read() {
    let mut fx = Fixture::new("maxline");
    let exact = padded_to(&fixture_box(), 4096);
    fx.set_var("STAND_IN_REPORT", &format!("{exact}\n"));
    let rx = fx.start(Kind::Work);
    assert!(matches!(next(&rx), Message::Started { .. }));
    let Message::Claimed { issue, .. } = next(&rx) else {
        panic!("expected Claimed");
    };
    assert_eq!(issue, "4242");
}

fn ended_without_claim(fx: &Fixture) -> child::End {
    let rx = fx.start(Kind::Work);
    assert!(matches!(next(&rx), Message::Started { .. }));
    let Message::Ended(end) = next(&rx) else {
        panic!("expected Ended straight after Started");
    };
    end
}

#[test]
fn an_exit_with_nothing_to_do_and_no_claim_is_reported_as_that_reason() {
    let mut fx = Fixture::new("nothing-to-do");
    fx.set_var("STAND_IN_EXIT", "2");
    let end = ended_without_claim(&fx);
    assert_eq!(end.claim, None);
    assert_eq!(
        end.exit,
        Exit::Exited {
            code: Some(2),
            signal: None
        }
    );
    assert_eq!(end.reason, Some(Reason::NothingToDo));
}

#[test]
fn each_other_exit_without_a_claim_is_its_own_reason() {
    for (code, reason) in [
        (3, Reason::NoneDispatchable),
        (6, Reason::ConfigInvalid),
        (7, Reason::StoppedOnRequest),
        (8, Reason::BoxAbsent),
    ] {
        let mut fx = Fixture::new("reason");
        fx.set_var("STAND_IN_EXIT", &code.to_string());
        let end = ended_without_claim(&fx);
        assert_eq!(end.reason, Some(reason), "exit code {code}");
    }
}

#[test]
fn an_exit_code_outside_the_table_with_no_claim_is_failed() {
    for code in [0, 1, 4, 5, 99] {
        let mut fx = Fixture::new("failed");
        fx.set_var("STAND_IN_EXIT", &code.to_string());
        let end = ended_without_claim(&fx);
        assert_eq!(end.reason, Some(Reason::Failed), "exit code {code}");
    }
}

#[test]
fn a_stand_in_killed_by_a_signal_before_its_claim_is_a_signal_with_no_claim_and_no_reason() {
    let mut fx = Fixture::new("killed");
    fx.set_var("STAND_IN_KILL", "9");
    let end = ended_without_claim(&fx);
    assert_eq!(end.claim, None);
    assert_eq!(
        end.exit,
        Exit::Exited {
            code: None,
            signal: Some(9)
        }
    );
    assert_eq!(end.reason, None);
}

fn ended_after_claim(fx: &Fixture) -> child::End {
    let rx = fx.start(Kind::Work);
    assert!(matches!(next(&rx), Message::Started { .. }));
    assert!(matches!(next(&rx), Message::Claimed { .. }));
    let Message::Ended(end) = next(&rx) else {
        panic!("expected Ended after Claimed");
    };
    end
}

#[test]
fn a_child_that_claims_and_exits_without_settling_is_claimed_with_no_settle() {
    let mut fx = Fixture::new("claim-only");
    fx.set_var("STAND_IN_REPORT", &format!("{}\n", fixture_box()));
    fx.set_var("STAND_IN_EXIT", "1");
    let end = ended_after_claim(&fx);
    assert_eq!(end.issue.as_deref(), Some("4242"));
    assert!(end.claim.is_some());
    assert_eq!(end.settle, None);
}

#[test]
fn a_stand_in_killed_by_a_signal_after_its_claim_is_claimed_killed_with_no_settle() {
    let mut fx = Fixture::new("claim-then-killed");
    fx.set_var("STAND_IN_REPORT", &format!("{}\n", fixture_box()));
    fx.set_var("STAND_IN_KILL", "9");
    let end = ended_after_claim(&fx);
    assert!(end.claim.is_some());
    assert_eq!(
        end.exit,
        Exit::Exited {
            code: None,
            signal: Some(9)
        }
    );
    assert_eq!(end.reason, None);
    assert_eq!(end.settle, None);
}

/// A settled record for the fixture's claimed issue with `note` on it.
fn settled_with_note(state: &str, note: &str) -> String {
    fixture_settled()
        .replace(r#""state":"complete""#, &format!(r#""state":"{state}""#))
        .replace(
            r#""note":"merged after one fix pass""#,
            &format!(r#""note":"{note}""#),
        )
}

#[test]
fn a_settle_with_the_budget_exhausted_note_is_reported_with_that_note_class() {
    let mut fx = Fixture::new("budget");
    let settled = settled_with_note("failed", "budget-exhausted: spent 12 of 10 passes");
    fx.set_var(
        "STAND_IN_REPORT",
        &format!("{}\n{settled}\n", fixture_box()),
    );
    fx.set_var("STAND_IN_EXIT", "1");
    let end = ended_after_claim(&fx);
    assert_eq!(
        end.settle,
        Some(Settle {
            outcome: Some(Outcome::Failed),
            note: Some(NoteClass::BudgetExhausted)
        })
    );
}

#[test]
fn a_settle_with_the_limit_give_up_note_is_reported_with_that_note_class() {
    let mut fx = Fixture::new("limit");
    let settled = settled_with_note(
        "failed",
        "limit-exhausted: model-account limit still in force after 3 hold(s)",
    );
    fx.set_var(
        "STAND_IN_REPORT",
        &format!("{}\n{settled}\n", fixture_box()),
    );
    fx.set_var("STAND_IN_EXIT", "1");
    let end = ended_after_claim(&fx);
    assert_eq!(
        end.settle,
        Some(Settle {
            outcome: Some(Outcome::Failed),
            note: Some(NoteClass::LimitGiveUp)
        })
    );
}

#[test]
fn a_plain_failed_settle_and_one_with_another_note_have_no_note_class() {
    for note in [
        "",
        "fix-failed: fix pass 1 exited non-zero",
        "limit-exhausted",
    ] {
        let mut fx = Fixture::new("no-class");
        let settled = settled_with_note("failed", note);
        fx.set_var(
            "STAND_IN_REPORT",
            &format!("{}\n{settled}\n", fixture_box()),
        );
        fx.set_var("STAND_IN_EXIT", "1");
        let end = ended_after_claim(&fx);
        assert_eq!(
            end.settle,
            Some(Settle {
                outcome: Some(Outcome::Failed),
                note: None
            }),
            "note {note:?}"
        );
    }
}
