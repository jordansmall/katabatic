use std::collections::BTreeMap;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use katabatic::child::{
    self, Child, Event, Exit, Kind, Message, NoteClass, Outcome, Reason, RecoverOutcome, Settle,
    Stop,
};
use katabatic::child_record;
use katabatic::launch::{self, Host, Project};
use katabatic::subject::Subject;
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
            secret_command_bins: vec![],
            extra_vars,
            git_config: root.join("gitconfig"),
            secrets_file: None,
        };
        let project = Project {
            name: "demo".into(),
            launcher: stand_in(),
            runtime_bin: root.join("runtime-bin"),
            helper_bins: vec![],
            credentials: vec![],
            optional: vec![],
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
        self.start_within(kind, Duration::from_secs(30))
    }

    fn start_within(&self, kind: Kind, time_limit: Duration) -> Receiver<Message> {
        self.start_stoppable(kind, time_limit).1
    }

    fn start_stoppable(&self, kind: Kind, time_limit: Duration) -> (Stop, Receiver<Message>) {
        self.start_aborting(kind, time_limit, child::ABORT_WAIT)
    }

    fn start_aborting(
        &self,
        kind: Kind,
        time_limit: Duration,
        abort_wait: Duration,
    ) -> (Stop, Receiver<Message>) {
        let (tx, rx) = mpsc::channel();
        let stop = child::start(
            &self.host,
            &self.project,
            Child {
                slot: 1,
                kind,
                time_limit,
                abort_wait,
            },
            launch::read_credentials(&self.host, &self.project),
            tx,
        )
        .unwrap();
        (stop, rx)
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
    // A recover Child also adopts the issues a dead launcher stranded.
    for (kind, name, extra) in [
        (Kind::Work, "dispatch", &[][..]),
        (Kind::Research, "research", &[][..]),
        (Kind::Recover, "recover", &["--include-stranded"][..]),
    ] {
        let fx = Fixture::new(name);
        let _rx = fx.start(kind);
        let record = fx.record();
        let mut args = vec![
            name,
            "--max-jobs",
            "1",
            "--max-parallel",
            "1",
            "--continuous-dispatch=0",
            "--no-build",
        ];
        args.extend(extra);
        let received = strings(&record["args"]);
        assert_eq!(received, args);
        // Redundant with the exact match above; kept to state that a Child
        // never gets the probe's cache and always reads fresh (#464).
        assert!(!received.iter().any(|a| a == "--answer-cache"), "{name}");
        assert_eq!(record["env"]["SPINDRIFT_SKIP_LATE_MERGE_SWEEP"], "1");
        assert_eq!(record["env"]["SPINDRIFT_REPORT_FD"], "3");
        assert_eq!(
            record["env"]["GIT_CONFIG_GLOBAL"],
            fx.host.git_config.to_str().unwrap()
        );
        assert_eq!(record["env"]["GIT_CONFIG_NOSYSTEM"], "1");
        assert!(record["fds"].as_array().unwrap().iter().any(|fd| fd == 3));
        assert_eq!(record["report_fd_is_pipe"], true);
    }
}

/// The path of spindrift's own fixture of what its writer produces.
fn spindrift_fixture(file: &str) -> PathBuf {
    let src = std::env::var("KATABATIC_SPINDRIFT_SRC").expect(
        "KATABATIC_SPINDRIFT_SRC must name the pinned spindrift source; \
         run the tests inside `nix develop .#ci`",
    );
    Path::new(&src)
        .join("dashboard/testdata/report-pipe")
        .join(file)
}

/// The fixture line whose fields include all of `fields`.
fn fixture_line(fields: &[(&str, &str)]) -> String {
    let text = fs::read_to_string(spindrift_fixture("records.jsonl")).unwrap();
    text.lines()
        .find(|line| {
            let record: Value = serde_json::from_str(line).unwrap();
            fields.iter().all(|(key, value)| record[*key] == *value)
        })
        .unwrap_or_else(|| panic!("no fixture line with {fields:?}"))
        .to_string()
}

/// A limit-wait line of the writer's golden for records the dashboard ignores, with or without
/// a reset time.
fn fixture_limit_wait(with_reset: bool) -> String {
    let text = fs::read_to_string(spindrift_fixture("daemon-ignored.jsonl")).unwrap();
    text.lines()
        .find(|line| {
            let record: Value = serde_json::from_str(line).unwrap();
            record["event"] == "limit_wait" && record.get("reset_at").is_some() == with_reset
        })
        .unwrap_or_else(|| panic!("no limit_wait fixture line (with reset: {with_reset})"))
        .to_string()
}

fn fixture_box() -> String {
    fixture_line(&[("event", "box"), ("issue", "4242"), ("phase", "initial")])
}

fn fixture_recover_box() -> String {
    fixture_line(&[("event", "box"), ("phase", "recover")])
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

/// The `Merged` that the fixture's merged `settled` line sends ahead of `Ended`, then the message after it.
fn next_after_merged(rx: &Receiver<Message>) -> Message {
    assert_eq!(
        next(rx),
        Message::Merged {
            project: "demo".into(),
            slot: 1,
            issue: "4242".into(),
            pr_url: Some("https://github.com/example/repo/pull/77".into()),
        }
    );
    next(rx)
}

fn labels_until_ended(rx: &Receiver<Message>) -> Vec<&'static str> {
    let mut seen = Vec::new();
    loop {
        let message = next(rx);
        let done = matches!(message, Message::Ended(_));
        seen.push(match message {
            Message::Started { .. } => "started",
            Message::Claimed { .. } => "claimed",
            Message::WaitBegan { .. } => "began",
            Message::WaitEnded { .. } => "ended",
            Message::Event { .. } => "box",
            Message::Ended(_) => "exit",
            other => panic!("unexpected {other:?}"),
        });
        if done {
            return seen;
        }
    }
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
        subject,
        record_id,
        ..
    } = next(&rx)
    else {
        panic!("expected Claimed after Started");
    };
    assert_eq!(
        (project.as_str(), slot, kind, subject),
        ("demo", 1, Kind::Work, Subject::Issue("4242".into()))
    );
    assert_eq!(record_id.as_deref(), Some(expected_id.as_str()));
    fs::write(&gate, "").unwrap();
}

/// The `WaitBegan` for a Child that claims and then reads a limit-wait record, and the record.
fn wait_began_for(name: &str, with_reset: bool) -> (Message, Value) {
    let mut fx = Fixture::new(name);
    let gate = fx.root.join("gate");
    let line = fixture_limit_wait(with_reset);
    fx.set_var("STAND_IN_REPORT", &format!("{}\n{line}\n", fixture_box()));
    fx.set_var("STAND_IN_WAIT_FOR", gate.to_str().unwrap());
    let rx = fx.start(Kind::Work);
    assert!(matches!(next(&rx), Message::Started { .. }));
    assert!(matches!(next(&rx), Message::Claimed { .. }));
    let began = next(&rx);
    fs::write(&gate, "").unwrap();
    (began, serde_json::from_str(&line).unwrap())
}

#[test]
fn a_limit_wait_record_is_reported_with_its_reset_time() {
    let (began, record) = wait_began_for("wait-reset", true);
    let reset_at = record["reset_at"].as_str().unwrap().to_string();
    assert_eq!(
        began,
        Message::WaitBegan {
            project: "demo".to_string(),
            slot: 1,
            reset_at: Some(reset_at),
        }
    );
}

#[test]
fn a_limit_wait_record_without_a_reset_time_is_reported_without_one() {
    let (began, _) = wait_began_for("wait-no-reset", false);
    assert_eq!(
        began,
        Message::WaitBegan {
            project: "demo".to_string(),
            slot: 1,
            reset_at: None,
        }
    );
}

#[test]
fn a_box_record_after_a_limit_wait_ends_the_wait_and_is_not_a_second_claim() {
    let mut fx = Fixture::new("wait-resumed");
    let gate = fx.root.join("gate");
    let box_line = fixture_box();
    fx.set_var(
        "STAND_IN_REPORT",
        &format!("{box_line}\n{}\n", fixture_limit_wait(false)),
    );
    fx.set_var("STAND_IN_WAIT_FOR", gate.to_str().unwrap());
    fx.set_var("STAND_IN_REPORT_AFTER", &format!("{box_line}\n"));
    let rx = fx.start(Kind::Work);
    assert!(matches!(next(&rx), Message::Started { .. }));
    assert!(matches!(next(&rx), Message::Claimed { .. }));
    assert!(matches!(next(&rx), Message::WaitBegan { .. }));
    fs::write(&gate, "").unwrap();
    assert_eq!(
        next(&rx),
        Message::WaitEnded {
            project: "demo".to_string(),
            slot: 1,
        }
    );
    assert!(matches!(
        next(&rx),
        Message::Event {
            event: Event::Box { .. },
            ..
        }
    ));
    assert!(matches!(next(&rx), Message::Ended(_)));
}

#[test]
fn a_box_record_for_another_issue_after_a_limit_wait_ends_the_wait_and_reports_nothing_else() {
    let mut fx = Fixture::new("wait-other-box");
    let mut other: Value = serde_json::from_str(&fixture_box()).unwrap();
    other["issue"] = Value::from("9999");
    fx.set_var(
        "STAND_IN_REPORT",
        &format!(
            "{}\n{}\n{other}\n{}\n",
            fixture_box(),
            fixture_limit_wait(false),
            fixture_line(&[("event", "ci_wait")])
        ),
    );
    let rx = fx.start(Kind::Work);
    assert_eq!(
        labels_until_ended(&rx),
        ["started", "claimed", "began", "ended", "box", "exit"]
    );
}

#[test]
fn a_limit_wait_record_while_a_wait_is_open_begins_no_second_wait() {
    let mut fx = Fixture::new("wait-doubled");
    let wait = fixture_limit_wait(false);
    fx.set_var(
        "STAND_IN_REPORT",
        &format!("{}\n{wait}\n{wait}\n", fixture_box()),
    );
    let rx = fx.start(Kind::Work);
    assert_eq!(
        labels_until_ended(&rx),
        ["started", "claimed", "began", "ended", "exit"]
    );
}

#[test]
fn a_limit_wait_record_before_the_first_box_is_ended_by_it_and_the_box_is_the_one_claim() {
    let mut fx = Fixture::new("wait-before-claim");
    fx.set_var(
        "STAND_IN_REPORT",
        &format!("{}\n{}\n", fixture_limit_wait(false), fixture_box()),
    );
    let rx = fx.start(Kind::Work);
    assert_eq!(
        labels_until_ended(&rx),
        ["started", "began", "ended", "claimed", "exit"]
    );
}

#[test]
fn a_child_that_exits_while_waiting_ends_the_wait_just_before_it_ends() {
    let mut fx = Fixture::new("wait-then-exit");
    fx.set_var(
        "STAND_IN_REPORT",
        &format!("{}\n{}\n", fixture_box(), fixture_limit_wait(true)),
    );
    let rx = fx.start(Kind::Work);
    assert!(matches!(next(&rx), Message::Started { .. }));
    assert!(matches!(next(&rx), Message::Claimed { .. }));
    assert!(matches!(next(&rx), Message::WaitBegan { .. }));
    assert_eq!(
        next(&rx),
        Message::WaitEnded {
            project: "demo".to_string(),
            slot: 1,
        }
    );
    assert!(matches!(next(&rx), Message::Ended(_)));
}

#[test]
fn a_child_that_waits_twice_reports_two_waits_and_one_claim() {
    let mut fx = Fixture::new("wait-twice");
    let (box_line, wait) = (fixture_box(), fixture_limit_wait(false));
    fx.set_var(
        "STAND_IN_REPORT",
        &format!("{box_line}\n{wait}\n{box_line}\n{wait}\n{box_line}\n"),
    );
    let rx = fx.start(Kind::Work);
    let seen = labels_until_ended(&rx);
    assert_eq!(
        seen,
        [
            "started", "claimed", "began", "ended", "box", "began", "ended", "box", "exit"
        ]
    );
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
    let Message::Ended(end) = next_after_merged(&rx) else {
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
fn a_child_released_after_its_claim_and_taken_up_reports_its_settle_and_end_once() {
    let mut fx = Fixture::new("take-up");
    let gate = fx.root.join("gate");
    fx.set_var("STAND_IN_REPORT", &format!("{}\n", fixture_box()));
    fx.set_var("STAND_IN_WAIT_FOR", gate.to_str().unwrap());
    fx.set_var("STAND_IN_REPORT_AFTER", &format!("{}\n", fixture_settled()));
    let (stop, first) = fx.start_stoppable(Kind::Work, Duration::from_secs(30));
    let Message::Started {
        start, child_log, ..
    } = next(&first)
    else {
        panic!("expected Started first");
    };
    let Message::Claimed {
        at: claimed_at,
        pass_log,
        ..
    } = next(&first)
    else {
        panic!("expected Claimed second");
    };
    let pass_log = pass_log.expect("the fixture's Box has a pass log");

    let second = release_and_take_up(&fx, &stop);
    fs::write(&gate, "").unwrap();

    let Message::Ended(end) = next_after_merged(&second) else {
        panic!("expected Ended from the new supervisor");
    };
    assert_eq!(end.issue.as_deref(), Some("4242"));
    assert_eq!((end.start, end.claim), (start, Some(claimed_at)));
    assert_eq!(end.child_log, child_log);
    assert_eq!(end.pass_logs, vec![pass_log]);
    assert_eq!(end.settle.and_then(|s| s.outcome), Some(Outcome::Complete));
    assert_eq!(
        end.exit,
        Exit::Exited {
            code: Some(0),
            signal: None
        }
    );
    assert!(second.recv_timeout(Duration::from_millis(200)).is_err());
    assert!(first.recv_timeout(Duration::from_millis(200)).is_err());
}

#[test]
fn a_child_released_while_waiting_and_taken_up_reports_the_waits_end() {
    let mut fx = Fixture::new("take-up-waiting");
    let gate = fx.root.join("gate");
    let box_line = fixture_box();
    fx.set_var(
        "STAND_IN_REPORT",
        &format!("{box_line}\n{}\n", fixture_limit_wait(false)),
    );
    fx.set_var("STAND_IN_WAIT_FOR", gate.to_str().unwrap());
    fx.set_var("STAND_IN_REPORT_AFTER", &format!("{box_line}\n"));
    let (stop, first) = fx.start_stoppable(Kind::Work, Duration::from_secs(30));
    assert!(matches!(next(&first), Message::Started { .. }));
    assert!(matches!(next(&first), Message::Claimed { .. }));
    assert!(matches!(next(&first), Message::WaitBegan { .. }));

    let second = release_and_take_up(&fx, &stop);
    fs::write(&gate, "").unwrap();

    assert_eq!(
        next(&second),
        Message::WaitEnded {
            project: "demo".to_string(),
            slot: 1,
        }
    );
    assert!(matches!(
        next(&second),
        Message::Event {
            event: Event::Box { .. },
            ..
        }
    ));
    assert!(matches!(next(&second), Message::Ended(_)));
    assert!(second.recv_timeout(Duration::from_millis(200)).is_err());
    assert!(first.recv_timeout(Duration::from_millis(200)).is_err());
}

#[test]
fn a_child_released_while_waiting_reports_the_waits_end_after_its_crossing_is_written_and_read() {
    let mut fx = Fixture::new("take-up-waiting-crossed");
    let gate = fx.root.join("gate");
    let box_line = fixture_box();
    fx.set_var(
        "STAND_IN_REPORT",
        &format!("{box_line}\n{}\n", fixture_limit_wait(false)),
    );
    fx.set_var("STAND_IN_WAIT_FOR", gate.to_str().unwrap());
    fx.set_var("STAND_IN_REPORT_AFTER", &format!("{box_line}\n"));
    let (stop, first) = fx.start_stoppable(Kind::Work, Duration::from_secs(30));
    assert!(matches!(next(&first), Message::Started { .. }));
    assert!(matches!(next(&first), Message::Claimed { .. }));
    assert!(matches!(next(&first), Message::WaitBegan { .. }));

    let released = stop.release().expect("a running Child can be released");
    let record = child_record::Record {
        id: 1,
        child_id: None,
        project: fx.project.name.clone(),
        kind: "work".to_string(),
        slot: 1,
        build: fx.root.clone(),
        launcher_pid: released.pid,
        launcher_token: child_record::Token(0),
        started_at: 0,
        claimed: true,
        issue: None,
        source: None,
        log: released.child_log.clone(),
        pin: String::new(),
        spindrift_version: String::new(),
        model_acct: None,
        configuration_revision: None,
        crossing: Some(Box::new(child_record::Crossing::of(
            &released,
            std::process::id(),
            child_record::Token(0),
        ))),
    };
    let written = serde_json::to_string(&record).unwrap();
    let mut read: child_record::Record = serde_json::from_str(&written).unwrap();
    let crossing = *read.crossing.take().unwrap();
    let second = take_up_released(&fx, read.released(crossing, released.report_pipe));
    fs::write(&gate, "").unwrap();

    assert_eq!(
        next(&second),
        Message::WaitEnded {
            project: "demo".to_string(),
            slot: 1,
        }
    );
    assert!(matches!(
        next(&second),
        Message::Event {
            event: Event::Box { .. },
            ..
        }
    ));
}

#[test]
fn a_child_released_while_waiting_that_then_exits_ends_the_wait_just_before_it_ends() {
    let mut fx = Fixture::new("take-up-waiting-exit");
    let gate = fx.root.join("gate");
    fx.set_var(
        "STAND_IN_REPORT",
        &format!("{}\n{}\n", fixture_box(), fixture_limit_wait(false)),
    );
    fx.set_var("STAND_IN_WAIT_FOR", gate.to_str().unwrap());
    let (stop, first) = fx.start_stoppable(Kind::Work, Duration::from_secs(30));
    assert!(matches!(next(&first), Message::Started { .. }));
    assert!(matches!(next(&first), Message::Claimed { .. }));
    assert!(matches!(next(&first), Message::WaitBegan { .. }));

    let second = release_and_take_up(&fx, &stop);
    fs::write(&gate, "").unwrap();

    assert_eq!(
        next(&second),
        Message::WaitEnded {
            project: "demo".to_string(),
            slot: 1,
        }
    );
    assert!(matches!(next(&second), Message::Ended(_)));
    assert!(second.recv_timeout(Duration::from_millis(200)).is_err());
    assert!(first.recv_timeout(Duration::from_millis(200)).is_err());
}

/// Releases `stop`'s Child and has a new supervisor take it up, returning that supervisor's channel.
fn release_and_take_up(fx: &Fixture, stop: &Stop) -> Receiver<Message> {
    let released = stop.release().expect("a running Child can be released");
    take_up_released(fx, released)
}

fn take_up_released(fx: &Fixture, released: child::Released) -> Receiver<Message> {
    let (tx, rx) = mpsc::channel();
    let _taken = child::take_up(
        &fx.project.name,
        Child {
            slot: 1,
            kind: Kind::Work,
            time_limit: Duration::from_secs(30),
            abort_wait: child::ABORT_WAIT,
        },
        released,
        tx,
    )
    .unwrap();
    rx
}

#[test]
fn a_child_released_before_its_claim_reports_its_claim_after_it_is_taken_up() {
    let mut fx = Fixture::new("take-up-early");
    let gate = fx.root.join("gate");
    fx.set_var("STAND_IN_WAIT_FOR", gate.to_str().unwrap());
    fx.set_var("STAND_IN_REPORT_AFTER", &format!("{}\n", fixture_box()));
    let (stop, first) = fx.start_stoppable(Kind::Work, Duration::from_secs(30));
    assert!(matches!(next(&first), Message::Started { .. }));

    let second = release_and_take_up(&fx, &stop);
    fs::write(&gate, "").unwrap();

    let Message::Claimed {
        subject, pass_log, ..
    } = next(&second)
    else {
        panic!("expected Claimed from the new supervisor");
    };
    assert_eq!(subject, Subject::Issue("4242".into()));
    let pass_log = pass_log.expect("the fixture's Box has a pass log");
    let Message::Ended(end) = next(&second) else {
        panic!("expected Ended after Claimed");
    };
    assert_eq!(end.issue.as_deref(), Some("4242"));
    assert_eq!(end.pass_logs, vec![pass_log]);
    assert!(second.recv_timeout(Duration::from_millis(200)).is_err());
    assert!(first.recv_timeout(Duration::from_millis(200)).is_err());
}

#[test]
fn a_record_half_written_at_the_release_is_reported_once_whole_after_the_take_up() {
    let mut fx = Fixture::new("take-up-midway");
    let gate = fx.root.join("gate");
    let at_gate = fx.root.join("at-gate");
    let box_line = fixture_box();
    let (head, tail) = box_line.split_at(box_line.len() / 2);
    fx.set_var("STAND_IN_REPORT", head);
    fx.set_var("STAND_IN_AT_GATE", at_gate.to_str().unwrap());
    fx.set_var("STAND_IN_WAIT_FOR", gate.to_str().unwrap());
    fx.set_var("STAND_IN_REPORT_AFTER", &format!("{tail}\n"));
    let (stop, first) = fx.start_stoppable(Kind::Work, Duration::from_secs(30));
    assert!(matches!(next(&first), Message::Started { .. }));
    wait_for_file(&at_gate);
    // The first supervisor's reader has to have taken the half record from the pipe by now.
    thread::sleep(Duration::from_millis(300));

    let released = stop.release().expect("a running Child can be released");
    // Else the half could still be in the pipe, and the test would not cover the handoff.
    assert_eq!(released.unread, head.as_bytes());
    let second = take_up_released(&fx, released);
    fs::write(&gate, "").unwrap();

    let Message::Claimed {
        subject, record_id, ..
    } = next(&second)
    else {
        panic!("expected the whole record as Claimed, first");
    };
    assert_eq!(subject, Subject::Issue("4242".into()));
    assert_eq!(record_id.as_deref(), Some(fixture_record_id().as_str()));
    let Message::Ended(end) = next(&second) else {
        panic!("expected Ended after the one Claimed");
    };
    assert_eq!(end.issue.as_deref(), Some("4242"));
    assert!(second.recv_timeout(Duration::from_millis(200)).is_err());
    assert!(first.recv_timeout(Duration::from_millis(200)).is_err());
}

#[test]
fn the_rest_of_an_over_long_line_is_still_dropped_after_the_take_up() {
    let mut fx = Fixture::new("take-up-skipping");
    let gate = fx.root.join("gate");
    let box_line = fixture_box();
    let other = box_line.replace(r#""issue":"4242""#, r#""issue":"9999""#);
    let oversized = padded_to(&other, 4200);
    // Cut past the maximum, so the first supervisor clips the line before the rest is written.
    let (head, rest) = oversized.split_at(4100);
    fx.set_var("STAND_IN_REPORT", head);
    fx.set_var("STAND_IN_WAIT_FOR", gate.to_str().unwrap());
    fx.set_var("STAND_IN_REPORT_AFTER", &format!("{rest}\n{box_line}\n"));
    let (stop, first) = fx.start_stoppable(Kind::Work, Duration::from_secs(30));
    assert!(matches!(next(&first), Message::Started { .. }));
    // The clipped line is reported once the reader has begun skipping, so the release finds it so.
    assert_eq!(
        next(&first),
        event(Event::Undecodable {
            line: oversized[..4096].to_string()
        })
    );

    let released = stop.release().expect("a running Child can be released");
    assert!(released.skipping);
    let second = take_up_released(&fx, released);
    fs::write(&gate, "").unwrap();

    // The tail of the line is no record; the one after it is.
    let Message::Claimed { subject, .. } = next(&second) else {
        panic!("expected Claimed first: the tail of the over-long line is not reported again");
    };
    assert_eq!(subject, Subject::Issue("4242".into()));
    assert!(matches!(next(&second), Message::Ended(_)));
    assert!(second.recv_timeout(Duration::from_millis(200)).is_err());
    assert!(first.recv_timeout(Duration::from_millis(200)).is_err());
}

/// Whether a process of that id exists, a zombie included.
fn process_exists(pid: u64) -> bool {
    let pid = pid as libc::pid_t;
    // SAFETY: signal 0 only checks that the process exists; EPERM means it does, out of our reach.
    unsafe {
        libc::kill(pid, 0) == 0
            || std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
    }
}

/// Waits until the process `pid` has exited and is waiting to be reaped.
fn wait_for_zombie(pid: u64) {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        if process_exists(pid) && child_record::start_token(pid as u32).is_none() {
            return;
        }
        assert!(Instant::now() < deadline, "pid {pid} never exited");
        thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn a_child_that_exits_while_released_is_reported_ended_with_its_exit_code_once_taken_up() {
    let mut fx = Fixture::new("take-up-exited");
    let gate = fx.root.join("gate");
    let at_gate = fx.root.join("at-gate");
    fx.set_var("STAND_IN_REPORT", &format!("{}\n", fixture_box()));
    fx.set_var("STAND_IN_AT_GATE", at_gate.to_str().unwrap());
    fx.set_var("STAND_IN_WAIT_FOR", gate.to_str().unwrap());
    fx.set_var("STAND_IN_EXIT", "3");
    let (stop, first) = fx.start_stoppable(Kind::Work, Duration::from_secs(30));
    assert!(matches!(next(&first), Message::Started { .. }));
    assert!(matches!(next(&first), Message::Claimed { .. }));
    wait_for_file(&at_gate);
    let released = stop.release().expect("a running Child can be released");
    fs::write(&gate, "").unwrap();
    wait_for_zombie(fx.record()["pid"].as_u64().unwrap());

    let (tx, second) = mpsc::channel();
    let _taken = child::take_up(
        &fx.project.name,
        Child {
            slot: 1,
            kind: Kind::Work,
            time_limit: Duration::from_secs(30),
            abort_wait: child::ABORT_WAIT,
        },
        released,
        tx,
    )
    .unwrap();

    let Message::Ended(end) = next(&second) else {
        panic!("expected Ended from the new supervisor");
    };
    assert_eq!(end.issue.as_deref(), Some("4242"));
    assert_eq!(
        end.exit,
        Exit::Exited {
            code: Some(3),
            signal: None
        }
    );
    assert!(second.recv_timeout(Duration::from_millis(200)).is_err());
    assert!(first.recv_timeout(Duration::from_millis(200)).is_err());
}

#[test]
fn a_child_reaped_before_the_release_is_reported_ended_with_its_exit_code_once_taken_up() {
    let mut fx = Fixture::new("take-up-reaped");
    fx.set_var("STAND_IN_REPORT", &format!("{}\n", fixture_box()));
    fx.set_var("STAND_IN_HANG", "1");
    fx.set_var(
        "STAND_IN_SIGNALS",
        fx.root.join("signals").to_str().unwrap(),
    );
    fx.set_var("STAND_IN_EXIT_ON_SIGNAL", "1");
    fx.set_var("STAND_IN_EXIT", "7");
    // The report pipe stays open after the launcher is gone, so the first supervisor is still there.
    fx.set_var("STAND_IN_LINGER", "2");
    let (stop, first) = fx.start_stoppable(Kind::Work, Duration::from_secs(30));
    assert!(matches!(next(&first), Message::Started { .. }));
    assert!(matches!(next(&first), Message::Claimed { .. }));
    let pid = fx.record()["pid"].as_u64().unwrap();
    stop.request();
    let deadline = Instant::now() + Duration::from_secs(10);
    while process_exists(pid) {
        assert!(Instant::now() < deadline, "pid {pid} was never reaped");
        thread::sleep(Duration::from_millis(10));
    }

    let second = release_and_take_up(&fx, &stop);

    let Message::Ended(end) = next(&second) else {
        panic!("expected Ended from the new supervisor");
    };
    assert_eq!(
        end.exit,
        Exit::Exited {
            code: Some(7),
            signal: None
        }
    );
    assert!(!end.stopped_on_request);
    assert!(second.recv_timeout(Duration::from_millis(200)).is_err());
    assert!(first.recv_timeout(Duration::from_millis(200)).is_err());
}

fn wait_for_file(path: &Path) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while !path.exists() {
        assert!(
            Instant::now() < deadline,
            "{} never appeared",
            path.display()
        );
        thread::sleep(Duration::from_millis(10));
    }
}

/// Exactly one thread of the stand-in leaves SIGTERM and SIGINT unblocked once it has recorded, so
/// handlers run one at a time and in the order the kernel hands the signals over.
#[cfg(target_os = "linux")]
#[test]
fn the_stand_in_leaves_its_signals_unblocked_in_exactly_one_thread() {
    let mut fx = Fixture::new("one-signal-thread");
    fx.set_var("STAND_IN_HANG", "1");
    fx.set_var(
        "STAND_IN_SIGNALS",
        fx.root.join("signals").to_str().unwrap(),
    );
    let (stop, rx) = fx.start_stoppable(Kind::Work, Duration::from_secs(30));
    let pid = fx.record()["pid"].as_u64().unwrap();
    let both: u64 = (1 << (libc::SIGINT - 1)) | (1 << (libc::SIGTERM - 1));
    // The watcher is there once the stand-in has two threads.
    let deadline = Instant::now() + Duration::from_secs(10);
    let masks = loop {
        let masks: Vec<(String, u64)> = fs::read_dir(format!("/proc/{pid}/task"))
            .unwrap()
            .filter_map(|task| fs::read_to_string(task.ok()?.path().join("status")).ok())
            .map(|status| {
                let mask = status
                    .lines()
                    .find_map(|l| l.strip_prefix("SigBlk:"))
                    .unwrap()
                    .trim()
                    .to_string();
                let bits = u64::from_str_radix(&mask, 16).unwrap();
                (mask, bits)
            })
            .collect();
        if masks.len() >= 2 || Instant::now() >= deadline {
            break masks;
        }
        thread::sleep(Duration::from_millis(10));
    };
    drop((stop, rx));
    let unblocked: Vec<&str> = masks
        .iter()
        .filter(|(_, bits)| bits & both != both)
        .map(|(mask, _)| mask.as_str())
        .collect();
    assert_eq!(masks.len(), 2, "threads' SigBlk: {masks:?}");
    assert_eq!(
        unblocked.len(),
        1,
        "threads leaving a signal unblocked, by SigBlk: {unblocked:?}"
    );
}

/// The record's descriptors are the ones the launcher passed in, not the stand-in's own signal
/// pipe.
#[test]
fn the_stand_in_records_no_descriptor_it_was_not_started_with_when_routing_signals() {
    let fds_of = |name: &str, signals: bool| {
        let mut fx = Fixture::new(name);
        fx.set_var("STAND_IN_HANG", "1");
        if signals {
            fx.set_var(
                "STAND_IN_SIGNALS",
                fx.root.join("signals").to_str().unwrap(),
            );
        }
        let (stop, rx) = fx.start_stoppable(Kind::Work, Duration::from_secs(30));
        let fds = fx.record()["fds"].clone();
        drop((stop, rx));
        fds
    };
    assert_eq!(fds_of("fds-routed", true), fds_of("fds-plain", false));
}

#[test]
fn the_child_log_holds_everything_the_stand_in_wrote_in_order_across_the_release() {
    let mut fx = Fixture::new("take-up-log");
    let gate = fx.root.join("gate");
    let at_gate = fx.root.join("at-gate");
    fx.set_var("STAND_IN_STDOUT", "before the release\n");
    fx.set_var("STAND_IN_AT_GATE", at_gate.to_str().unwrap());
    fx.set_var("STAND_IN_WAIT_FOR", gate.to_str().unwrap());
    fx.set_var("STAND_IN_STDOUT_AFTER", "after the take-up\n");
    let (stop, first) = fx.start_stoppable(Kind::Work, Duration::from_secs(30));
    let Message::Started { child_log, .. } = next(&first) else {
        panic!("expected Started first");
    };
    wait_for_file(&at_gate);

    let second = release_and_take_up(&fx, &stop);
    fs::write(&gate, "").unwrap();

    let Message::Ended(end) = next(&second) else {
        panic!("expected Ended from the new supervisor");
    };
    assert_eq!(end.child_log, child_log);
    assert_eq!(
        fs::read_to_string(&child_log).unwrap(),
        "before the release\nafter the take-up\n"
    );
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
    fx.project.credentials = vec![vec!["GH_TOKEN".into()]];
    let rx = fx.start(Kind::Work);
    assert_eq!(
        next(&rx),
        Message::Held {
            project: "demo".into(),
            slot: 1,
            missing: vec![vec!["GH_TOKEN".into()]],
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
    let Message::Ended(end) = next_after_merged(&rx) else {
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
    let settled_complete = settled_without_reason();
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
    let Message::Ended(end) = next_after_merged(&rx) else {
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
    let Message::Ended(end) = next_after_merged(&rx) else {
        panic!("expected Ended");
    };
    assert_eq!(end.issue.as_deref(), Some("4242"));
    assert_eq!(end.settle.and_then(|s| s.outcome), Some(Outcome::Complete));
}

#[test]
fn a_ci_wait_report_for_the_claimed_issue_is_forwarded_with_its_issue() {
    let mut fx = Fixture::new("ci-wait-claimed");
    let report = [fixture_box(), fixture_line(&[("event", "ci_wait")])].join("\n");
    fx.set_var("STAND_IN_REPORT", &format!("{report}\n"));
    let rx = fx.start(Kind::Work);
    assert!(matches!(next(&rx), Message::Started { .. }));
    assert!(matches!(next(&rx), Message::Claimed { .. }));
    assert_eq!(
        next(&rx),
        event(Event::CiWait {
            issue: "4242".into(),
            pr_url: "https://github.com/example/repo/pull/77".into(),
            run_url: None,
        })
    );
}

#[test]
fn a_ci_wait_report_for_another_issue_than_the_claimed_one_is_dropped() {
    let mut fx = Fixture::new("ci-wait-other-issue");
    let mut other: Value = serde_json::from_str(&fixture_line(&[("event", "ci_wait")])).unwrap();
    other["issue"] = Value::from("9999");
    let report = [fixture_box(), other.to_string()].join("\n");
    fx.set_var("STAND_IN_REPORT", &format!("{report}\n"));
    let rx = fx.start(Kind::Work);
    assert_eq!(labels_until_ended(&rx), ["started", "claimed", "exit"]);
}

#[test]
fn a_ci_wait_report_before_the_child_has_claimed_is_dropped() {
    let mut fx = Fixture::new("ci-wait-unclaimed");
    let report = [fixture_line(&[("event", "ci_wait")]), fixture_box()].join("\n");
    fx.set_var("STAND_IN_REPORT", &format!("{report}\n"));
    let rx = fx.start(Kind::Work);
    assert_eq!(labels_until_ended(&rx), ["started", "claimed", "exit"]);
}

#[test]
fn a_line_that_is_not_utf8_is_noted_lossily_and_the_claim_still_comes() {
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
    assert_eq!(
        next(&rx),
        event(Event::Undecodable {
            line: "\u{fffd}\u{fffd} not text".into()
        })
    );
    assert!(matches!(next(&rx), Message::Claimed { .. }));
    let Message::Ended(end) = next_after_merged(&rx) else {
        panic!("expected Ended");
    };
    assert_eq!(end.settle.and_then(|s| s.outcome), Some(Outcome::Complete));
}

#[test]
fn the_fixture_spindrifts_own_writer_produces_is_decoded() {
    let fixture = spindrift_fixture("records.jsonl");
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
        subject,
        record_id,
        pass_log,
        ..
    } = next(&rx)
    else {
        panic!("expected Claimed");
    };
    assert_eq!(subject, Subject::Issue("4242".into()));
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
            issue: "4242".into(),
            pr_url: "https://github.com/example/repo/pull/77".into(),
            run_url: None,
        },
        Event::CiWait {
            issue: "4242".into(),
            pr_url: "https://github.com/example/repo/pull/77".into(),
            run_url: Some("https://github.com/example/repo/actions/runs/9001".into()),
        },
    ];
    for want in expected {
        assert_eq!(next(&rx), event(want));
    }
    // The fixture's `settled` line carries `reason: merged`, and sits between the ci_wait and image_build lines.
    assert_eq!(
        next(&rx),
        Message::Merged {
            project: "demo".into(),
            slot: 1,
            issue: "4242".into(),
            pr_url: Some("https://github.com/example/repo/pull/77".into()),
        }
    );
    assert_eq!(next(&rx), event(Event::ImageBuildStarted));
    assert_eq!(next(&rx), event(Event::ImageBuildFinished));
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
fn a_line_over_the_maximum_is_noted_clipped_and_the_next_record_is_still_read() {
    let mut fx = Fixture::new("overlong");
    let box_line = fixture_box();
    let other = box_line.replace(r#""issue":"4242""#, r#""issue":"9999""#);
    let oversized = padded_to(&other, 4097);
    fx.set_var("STAND_IN_REPORT", &format!("{oversized}\n{box_line}\n"));
    let rx = fx.start(Kind::Work);
    assert!(matches!(next(&rx), Message::Started { .. }));
    assert_eq!(
        next(&rx),
        event(Event::Undecodable {
            line: oversized[..4096].to_string()
        })
    );
    let Message::Claimed { subject, .. } = next(&rx) else {
        panic!("expected Claimed");
    };
    assert_eq!(subject, Subject::Issue("4242".into()));
}

#[test]
fn a_line_of_exactly_the_maximum_is_still_read() {
    let mut fx = Fixture::new("maxline");
    let exact = padded_to(&fixture_box(), 4096);
    fx.set_var("STAND_IN_REPORT", &format!("{exact}\n"));
    let rx = fx.start(Kind::Work);
    assert!(matches!(next(&rx), Message::Started { .. }));
    let Message::Claimed { subject, .. } = next(&rx) else {
        panic!("expected Claimed");
    };
    assert_eq!(subject, Subject::Issue("4242".into()));
}

fn ended_without_claim(fx: &Fixture) -> child::End {
    ended_without_claim_as(fx, Kind::Work)
}

fn ended_without_claim_as(fx: &Fixture, kind: Kind) -> child::End {
    let rx = fx.start(kind);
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
fn a_recover_childs_claim_is_sent_at_the_recover_phase_record_not_when_it_exits() {
    let mut fx = Fixture::new("recover-claim");
    let gate = fx.root.join("gate");
    fx.set_var("STAND_IN_REPORT", &format!("{}\n", fixture_recover_box()));
    fx.set_var("STAND_IN_WAIT_FOR", gate.to_str().unwrap());
    let rx = fx.start(Kind::Recover);
    assert!(matches!(next(&rx), Message::Started { .. }));
    let Message::Claimed {
        kind,
        subject,
        record_id,
        pass_log,
        ..
    } = next(&rx)
    else {
        panic!("expected Claimed after Started");
    };
    assert_eq!(
        (kind, subject, record_id, pass_log),
        (Kind::Recover, Subject::Issue("4243".into()), None, None)
    );
    fs::write(&gate, "").unwrap();
}

#[test]
fn a_recover_child_that_reports_nothing_ends_without_a_claim() {
    let mut fx = Fixture::new("recover-nothing");
    fx.set_var("STAND_IN_EXIT", "2");
    let end = ended_without_claim_as(&fx, Kind::Recover);
    assert_eq!(end.issue, None);
    assert_eq!(end.claim, None);
    assert_eq!(end.reason, Some(Reason::NothingToDo));
}

#[test]
fn a_recover_child_that_reports_only_a_box_of_another_phase_ends_without_a_claim() {
    let mut fx = Fixture::new("recover-other-phase");
    fx.set_var("STAND_IN_REPORT", &format!("{}\n", fixture_box()));
    fx.set_var("STAND_IN_EXIT", "2");
    let end = ended_without_claim_as(&fx, Kind::Recover);
    assert_eq!(end.issue, None);
    assert_eq!(end.claim, None);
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
fn a_clean_exit_with_no_claim_is_reported_as_nothing_claimed() {
    let mut fx = Fixture::new("nothing-claimed");
    fx.set_var("STAND_IN_EXIT", "0");
    let end = ended_without_claim(&fx);
    assert_eq!(end.claim, None);
    assert_eq!(end.reason, Some(Reason::NothingClaimed));
}

#[test]
fn an_exit_code_outside_the_table_with_no_claim_is_failed() {
    for code in [1, 4, 5, 99] {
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
    assert!(!end.stopped_on_request);
}

#[test]
fn a_child_that_times_out_before_its_claim_is_timed_out_with_no_reason() {
    let mut fx = Fixture::new("timed-out");
    fx.set_var("STAND_IN_HANG", "1");
    let limit = Duration::from_millis(300);
    let rx = fx.start_within(Kind::Work, limit);
    assert!(matches!(next(&rx), Message::Started { .. }));
    let Message::Ended(end) = next(&rx) else {
        panic!("expected Ended");
    };
    assert_eq!(end.exit, Exit::TimedOut { time_limit: limit });
    assert_eq!(end.claim, None);
    assert_eq!(end.reason, None);
    assert!(!end.stopped_on_request);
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
    assert!(!end.stopped_on_request);
    assert_eq!(end.settle, None);
}

/// The fixture's settled line without its merged `reason`, for a settle that is not complete.
fn settled_without_reason() -> String {
    let mut record: Value = serde_json::from_str(&fixture_settled()).unwrap();
    record.as_object_mut().unwrap().remove("reason");
    record.to_string()
}

/// A settled record for the fixture's claimed issue with `note` on it.
fn settled_with_note(state: &str, note: &str) -> String {
    settled_without_reason()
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
            note: Some(NoteClass::BudgetExhausted),
            why: Some("budget-exhausted: spent 12 of 10 passes".into()),
            recover: None,
            settle_reason: None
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
            note: Some(NoteClass::LimitGiveUp),
            why: Some("limit-exhausted: model-account limit still in force after 3 hold(s)".into()),
            recover: None,
            settle_reason: None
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
                note: None,
                why: (!note.is_empty()).then(|| note.to_string()),
                recover: None,
                settle_reason: None
            }),
            "note {note:?}"
        );
    }
}

#[test]
fn a_line_that_is_not_json_is_noted_and_the_records_after_it_are_still_read() {
    let mut fx = Fixture::new("not-json");
    let report = [fixture_box(), "not json".into(), fixture_settled()].join("\n");
    fx.set_var("STAND_IN_REPORT", &format!("{report}\n"));
    let rx = fx.start(Kind::Work);
    assert!(matches!(next(&rx), Message::Started { .. }));
    assert!(matches!(next(&rx), Message::Claimed { .. }));
    assert_eq!(
        next(&rx),
        event(Event::Undecodable {
            line: "not json".into()
        })
    );
    let Message::Ended(end) = next_after_merged(&rx) else {
        panic!("expected Ended");
    };
    assert_eq!(end.settle.and_then(|s| s.outcome), Some(Outcome::Complete));
}

#[test]
fn a_record_with_a_marker_newer_than_the_series_is_noted_not_interpreted() {
    let mut fx = Fixture::new("newer-marker");
    let newer = fixture_settled().replace(r#""v":1"#, r#""v":2"#);
    assert_ne!(newer, fixture_settled());
    let report = [fixture_box(), newer.clone(), fixture_box()].join("\n");
    fx.set_var("STAND_IN_REPORT", &format!("{report}\n"));
    let rx = fx.start(Kind::Work);
    assert!(matches!(next(&rx), Message::Started { .. }));
    assert!(matches!(next(&rx), Message::Claimed { .. }));
    assert_eq!(next(&rx), event(Event::Undecodable { line: newer }));
    assert!(matches!(
        next(&rx),
        Message::Event {
            event: Event::Box { .. },
            ..
        }
    ));
    let Message::Ended(end) = next(&rx) else {
        panic!("expected Ended");
    };
    assert_eq!(end.settle, None);
}

#[test]
fn a_known_record_missing_a_field_the_reader_needs_is_noted() {
    let mut fx = Fixture::new("missing-field");
    let no_issue = r#"{"v":1,"event":"box","phase":"initial"}"#;
    let no_model = r#"{"v":1,"event":"model","issue":"4242"}"#;
    let report = [no_issue, no_model, &fixture_box()].join("\n");
    fx.set_var("STAND_IN_REPORT", &format!("{report}\n"));
    let rx = fx.start(Kind::Work);
    assert!(matches!(next(&rx), Message::Started { .. }));
    for line in [no_issue, no_model] {
        assert_eq!(next(&rx), event(Event::Undecodable { line: line.into() }));
    }
    assert!(matches!(next(&rx), Message::Claimed { .. }));
}

#[test]
fn a_report_in_the_oldest_marker_of_the_series_is_read() {
    let mut fx = Fixture::new("oldest-marker");
    let report = [
        r#"{"v":1,"event":"box","issue":"7","phase":"initial","future_field":{"a":1}}"#,
        r#"{"v":1,"event":"settled","issue":"7","state":"failed","future_field":[1]}"#,
    ]
    .join("\n");
    fx.set_var("STAND_IN_REPORT", &format!("{report}\n"));
    let rx = fx.start(Kind::Work);
    assert!(matches!(next(&rx), Message::Started { .. }));
    let Message::Claimed {
        subject, record_id, ..
    } = next(&rx)
    else {
        panic!("expected Claimed");
    };
    assert_eq!((subject, record_id), (Subject::Issue("7".into()), None));
    let Message::Ended(end) = next(&rx) else {
        panic!("expected Ended");
    };
    assert_eq!(end.settle.and_then(|s| s.outcome), Some(Outcome::Failed));
}

#[test]
fn a_security_sources_box_and_settled_records_are_its_claim_and_outcome() {
    let mut fx = Fixture::new("security-source");
    let settled = fixture_line(&[("chore", "audit"), ("key_kind", "security")]);
    // The pinned records.jsonl has no security Box line, so this is the butler `tidy` Box
    // relabelled; its `record_id` and pass log are the butler's and mean nothing here.
    let mut box_record: Value =
        serde_json::from_str(&fixture_line(&[("event", "box"), ("chore", "tidy")])).unwrap();
    box_record["chore"] = "audit".into();
    box_record["key_kind"] = "security".into();
    fx.set_var("STAND_IN_REPORT", &format!("{box_record}\n{settled}\n"));
    let rx = fx.start(Kind::Work);
    assert!(matches!(next(&rx), Message::Started { .. }));
    let Message::Claimed { subject, .. } = next(&rx) else {
        panic!("expected Claimed");
    };
    assert_eq!(subject, Subject::Source("audit".into()));
    let Message::Ended(end) = next(&rx) else {
        panic!("expected Ended");
    };
    assert_eq!(end.issue, None);
    assert_eq!(end.settle.and_then(|s| s.outcome), Some(Outcome::Failed));
}

#[test]
fn a_chore_box_and_settled_of_a_kind_other_than_security_are_not_a_claim() {
    let mut fx = Fixture::new("non-security-chore");
    let mut settled: Value = serde_json::from_str(&fixture_line(&[
        ("chore", "audit"),
        ("key_kind", "security"),
    ]))
    .unwrap();
    settled["key_kind"] = "recover".into();
    let mut box_record: Value =
        serde_json::from_str(&fixture_line(&[("event", "box"), ("chore", "tidy")])).unwrap();
    box_record["key_kind"] = "recover".into();
    fx.set_var("STAND_IN_REPORT", &format!("{box_record}\n{settled}\n"));
    let rx = fx.start(Kind::Work);
    assert!(matches!(next(&rx), Message::Started { .. }));
    assert!(matches!(next(&rx), Message::Ended(_)));
}

#[test]
fn a_source_claims_merged_settled_sends_no_merged() {
    let mut fx = Fixture::new("source-merged");
    let mut settled: Value = serde_json::from_str(&fixture_line(&[
        ("chore", "audit"),
        ("key_kind", "security"),
    ]))
    .unwrap();
    settled["reason"] = "merged".into();
    let mut box_record: Value =
        serde_json::from_str(&fixture_line(&[("event", "box"), ("chore", "tidy")])).unwrap();
    box_record["chore"] = "audit".into();
    box_record["key_kind"] = "security".into();
    fx.set_var("STAND_IN_REPORT", &format!("{box_record}\n{settled}\n"));
    let rx = fx.start(Kind::Work);
    assert!(matches!(next(&rx), Message::Started { .. }));
    assert!(matches!(next(&rx), Message::Claimed { .. }));
    assert!(matches!(next(&rx), Message::Ended(_)));
}

#[test]
fn a_ci_wait_report_after_a_source_claim_is_dropped() {
    let mut fx = Fixture::new("source-ci-wait");
    let mut box_record: Value =
        serde_json::from_str(&fixture_line(&[("event", "box"), ("chore", "tidy")])).unwrap();
    box_record["chore"] = "audit".into();
    box_record["key_kind"] = "security".into();
    let ci_wait = fixture_line(&[("event", "ci_wait")]);
    fx.set_var("STAND_IN_REPORT", &format!("{box_record}\n{ci_wait}\n"));
    let rx = fx.start(Kind::Work);
    assert_eq!(labels_until_ended(&rx), ["started", "claimed", "exit"]);
}

#[test]
fn records_the_reader_does_not_act_on_are_ignored_without_a_note() {
    let mut fx = Fixture::new("ignored");
    let report = [
        r#"{"v":1,"event":"not_due","chore":"tidy","next_due":"on_tip_move"}"#,
        r#"{"v":1,"event":"from_the_future","issue":4,"state":{"x":1}}"#,
        r#"{"v":1,"event":"image_build","state":"retrying"}"#,
        r#"{"v":1,"event":"box","chore":"tidy","phase":"initial"}"#,
        r#"{"v":1,"event":"settled","chore":"audit","state":"failed"}"#,
        &fixture_box(),
    ]
    .join("\n");
    fx.set_var("STAND_IN_REPORT", &format!("{report}\n"));
    let rx = fx.start(Kind::Work);
    assert!(matches!(next(&rx), Message::Started { .. }));
    assert!(matches!(next(&rx), Message::Claimed { .. }));
    assert!(matches!(next(&rx), Message::Ended(_)));
}

#[test]
fn a_blank_line_and_a_record_without_marker_or_name_are_noted() {
    let mut fx = Fixture::new("blank");
    let report = format!(
        "\n{}\n{}\n{}\n{}\n{}",
        r#"{"v":1}"#,
        r#"{"event":"box","issue":"1","phase":"initial"}"#,
        r#"{"v":0,"event":"box","issue":"1","phase":"initial"}"#,
        r#"["v",1]"#,
        fixture_box()
    );
    fx.set_var("STAND_IN_REPORT", &format!("{report}\n"));
    let rx = fx.start(Kind::Work);
    assert!(matches!(next(&rx), Message::Started { .. }));
    for line in [
        "",
        r#"{"v":1}"#,
        r#"{"event":"box","issue":"1","phase":"initial"}"#,
        r#"{"v":0,"event":"box","issue":"1","phase":"initial"}"#,
        r#"["v",1]"#,
    ] {
        assert_eq!(next(&rx), event(Event::Undecodable { line: line.into() }));
    }
    assert!(matches!(next(&rx), Message::Claimed { .. }));
}

#[test]
fn a_control_character_in_an_undecodable_line_is_escaped_in_the_note() {
    let mut fx = Fixture::new("control");
    let file = fx.root.join("report");
    let mut bytes = b"\x1b[31mred\x07 \xc2\x9b\n".to_vec();
    bytes.extend_from_slice(format!("{}\n", fixture_box()).as_bytes());
    fs::write(&file, bytes).unwrap();
    fx.set_var("STAND_IN_REPORT_FILE", file.to_str().unwrap());
    let rx = fx.start(Kind::Work);
    assert!(matches!(next(&rx), Message::Started { .. }));
    assert_eq!(
        next(&rx),
        event(Event::Undecodable {
            line: r"\u{1b}[31mred\u{7} \u{9b}".into()
        })
    );
    assert!(matches!(next(&rx), Message::Claimed { .. }));
}

#[test]
fn a_settled_record_with_neither_issue_nor_chore_a_ci_wait_without_pr_url_or_issue_and_an_image_build_without_state_are_noted()
 {
    let mut fx = Fixture::new("missing-other-fields");
    let no_subject = r#"{"v":1,"event":"settled","state":"complete"}"#;
    let no_pr_url = r#"{"v":1,"event":"ci_wait","issue":"4242"}"#;
    let no_issue =
        r#"{"v":1,"event":"ci_wait","pr_url":"https://github.com/example/repo/pull/77"}"#;
    let no_state = r#"{"v":1,"event":"image_build"}"#;
    let report = [no_subject, no_pr_url, no_issue, no_state, &fixture_box()].join("\n");
    fx.set_var("STAND_IN_REPORT", &format!("{report}\n"));
    let rx = fx.start(Kind::Work);
    assert!(matches!(next(&rx), Message::Started { .. }));
    for line in [no_subject, no_pr_url, no_issue, no_state] {
        assert_eq!(next(&rx), event(Event::Undecodable { line: line.into() }));
    }
    assert!(matches!(next(&rx), Message::Claimed { .. }));
}

/// What the stand-in's signal thread recorded, one name per line.
fn signals_received(fx: &Fixture) -> Vec<String> {
    fs::read_to_string(fx.root.join("signals"))
        .expect("the stand-in never opened its signal record")
        .lines()
        .map(String::from)
        .collect()
}

#[test]
fn one_stop_request_reaches_a_mid_issue_child_once_and_its_end_is_normal() {
    let mut fx = Fixture::new("stop-once");
    fx.set_var("STAND_IN_REPORT", &format!("{}\n", fixture_box()));
    fx.set_var("STAND_IN_HANG", "1");
    fx.set_var(
        "STAND_IN_SIGNALS",
        fx.root.join("signals").to_str().unwrap(),
    );
    fx.set_var("STAND_IN_EXIT_ON_SIGNAL", "1");
    fx.set_var(
        "STAND_IN_REPORT_ON_STOP",
        &format!("{}\n", fixture_settled()),
    );
    fx.set_var("STAND_IN_EXIT", "7");
    let (stop, rx) = fx.start_stoppable(Kind::Work, Duration::from_secs(30));
    assert!(matches!(next(&rx), Message::Started { .. }));
    assert!(matches!(next(&rx), Message::Claimed { .. }));
    stop.request();
    let Message::Ended(end) = next_after_merged(&rx) else {
        panic!("expected Ended after the stop request");
    };
    assert_eq!(signals_received(&fx), ["TERM"]);
    assert_eq!(end.issue.as_deref(), Some("4242"));
    assert!(end.claim.is_some());
    assert!(end.settle.is_some());
    assert_eq!(
        end.exit,
        Exit::Exited {
            code: Some(7),
            signal: None
        }
    );
    assert_eq!(end.reason, None);
    assert!(!end.stopped_on_request);
}

#[test]
fn a_second_request_after_the_drained_launcher_is_gone_is_not_stopped_on_request() {
    let mut fx = Fixture::new("stop-late-second");
    fx.set_var("STAND_IN_REPORT", &format!("{}\n", fixture_box()));
    fx.set_var("STAND_IN_HANG", "1");
    fx.set_var(
        "STAND_IN_SIGNALS",
        fx.root.join("signals").to_str().unwrap(),
    );
    fx.set_var("STAND_IN_EXIT_ON_SIGNAL", "1");
    fx.set_var("STAND_IN_EXIT", "7");
    // The report pipe stays open after the launcher exits, so the Child is still reading it.
    fx.set_var("STAND_IN_LINGER", "3");
    let (stop, rx) = fx.start_stoppable(Kind::Work, Duration::from_secs(30));
    assert!(matches!(next(&rx), Message::Started { .. }));
    assert!(matches!(next(&rx), Message::Claimed { .. }));
    stop.request();
    // Well past the exit and the waiter's reap.
    thread::sleep(Duration::from_millis(800));
    stop.request();
    let m = next(&rx);
    let Message::Ended(end) = m else {
        panic!("expected Ended, got {m:?}");
    };
    assert_eq!(signals_received(&fx), ["TERM"]);
    assert_eq!(
        end.exit,
        Exit::Exited {
            code: Some(7),
            signal: None
        }
    );
    assert!(!end.stopped_on_request);
    assert!(rx.recv_timeout(Duration::from_secs(1)).is_err());
}

#[test]
fn a_second_stop_request_asks_the_child_to_abort_and_its_exit_is_stopped_on_request() {
    let mut fx = Fixture::new("stop-twice");
    fx.set_var("STAND_IN_REPORT", &format!("{}\n", fixture_box()));
    fx.set_var("STAND_IN_HANG", "1");
    fx.set_var(
        "STAND_IN_SIGNALS",
        fx.root.join("signals").to_str().unwrap(),
    );
    fx.set_var("STAND_IN_EXIT_ON_SIGNAL", "2");
    fx.set_var("STAND_IN_EXIT", "7");
    let (stop, rx) = fx.start_aborting(
        Kind::Work,
        Duration::from_secs(30),
        Duration::from_millis(300),
    );
    assert!(matches!(next(&rx), Message::Started { .. }));
    assert!(matches!(next(&rx), Message::Claimed { .. }));
    stop.request();
    // Pending signals are taken lowest number first, so a second sent too soon could be read first.
    let record = fx.root.join("signals");
    let deadline = Instant::now() + Duration::from_secs(5);
    while fs::read_to_string(&record).map_or(true, |s| s.is_empty()) {
        assert!(Instant::now() < deadline, "the first request never arrived");
        thread::sleep(Duration::from_millis(10));
    }
    stop.request();
    let Message::Ended(end) = next(&rx) else {
        panic!("expected Ended after the abort request");
    };
    assert_eq!(signals_received(&fx), ["TERM", "INT"]);
    assert_eq!(
        end.exit,
        Exit::Exited {
            code: Some(7),
            signal: None
        }
    );
    assert!(end.stopped_on_request);
    assert_eq!(end.settle, None);
    // The bound passes with the Child already gone: nothing is reported, and the channel closes.
    assert!(rx.recv_timeout(Duration::from_secs(2)).is_err());
}

#[test]
fn a_child_that_ignores_both_requests_is_given_up_on_when_the_bound_passes() {
    let mut fx = Fixture::new("stop-ignored");
    fx.set_var("STAND_IN_REPORT", &format!("{}\n", fixture_box()));
    fx.set_var("STAND_IN_HANG", "1");
    fx.set_var(
        "STAND_IN_SIGNALS",
        fx.root.join("signals").to_str().unwrap(),
    );
    let bound = Duration::from_millis(300);
    let (stop, rx) = fx.start_aborting(Kind::Work, Duration::from_secs(4), bound);
    assert!(matches!(next(&rx), Message::Started { .. }));
    assert!(matches!(next(&rx), Message::Claimed { .. }));
    stop.request();
    let record = fx.root.join("signals");
    let deadline = Instant::now() + Duration::from_secs(5);
    while fs::read_to_string(&record).map_or(true, |s| s.is_empty()) {
        assert!(Instant::now() < deadline, "the first request never arrived");
        thread::sleep(Duration::from_millis(10));
    }
    let asked = Instant::now();
    stop.request();
    assert_eq!(
        next(&rx),
        Message::DidNotStop {
            project: "demo".into(),
            slot: 1,
            abort_wait: bound,
        }
    );
    assert!(asked.elapsed() >= bound);
    // A third request while the launcher is still live must send nothing more. A stray signal
    // lands within microseconds, so a bounded wait for one is enough.
    stop.request();
    let settle = Instant::now() + Duration::from_millis(500);
    while Instant::now() < settle && signals_received(&fx).len() < 3 {
        thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(signals_received(&fx), ["TERM", "INT"]);
    // Giving up does not kill: the time limit is what ends it.
    let Message::Ended(end) = next(&rx) else {
        panic!("expected Ended after the give-up report");
    };
    assert!(matches!(end.exit, Exit::TimedOut { .. }));
    assert_eq!(signals_received(&fx), ["TERM", "INT"]);
}

#[test]
fn the_channel_closes_once_an_aborted_child_ends_however_long_the_bound() {
    let mut fx = Fixture::new("stop-closes");
    fx.set_var("STAND_IN_REPORT", &format!("{}\n", fixture_box()));
    fx.set_var("STAND_IN_HANG", "1");
    fx.set_var(
        "STAND_IN_SIGNALS",
        fx.root.join("signals").to_str().unwrap(),
    );
    fx.set_var("STAND_IN_EXIT_ON_SIGNAL", "2");
    let (stop, rx) =
        fx.start_aborting(Kind::Work, Duration::from_secs(30), Duration::from_secs(60));
    assert!(matches!(next(&rx), Message::Started { .. }));
    assert!(matches!(next(&rx), Message::Claimed { .. }));
    stop.request();
    let record = fx.root.join("signals");
    let deadline = Instant::now() + Duration::from_secs(5);
    while fs::read_to_string(&record).map_or(true, |s| s.is_empty()) {
        assert!(Instant::now() < deadline, "the first request never arrived");
        thread::sleep(Duration::from_millis(10));
    }
    stop.request();
    assert!(matches!(next(&rx), Message::Ended(_)));
    drop(stop);
    // The bound's timer must not outlive the Child it was watching.
    assert_eq!(
        rx.recv_timeout(Duration::from_secs(2)),
        Err(mpsc::RecvTimeoutError::Disconnected)
    );
}

/// The fixture's released settle line retargeted to the recover Box's issue and set to `outcome`. For
/// "released"/"dispatchable" the retargeting is the only change, so that row reads the fixture's own line.
fn recover_settled(outcome: &str, state: &str) -> String {
    let mut record: Value = serde_json::from_str(&fixture_line(&[
        ("event", "settled"),
        ("outcome", "released"),
    ]))
    .unwrap();
    record["issue"] = "4243".into();
    record["outcome"] = outcome.into();
    record["state"] = state.into();
    record.to_string()
}

fn ended_recover(fx: &Fixture) -> child::End {
    let rx = fx.start(Kind::Recover);
    assert!(matches!(next(&rx), Message::Started { .. }));
    assert!(matches!(next(&rx), Message::Claimed { .. }));
    let Message::Ended(end) = next(&rx) else {
        panic!("expected Ended after Claimed");
    };
    end
}

#[test]
fn a_recover_child_reports_each_recover_outcome_its_settle_names() {
    for (outcome, state, want, settle_outcome) in [
        (
            "landed",
            "complete",
            Some(RecoverOutcome::Landed),
            Some(Outcome::Complete),
        ),
        (
            "released",
            "dispatchable",
            Some(RecoverOutcome::Released),
            None,
        ),
        (
            "parked",
            "failed",
            Some(RecoverOutcome::Parked),
            Some(Outcome::Failed),
        ),
        ("a-later-outcome", "failed", None, Some(Outcome::Failed)),
    ] {
        let mut fx = Fixture::new("recover-outcomes");
        fx.set_var(
            "STAND_IN_REPORT",
            &format!(
                "{}\n{}\n",
                fixture_recover_box(),
                recover_settled(outcome, state)
            ),
        );
        let settle = ended_recover(&fx).settle.expect("the settle");
        assert_eq!(
            (settle.recover, settle.outcome),
            (want, settle_outcome),
            "outcome {outcome:?}"
        );
    }
}

/// Waits until the stand-in's signal record has a line, so a next signal cannot be taken first.
fn wait_for_signal(fx: &Fixture) {
    let record = fx.root.join("signals");
    let deadline = Instant::now() + Duration::from_secs(5);
    while fs::read_to_string(&record).map_or(true, |s| s.is_empty()) {
        assert!(Instant::now() < deadline, "the first request never arrived");
        thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn a_child_drained_before_the_release_is_aborted_not_drained_again_by_the_next_request() {
    let mut fx = Fixture::new("take-up-drained");
    fx.set_var("STAND_IN_REPORT", &format!("{}\n", fixture_box()));
    fx.set_var("STAND_IN_HANG", "1");
    fx.set_var(
        "STAND_IN_SIGNALS",
        fx.root.join("signals").to_str().unwrap(),
    );
    fx.set_var("STAND_IN_EXIT_ON_SIGNAL", "2");
    fx.set_var("STAND_IN_EXIT", "7");
    let (stop, first) = fx.start_stoppable(Kind::Work, Duration::from_secs(30));
    assert!(matches!(next(&first), Message::Started { .. }));
    assert!(matches!(next(&first), Message::Claimed { .. }));
    stop.request();
    wait_for_signal(&fx);

    let released = stop.release().expect("a running Child can be released");
    let (tx, second) = mpsc::channel();
    let taken = child::take_up(
        &fx.project.name,
        Child {
            slot: 1,
            kind: Kind::Work,
            time_limit: Duration::from_secs(30),
            abort_wait: child::ABORT_WAIT,
        },
        released,
        tx,
    )
    .unwrap();
    taken.request();

    let Message::Ended(end) = next(&second) else {
        panic!("expected Ended after the abort request");
    };
    assert_eq!(signals_received(&fx), ["TERM", "INT"]);
    assert_eq!(
        end.exit,
        Exit::Exited {
            code: Some(7),
            signal: None
        }
    );
    assert!(end.stopped_on_request);
    assert!(first.recv_timeout(Duration::from_millis(200)).is_err());
}

#[test]
fn an_abort_sent_after_the_take_up_that_is_not_obeyed_is_reported_on_the_new_channel() {
    let mut fx = Fixture::new("take-up-give-up");
    fx.set_var("STAND_IN_REPORT", &format!("{}\n", fixture_box()));
    fx.set_var("STAND_IN_HANG", "1");
    fx.set_var(
        "STAND_IN_SIGNALS",
        fx.root.join("signals").to_str().unwrap(),
    );
    let bound = Duration::from_millis(300);
    let (stop, first) = fx.start_aborting(Kind::Work, Duration::from_secs(4), bound);
    assert!(matches!(next(&first), Message::Started { .. }));
    assert!(matches!(next(&first), Message::Claimed { .. }));
    stop.request();
    wait_for_signal(&fx);

    let released = stop.release().expect("a running Child can be released");
    let (tx, second) = mpsc::channel();
    let taken = child::take_up(
        &fx.project.name,
        Child {
            slot: 1,
            kind: Kind::Work,
            time_limit: Duration::from_secs(4),
            abort_wait: bound,
        },
        released,
        tx,
    )
    .unwrap();
    taken.request();

    assert_eq!(
        next(&second),
        Message::DidNotStop {
            project: "demo".into(),
            slot: 1,
            abort_wait: bound,
        }
    );
    assert_eq!(signals_received(&fx), ["TERM", "INT"]);
    let Message::Ended(end) = next(&second) else {
        panic!("expected Ended after the give-up report");
    };
    assert!(matches!(end.exit, Exit::TimedOut { .. }));
    assert!(first.recv_timeout(Duration::from_millis(200)).is_err());
}

#[test]
fn a_taken_up_child_times_out_at_its_limit_counted_from_its_original_start() {
    let mut fx = Fixture::new("take-up-limit");
    fx.set_var("STAND_IN_REPORT", &format!("{}\n", fixture_box()));
    fx.set_var("STAND_IN_HANG", "1");
    let limit = Duration::from_secs(3);
    let (stop, first) = fx.start_stoppable(Kind::Work, limit);
    assert!(matches!(next(&first), Message::Started { .. }));
    assert!(matches!(next(&first), Message::Claimed { .. }));
    thread::sleep(Duration::from_secs(2));

    let released = stop.release().expect("a running Child can be released");
    let (tx, second) = mpsc::channel();
    let taken_up = Instant::now();
    let _taken = child::take_up(
        &fx.project.name,
        Child {
            slot: 1,
            kind: Kind::Work,
            time_limit: limit,
            abort_wait: child::ABORT_WAIT,
        },
        released,
        tx,
    )
    .unwrap();

    let Message::Ended(end) = next(&second) else {
        panic!("expected Ended once the limit passed");
    };
    assert!(matches!(end.exit, Exit::TimedOut { .. }));
    // About a second of the limit is left; a fresh full limit would take at least three.
    assert!(
        taken_up.elapsed() < Duration::from_millis(2500),
        "the limit was counted from the take-up, not from the start"
    );
    assert!(first.recv_timeout(Duration::from_millis(200)).is_err());
}

#[test]
fn an_abort_sent_before_the_release_that_is_not_obeyed_is_reported_on_the_new_channel() {
    let mut fx = Fixture::new("take-up-give-up-before");
    fx.set_var("STAND_IN_REPORT", &format!("{}\n", fixture_box()));
    fx.set_var("STAND_IN_HANG", "1");
    fx.set_var(
        "STAND_IN_SIGNALS",
        fx.root.join("signals").to_str().unwrap(),
    );
    let bound = Duration::from_millis(1500);
    let (stop, first) = fx.start_aborting(Kind::Work, Duration::from_secs(6), bound);
    assert!(matches!(next(&first), Message::Started { .. }));
    assert!(matches!(next(&first), Message::Claimed { .. }));
    stop.request();
    wait_for_signal(&fx);
    stop.request();
    let deadline = Instant::now() + Duration::from_secs(5);
    while fs::read_to_string(fx.root.join("signals")).map_or(true, |s| s.lines().count() < 2) {
        assert!(Instant::now() < deadline, "the abort never arrived");
        thread::sleep(Duration::from_millis(10));
    }
    thread::sleep(Duration::from_millis(900));

    let released = stop.release().expect("a running Child can be released");
    let (tx, second) = mpsc::channel();
    let taken_up = Instant::now();
    let _taken = child::take_up(
        &fx.project.name,
        Child {
            slot: 1,
            kind: Kind::Work,
            time_limit: Duration::from_secs(6),
            abort_wait: bound,
        },
        released,
        tx,
    )
    .unwrap();

    assert_eq!(
        next(&second),
        Message::DidNotStop {
            project: "demo".into(),
            slot: 1,
            abort_wait: bound,
        }
    );
    // The bound counts from the abort, not from the take-up.
    assert!(taken_up.elapsed() < Duration::from_millis(1200));
    assert_eq!(signals_received(&fx), ["TERM", "INT"]);
    let Message::Ended(end) = next(&second) else {
        panic!("expected Ended after the give-up report");
    };
    assert!(matches!(end.exit, Exit::TimedOut { .. }));
    assert!(first.recv_timeout(Duration::from_millis(200)).is_err());
}

#[test]
fn take_up_refuses_a_pid_that_would_address_a_group() {
    for pid in [0, u32::MAX, i32::MAX as u32 + 1] {
        let (pipe, _other) = std::os::unix::net::UnixStream::pair().unwrap();
        let released = child::Released {
            pid,
            report_pipe: pipe.into(),
            unread: Vec::new(),
            skipping: false,
            start: SystemTime::now(),
            child_log: PathBuf::new(),
            claim: None,
            settled: None,
            waiting: false,
            pass_logs: Vec::new(),
            requests: 0,
            aborted: None,
            exit: None,
        };
        let (tx, _rx) = mpsc::channel();
        let child = Child {
            slot: 1,
            kind: Kind::Work,
            time_limit: Duration::from_secs(30),
            abort_wait: child::ABORT_WAIT,
        };
        let err = child::take_up("p", child, released, tx)
            .err()
            .unwrap_or_else(|| panic!("pid {pid} was accepted"));
        assert_eq!(err.kind(), std::io::ErrorKind::InvalidInput, "pid {pid}");
    }
}

#[test]
fn an_abort_given_up_on_before_the_release_is_given_up_on_again_straight_away_on_the_new_channel() {
    let mut fx = Fixture::new("take-up-give-up-twice");
    fx.set_var("STAND_IN_REPORT", &format!("{}\n", fixture_box()));
    fx.set_var("STAND_IN_HANG", "1");
    fx.set_var(
        "STAND_IN_SIGNALS",
        fx.root.join("signals").to_str().unwrap(),
    );
    let bound = Duration::from_millis(600);
    let limit = Duration::from_secs(3);
    let (stop, first) = fx.start_aborting(Kind::Work, limit, bound);
    assert!(matches!(next(&first), Message::Started { .. }));
    assert!(matches!(next(&first), Message::Claimed { .. }));
    stop.request();
    wait_for_signal(&fx);
    stop.request();
    let did_not_stop = Message::DidNotStop {
        project: "demo".into(),
        slot: 1,
        abort_wait: bound,
    };
    assert_eq!(next(&first), did_not_stop);

    let released = stop.release().expect("a running Child can be released");
    let (tx, second) = mpsc::channel();
    let taken_up = Instant::now();
    let _taken = child::take_up(
        &fx.project.name,
        Child {
            slot: 1,
            kind: Kind::Work,
            time_limit: limit,
            abort_wait: bound,
        },
        released,
        tx,
    )
    .unwrap();

    assert_eq!(next(&second), did_not_stop);
    // The bound ran out before the release, so none of it is left to wait for.
    assert!(taken_up.elapsed() < bound / 2);
    let Message::Ended(end) = next(&second) else {
        panic!("expected Ended after the give-up report");
    };
    assert!(matches!(end.exit, Exit::TimedOut { .. }));
    assert_eq!(signals_received(&fx), ["TERM", "INT"]);
    assert!(second.recv_timeout(Duration::from_millis(200)).is_err());
    assert!(first.recv_timeout(Duration::from_millis(200)).is_err());
}
