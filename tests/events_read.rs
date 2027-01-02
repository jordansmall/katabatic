//! An event line reads back into the library's `Event`, and a line that will not read is
//! reported with the line as written.

use std::io::{self, Write};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, UNIX_EPOCH};

use katabatic::events::{
    BlockedIssue, ClaimedIssue, CredentialFile, Event, HeldCause, HoldEndedCause, NotRead, Open,
    Recorded, Writer, kind_named, kinds, read,
};
use katabatic::requests::{Kind as RequestKind, Origin, Refusal};

#[derive(Clone, Default)]
struct Stdout(Arc<Mutex<Vec<u8>>>);

impl Write for Stdout {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(bytes);
        Ok(bytes.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

fn child_started() -> Event {
    Event::ChildStarted {
        project: "alpha".into(),
        slot: 2,
        child: 41,
        child_id: Some("c-1".into()),
        kind: "work".into(),
        child_log: "/log".into(),
        pin: "abc".into(),
        spindrift_version: "1.2.3".into(),
        configuration_revision: None,
        model_account: Some("acct".into()),
    }
}

fn written(event: &Event) -> String {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    let root = std::env::temp_dir().join(format!(
        "katabatic-events-read-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    let out = Stdout::default();
    let mut writer = Writer::new(&root, out.clone()).unwrap();
    writer
        .write_as("a", UNIX_EPOCH + Duration::from_secs(1_767_323_045), event)
        .unwrap();
    drop(writer);
    let bytes = out.0.lock().unwrap().clone();
    let _ = std::fs::remove_dir_all(&root);
    String::from_utf8(bytes).unwrap().trim_end().to_owned()
}

#[test]
fn a_written_line_reads_back_as_the_same_event() {
    let line = written(&child_started());
    assert_eq!(
        read(&line),
        Ok(Recorded {
            id: "a".into(),
            at: UNIX_EPOCH + Duration::from_secs(1_767_323_045),
            event: child_started(),
        })
    );
}

#[test]
fn a_kind_this_build_does_not_know_is_reported_with_its_line() {
    let line = written(&child_started()).replace("\"child-started\"", "\"something-new\"");
    assert_eq!(
        read(&line),
        Err(NotRead::UnknownKind {
            kind: "something-new".into(),
            line,
        })
    );
}

#[test]
fn a_line_that_is_not_an_event_is_reported_with_its_line() {
    for line in ["not json", "{\"schema\":1}", "[]", ""] {
        assert_eq!(read(line), Err(NotRead::Unreadable { line: line.into() }));
    }
}

#[test]
fn a_line_of_another_schema_is_unreadable() {
    let line = written(&child_started()).replace("\"schema\":1", "\"schema\":2");
    assert_eq!(read(&line), Err(NotRead::Unreadable { line }));
}

#[test]
fn a_bad_time_or_unreadable_fields_are_unreadable_not_unknown() {
    let good = written(&child_started());
    for line in [
        good.replace("2026-01-02T03:04:05Z", "yesterday"),
        good.replace("\"slot\":2", "\"slot\":\"two\""),
        good.replace("\"project\":\"alpha\",", ""),
    ] {
        assert_eq!(read(&line), Err(NotRead::Unreadable { line }));
    }
}

#[test]
fn a_known_kind_with_a_cause_this_build_does_not_know_keeps_the_cause_as_written() {
    let line = written(&Event::Held {
        project: s("alpha"),
        cause: HeldCause::ModelAccount.into(),
    })
    .replace("\"model-account\"", "\"something-new\"");
    assert!(line.contains("\"cause\":\"something-new\""), "{line}");
    let Ok(Recorded {
        event: Event::Held { cause, .. },
        ..
    }) = read(&line)
    else {
        panic!("the held line did not read: {line}");
    };
    let Open::Unknown(kept) = cause else {
        panic!("the cause was taken for a known one");
    };
    assert_eq!(kept["cause"], "something-new");
}

fn s(text: &str) -> String {
    text.to_owned()
}

fn claimed() -> Vec<ClaimedIssue> {
    vec![ClaimedIssue {
        kind: s("issue"),
        issue: s("#7"),
    }]
}

/// One event of every kind, each optional field set and each list non-empty, and one per cause of
/// the kinds that carry a cause.
fn every_kind() -> Vec<Event> {
    let p = || s("alpha");
    let id = || Some(s("c-1"));
    vec![
        child_started(),
        Event::ChildAdopted {
            project: p(),
            slot: 2,
            child: 41,
            child_id: s("c-1"),
            kind: s("work"),
            child_log: s("/log"),
            pin: s("abc"),
            spindrift_version: s("1.2.3"),
            configuration_revision: Some(s("rev")),
            model_account: Some(s("acct")),
            issue: Some(s("#7")),
            started_at: Some(s("2026-01-02T03:04:05Z")),
        },
        Event::LeftoverChildGone {
            project: p(),
            slot: 2,
            child: 41,
            child_id: id(),
            child_log: s("/log"),
            issue: Some(s("#7")),
            source: None,
        },
        Event::LeftoverChildAskedToStop {
            project: p(),
            slot: 2,
            child: 41,
            child_id: id(),
            child_log: s("/log"),
            issue: Some(s("#7")),
            source: None,
        },
        Event::LeftoverChildEnded {
            project: p(),
            slot: 2,
            child: 41,
            child_id: id(),
            child_log: s("/log"),
            issue: Some(s("#7")),
            source: None,
        },
        Event::ChildNotStarted {
            project: p(),
            slot: 2,
            child: 41,
            child_id: id(),
            kind: s("work"),
            why: s("launch-failed"),
            error: Some(s("no such file")),
        },
        Event::ChildClaimed {
            project: p(),
            slot: 2,
            child: 41,
            child_id: id(),
            issue: Some(s("#7")),
            source: None,
            record_id: Some(s("r-1")),
        },
        Event::BoxStarted {
            project: p(),
            slot: 2,
            child: 41,
            child_id: id(),
            issue: Some(s("#7")),
            source: None,
            phase: Some(s("build")),
            pass_log: Some(s("/pass")),
        },
        Event::WaitingOutALimit {
            project: p(),
            slot: 2,
            child: 41,
            child_id: id(),
            issue: Some(s("#7")),
            source: None,
            reset: Some(s("tomorrow")),
        },
        Event::WaitingOutALimitEnded {
            project: p(),
            slot: 2,
            child: 41,
            child_id: id(),
            issue: Some(s("#7")),
            source: None,
            reset: Some(s("tomorrow")),
        },
        Event::WaitingOnCi {
            project: p(),
            slot: 2,
            child: 41,
            child_id: id(),
            issue: s("#7"),
            pr_url: s("https://example.test/pull/9"),
            run_url: Some(s("https://example.test/runs/3")),
        },
        Event::RecoverOutcome {
            project: p(),
            issue: s("#7"),
            outcome: s("landed"),
        },
        Event::ChildEnded {
            project: p(),
            slot: 2,
            child: 41,
            child_id: id(),
            issue: Some(s("#7")),
            source: None,
            exit: s("exited"),
            code: Some(1),
            signal: Some(9),
            reason: Some(s("why not")),
            time_limit_seconds: Some(600),
            outcome: Some(s("parked")),
            recover: Some(s("released")),
            note: Some(s("a note")),
            why: Some(s("because")),
            settle_reason: Some(s("settled")),
            pr_url: Some(s("https://example.test/pr/1")),
            child_log: s("/log"),
            pass_logs: vec![s("/pass-1"), s("/pass-2")],
            stopped_on_request: true,
        },
        Event::ReportLineUndecodable {
            project: p(),
            slot: 2,
            child: 41,
            child_id: id(),
            line: s("{not json"),
        },
        Event::ImageBuildStarted {
            project: p(),
            slot: 2,
            child: 41,
            child_id: id(),
        },
        Event::ImageBuildFinished {
            project: p(),
            slot: 2,
            child: 41,
            child_id: id(),
        },
        Event::TurnExpired {
            project: p(),
            slot: 2,
            child: 41,
            child_id: id(),
        },
        Event::Held {
            project: p(),
            cause: HeldCause::Credentials {
                need: vec![vec![s("A"), s("B")], vec![s("C")]],
                files: vec![CredentialFile {
                    path: s("/p"),
                    problem: s("malformed"),
                    line: Some(3),
                }],
            }
            .into(),
        },
        Event::Held {
            project: p(),
            cause: HeldCause::ForeignClaim {
                issues: claimed(),
                history: s("not-katabatic"),
                stamped_at: Some(s("2026-01-02T03:04:05Z")),
            }
            .into(),
        },
        Event::Held {
            project: p(),
            cause: HeldCause::Box.into(),
        },
        Event::Held {
            project: p(),
            cause: HeldCause::Runtime {
                reason: s("no nix"),
            }
            .into(),
        },
        Event::Held {
            project: p(),
            cause: HeldCause::ModelAccount.into(),
        },
        Event::HoldEnded {
            project: p(),
            cause: HoldEndedCause::Credentials.into(),
        },
        Event::HoldEnded {
            project: p(),
            cause: HoldEndedCause::ForeignClaim { issues: claimed() }.into(),
        },
        Event::HoldEnded {
            project: p(),
            cause: HoldEndedCause::Runtime {
                reason: s("no nix"),
            }
            .into(),
        },
        Event::HoldEnded {
            project: p(),
            cause: HoldEndedCause::Box { output: s("/o") }.into(),
        },
        Event::BoxBuilt {
            project: p(),
            result: s("passed"),
            output: s("/o"),
            seconds: 12,
        },
        Event::ForeignClaimsChanged {
            project: p(),
            issues: claimed(),
        },
        Event::ExternalBlockersChanged {
            project: p(),
            issues: vec![BlockedIssue {
                issue: s("#7"),
                blocker: s("other#3"),
                project: Some(s("beta")),
                state: s("unreadable"),
                error: Some(s("launcher said no")),
            }],
        },
        Event::PoolResized { from: 2, to: 4 },
        Event::ModelAccountLimited {
            acct: Some(s("acct")),
        },
        Event::ModelAccountReleased {
            acct: Some(s("acct")),
        },
        Event::ProjectAsleep { project: p() },
        Event::ProjectAwake { project: p() },
        Event::BackingOff { project: p() },
        Event::BackingOffEnded { project: p() },
        Event::DemandChanged {
            project: p(),
            research: 1,
            work: 2,
            recover: 3,
            security: 0,
        },
        Event::ProbeFailed {
            project: p(),
            cause: s("exited"),
            code: Some(1),
            signal: Some(9),
            class: Some(s("auth")),
            message: Some(s("bad token")),
            time_limit_seconds: Some(30),
            output: Some(s("/probe")),
        },
        Event::ProbeRateLimited {
            project: p(),
            reset: Some(s("2026-01-02T03:04:05Z")),
            output: s("/probe"),
        },
        Event::ProbeRecovered { project: p() },
        Event::SweepFailed {
            project: p(),
            output: Some(s("/sweep")),
        },
        Event::SweepRecovered { project: p() },
        Event::LateMergeRecorded {
            project: p(),
            issue: s("#7"),
        },
        Event::PrMerged {
            project: p(),
            slot: Some(2),
            child: Some(41),
            child_id: id(),
            issue: s("#7"),
            pr_url: Some(s("https://example.test/pr/1")),
            late: false,
        },
        Event::RequestAccepted {
            request: s("q-1"),
            kind: RequestKind::CheckNow.into(),
            target: s("alpha"),
            origin: Origin::Cli { user: s("sam") }.into(),
        },
        Event::RequestRefused {
            request: s("q-2"),
            kind: Some(RequestKind::Abort.into()),
            target: Some(s("c-1")),
            origin: Some(Origin::Dashboard.into()),
            reason: Refusal::Stale.into(),
        },
        Event::TrialBroughtForward {
            project: p(),
            request: s("q-3"),
        },
        Event::Paused {
            project: p(),
            made: Some(s("2026-01-02T03:04:05Z")),
            origin: Some(Origin::Cli { user: s("sam") }.into()),
            ends: s("2026-01-03T03:04:05Z"),
        },
        Event::Resumed { project: p() },
        Event::PauseExpired {
            project: p(),
            ends: s("2026-01-03T03:04:05Z"),
        },
        Event::Stopping,
        Event::BeganWaitingToReplaceItself {
            running: s("/nix/store/old"),
            applied: s("/nix/store/new"),
        },
        Event::ReplacementCancelled {
            running: s("/nix/store/old"),
            applied: s("/nix/store/new"),
        },
        Event::ReplacementFailed {
            running: s("/nix/store/old"),
            applied: s("/nix/store/new"),
            why: s("exec failed"),
        },
        Event::Replaced {
            old: s("/nix/store/old"),
            new: s("/nix/store/new"),
            children: 3,
        },
        Event::EventsLost {
            count: 5,
            from: s("2026-01-02T03:04:05Z"),
            to: s("2026-01-02T03:04:09Z"),
        },
    ]
}

#[test]
fn every_kind_of_event_the_writer_makes_reads_back_as_the_same_event() {
    let mut made = Vec::new();
    for event in every_kind() {
        let line = written(&event);
        let value: serde_json::Value = serde_json::from_str(&line).unwrap();
        made.push(value["event"].as_str().unwrap().to_owned());
        assert_eq!(read(&line).map(|r| r.event), Ok(event), "{line}");
    }
    let missing: Vec<_> = kinds()
        .iter()
        .filter(|kind| !made.iter().any(|written| written == *kind))
        .collect();
    assert!(missing.is_empty(), "kinds with no case here: {missing:?}");
}

#[test]
fn a_variants_name_gives_the_kind_it_is_written_with() {
    for event in every_kind() {
        let value: serde_json::Value = serde_json::from_str(&written(&event)).unwrap();
        let debug = format!("{event:?}");
        let variant: String = debug.chars().take_while(|c| c.is_alphanumeric()).collect();
        assert_eq!(kind_named(&variant), value["event"].as_str().unwrap());
    }
}

/// `event` as a build from before `field` existed wrote it: the same line with that key gone.
fn without(event: &Event, field: &str) -> String {
    let mut value: serde_json::Value = serde_json::from_str(&written(event)).unwrap();
    assert!(
        value.as_object_mut().unwrap().remove(field).is_some(),
        "{field} not on the line"
    );
    serde_json::to_string(&value).unwrap()
}

#[test]
fn a_line_from_before_a_field_was_added_reads_as_its_own_kind_with_the_default() {
    let p = || s("alpha");
    let cases = [
        (
            "seconds",
            Event::BoxBuilt {
                project: p(),
                result: s("passed"),
                output: s("/o"),
                seconds: 12,
            },
            Event::BoxBuilt {
                project: p(),
                result: s("passed"),
                output: s("/o"),
                seconds: 0,
            },
        ),
        (
            "childLog",
            Event::LeftoverChildGone {
                project: p(),
                slot: 2,
                child: 41,
                child_id: Some(s("c-1")),
                child_log: s("/log"),
                issue: Some(s("#7")),
                source: None,
            },
            Event::LeftoverChildGone {
                project: p(),
                slot: 2,
                child: 41,
                child_id: Some(s("c-1")),
                child_log: s(""),
                issue: Some(s("#7")),
                source: None,
            },
        ),
        (
            "childLog",
            Event::LeftoverChildAskedToStop {
                project: p(),
                slot: 2,
                child: 41,
                child_id: Some(s("c-1")),
                child_log: s("/log"),
                issue: Some(s("#7")),
                source: None,
            },
            Event::LeftoverChildAskedToStop {
                project: p(),
                slot: 2,
                child: 41,
                child_id: Some(s("c-1")),
                child_log: s(""),
                issue: Some(s("#7")),
                source: None,
            },
        ),
        (
            "childLog",
            Event::LeftoverChildEnded {
                project: p(),
                slot: 2,
                child: 41,
                child_id: Some(s("c-1")),
                child_log: s("/log"),
                issue: Some(s("#7")),
                source: None,
            },
            Event::LeftoverChildEnded {
                project: p(),
                slot: 2,
                child: 41,
                child_id: Some(s("c-1")),
                child_log: s(""),
                issue: Some(s("#7")),
                source: None,
            },
        ),
    ];
    for (field, full, expected) in cases {
        let line = without(&full, field);
        assert_eq!(
            read(&line).map(|r| r.event),
            Ok(expected),
            "{field} missing: {line}"
        );
    }
}

#[test]
fn a_source_claim_is_written_with_its_source_and_no_issue_and_reads_back() {
    let claimed = Event::ChildClaimed {
        project: s("alpha"),
        slot: 2,
        child: 41,
        child_id: Some(s("c-1")),
        issue: None,
        source: Some(s("dependabot")),
        record_id: None,
    };
    let line = written(&claimed);
    let value: serde_json::Value = serde_json::from_str(&line).unwrap();
    assert_eq!(value["source"], "dependabot");
    assert!(value.get("issue").is_none(), "{line}");
    assert_eq!(read(&line).map(|r| r.event), Ok(claimed));
}

#[test]
fn an_issue_claim_is_written_without_a_source_and_a_line_from_before_source_reads() {
    let claimed = Event::ChildClaimed {
        project: s("alpha"),
        slot: 2,
        child: 41,
        child_id: Some(s("c-1")),
        issue: Some(s("#7")),
        source: None,
        record_id: None,
    };
    let line = written(&claimed);
    assert!(!line.contains("source"), "{line}");
    assert!(line.contains(r#""issue":"#), "{line}");
    assert_eq!(read(&line).map(|r| r.event), Ok(claimed));
}

#[test]
fn a_source_childs_box_and_wait_events_carry_its_source_and_no_issue() {
    let (project, child_id) = (s("alpha"), Some(s("c-1")));
    for event in [
        Event::BoxStarted {
            project: project.clone(),
            slot: 2,
            child: 41,
            child_id: child_id.clone(),
            issue: None,
            source: Some(s("dependabot")),
            phase: Some(s("build")),
            pass_log: None,
        },
        Event::WaitingOutALimit {
            project: project.clone(),
            slot: 2,
            child: 41,
            child_id: child_id.clone(),
            issue: None,
            source: Some(s("dependabot")),
            reset: None,
        },
        Event::WaitingOutALimitEnded {
            project,
            slot: 2,
            child: 41,
            child_id,
            issue: None,
            source: Some(s("dependabot")),
            reset: None,
        },
    ] {
        let line = written(&event);
        let value: serde_json::Value = serde_json::from_str(&line).unwrap();
        assert_eq!(value["source"], "dependabot", "{line}");
        assert!(value.get("issue").is_none(), "{line}");
        assert_eq!(read(&line).map(|r| r.event), Ok(event));
    }
}

#[test]
fn a_demand_for_security_is_written_only_when_there_is_some_and_reads_as_none_otherwise() {
    let demand = |security| Event::DemandChanged {
        project: s("alpha"),
        research: 1,
        work: 2,
        recover: 3,
        security,
    };
    let line = written(&demand(4));
    assert!(line.contains(r#""recover":3,"security":4"#), "{line}");
    assert_eq!(read(&line).map(|r| r.event), Ok(demand(4)));

    let line = written(&demand(0));
    assert!(!line.contains("security"), "{line}");
    assert_eq!(read(&line).map(|r| r.event), Ok(demand(0)));
}
