//! The one of-every-shape Events history, written through the real writer. Shared by
//! `surfaces.rs`, which pins the committed database fixtures to it, and the dashboard tests, which seed
//! their ordinary history with it.
// Each test crate that pulls this in uses only part of it.
#![allow(dead_code)]

use std::path::Path;
use std::time::{Duration, UNIX_EPOCH};

use katabatic::events::{
    BlockedIssue, ClaimedIssue, CredentialFile, Event, HeldCause, HoldEndedCause, Writer,
};
use katabatic::requests::{Kind, Origin, Refusal};

pub fn s(text: &str) -> String {
    text.to_string()
}

pub fn some(text: &str) -> Option<String> {
    Some(s(text))
}

pub fn issue(kind: &str, number: &str) -> ClaimedIssue {
    ClaimedIssue {
        kind: s(kind),
        issue: s(number),
    }
}

pub fn blocked(
    issue: &str,
    blocker: &str,
    project: Option<&str>,
    state: &str,
    error: Option<&str>,
) -> BlockedIssue {
    BlockedIssue {
        issue: s(issue),
        blocker: s(blocker),
        project: project.map(s),
        state: s(state),
        error: error.map(s),
    }
}

/// One open blocker with an owning Project, one without, and one unreadable.
pub fn blocked_sample() -> Vec<BlockedIssue> {
    vec![
        blocked("152", "example/other#5", Some("other"), "open", None),
        blocked("153", "#9", None, "open", None),
        blocked(
            "154",
            "example/gone#2",
            None,
            "unreadable",
            Some("could not read the issue"),
        ),
    ]
}

/// Drive the real writer through one of every event shape into the Events database under
/// `root`, a second apart from 2026-01-02T03:04:05Z.
pub fn write_fixture_history(root: &Path) {
    let mut writer = Writer::new(root, Vec::new()).unwrap();
    let project = "demo";
    let log = "/var/lib/katabatic/projects/demo/logs/child-7.log";
    let pass_log = "/var/lib/katabatic/projects/demo/logs/pass-1.log";
    let events = vec![
        Event::ChildStarted {
            project: s(project),
            slot: 1,
            child: 7,
            child_id: some("01945f2c-0000-7000-8000-000000000007"),
            kind: s("work"),
            child_log: s(log),
            pin: s("0123456789abcdef0123456789abcdef01234567"),
            spindrift_version: s("1.4.2"),
            configuration_revision: some("fedcba9876543210fedcba9876543210fedcba98"),
            model_account: some("work-acct"),
        },
        Event::ChildNotStarted {
            project: s(project),
            slot: 2,
            child: 8,
            child_id: some("01945f2c-0000-7000-8000-000000000008"),
            kind: s("research"),
            why: s("held"),
            error: None,
        },
        Event::ChildNotStarted {
            project: s(project),
            slot: 2,
            child: 9,
            child_id: some("01945f2c-0000-7000-8000-000000000009"),
            kind: s("research"),
            why: s("launch-failed"),
            error: some("No such file or directory (os error 2)"),
        },
        Event::ChildClaimed {
            project: s(project),
            slot: 1,
            child: 7,
            child_id: some("01945f2c-0000-7000-8000-000000000007"),
            issue: Some(s("152")),
            source: None,
            record_id: some("rec-152"),
        },
        Event::BoxStarted {
            project: s(project),
            slot: 1,
            child: 7,
            child_id: some("01945f2c-0000-7000-8000-000000000007"),
            issue: Some(s("152")),
            source: None,
            phase: some("implement"),
            pass_log: some(pass_log),
        },
        Event::PrMerged {
            project: s(project),
            slot: Some(1),
            child: Some(7),
            child_id: some("01945f2c-0000-7000-8000-000000000007"),
            issue: s("152"),
            pr_url: some("https://github.com/example/demo/pull/153"),
            late: false,
        },
        Event::ChildEnded {
            project: s(project),
            slot: 1,
            child: 7,
            child_id: some("01945f2c-0000-7000-8000-000000000007"),
            issue: some("152"),
            source: None,
            exit: s("exited"),
            code: Some(0),
            signal: None,
            reason: None,
            time_limit_seconds: None,
            outcome: some("complete"),
            recover: some("landed"),
            note: some("budget-exhausted"),
            why: some("pull request opened"),
            settle_reason: None,
            pr_url: some("https://github.com/example/demo/pull/153"),
            child_log: s(log),
            pass_logs: vec![s(pass_log)],
            stopped_on_request: false,
        },
        Event::ChildEnded {
            project: s(project),
            slot: 3,
            child: 10,
            child_id: some("01945f2c-0000-7000-8000-000000000010"),
            issue: None,
            source: None,
            exit: s("exited"),
            code: Some(0),
            signal: None,
            reason: some("nothing-claimed"),
            time_limit_seconds: None,
            outcome: None,
            recover: None,
            note: None,
            why: None,
            settle_reason: None,
            pr_url: None,
            child_log: s("/var/lib/katabatic/projects/demo/logs/child-10.log"),
            pass_logs: vec![],
            stopped_on_request: false,
        },
        Event::ChildEnded {
            project: s(project),
            slot: 2,
            child: 9,
            child_id: some("01945f2c-0000-7000-8000-000000000009"),
            issue: None,
            source: None,
            exit: s("timed-out"),
            code: None,
            signal: Some(9),
            reason: None,
            time_limit_seconds: Some(3600),
            outcome: None,
            recover: None,
            note: None,
            why: None,
            settle_reason: None,
            pr_url: None,
            child_log: s("/var/lib/katabatic/projects/demo/logs/child-9.log"),
            pass_logs: vec![],
            stopped_on_request: true,
        },
        Event::ReportLineUndecodable {
            project: s(project),
            slot: 1,
            child: 7,
            child_id: some("01945f2c-0000-7000-8000-000000000007"),
            line: s("{\"series\":"),
        },
        Event::TurnExpired {
            project: s(project),
            slot: 1,
            child: 7,
            child_id: some("01945f2c-0000-7000-8000-000000000007"),
        },
        Event::Held {
            project: s(project),
            cause: HeldCause::Credentials {
                need: vec![
                    vec![s("GITHUB_TOKEN")],
                    vec![s("GH_TOKEN"), s("GITHUB_PAT")],
                ],
                files: vec![
                    CredentialFile {
                        path: s("/var/lib/katabatic/projects/demo/credentials/absent.env"),
                        problem: s("absent"),
                        line: None,
                    },
                    CredentialFile {
                        path: s("/var/lib/katabatic/projects/demo/credentials/bad.env"),
                        problem: s("malformed"),
                        line: Some(3),
                    },
                ],
            }
            .into(),
        },
        Event::Held {
            project: s(project),
            cause: HeldCause::ForeignClaim {
                issues: vec![issue("work", "152"), issue("research", "153")],
                history: s("not-katabatic"),
                stamped_at: some("2026-01-01T00:00:00Z"),
            }
            .into(),
        },
        Event::HoldEnded {
            project: s(project),
            cause: HoldEndedCause::Credentials.into(),
        },
        Event::HoldEnded {
            project: s(project),
            cause: HoldEndedCause::ForeignClaim {
                issues: vec![issue("work", "152")],
            }
            .into(),
        },
        Event::ForeignClaimsChanged {
            project: s(project),
            issues: vec![issue("work", "154")],
        },
        Event::ExternalBlockersChanged {
            project: s(project),
            issues: blocked_sample(),
        },
        Event::PoolResized { from: 2, to: 3 },
        Event::ModelAccountLimited {
            acct: some("team-account"),
        },
        Event::ModelAccountLimited { acct: None },
        Event::ModelAccountReleased {
            acct: some("team-account"),
        },
        Event::ModelAccountReleased { acct: None },
        Event::ProjectAsleep {
            project: s(project),
        },
        Event::ProjectAwake {
            project: s(project),
        },
        Event::BackingOff {
            project: s(project),
        },
        Event::BackingOffEnded {
            project: s(project),
        },
        Event::DemandChanged {
            project: s(project),
            research: 1,
            work: 2,
            recover: 0,
            security: 0,
        },
        Event::ProbeFailed {
            project: s(project),
            cause: s("exited"),
            code: Some(1),
            signal: None,
            class: some("auth"),
            message: some("token expired"),
            time_limit_seconds: None,
            output: some("/var/lib/katabatic/projects/demo/katabatic-probe-1.log"),
        },
        Event::ProbeRateLimited {
            project: s(project),
            reset: some("2026-01-02T04:00:00Z"),
            output: s("/var/lib/katabatic/projects/demo/katabatic-probe-2.log"),
        },
        Event::ProbeRecovered {
            project: s(project),
        },
        Event::PrMerged {
            project: s(project),
            slot: None,
            child: None,
            child_id: None,
            issue: s("12"),
            pr_url: None,
            late: true,
        },
        Event::LateMergeRecorded {
            project: s(project),
            issue: s("12"),
        },
        Event::SweepFailed {
            project: s(project),
            output: some("/var/lib/katabatic/projects/demo/katabatic-late-merge-sweep-1-0.log"),
        },
        Event::SweepRecovered {
            project: s(project),
        },
        Event::WaitingOutALimit {
            project: s(project),
            slot: 1,
            child: 7,
            child_id: some("01945f2c-0000-7000-8000-000000000007"),
            issue: Some(s("152")),
            source: None,
            reset: some("2026-01-02T04:00:00Z"),
        },
        Event::WaitingOutALimit {
            project: s(project),
            slot: 2,
            child: 9,
            child_id: some("01945f2c-0000-7000-8000-000000000009"),
            issue: Some(s("153")),
            source: None,
            reset: None,
        },
        Event::WaitingOutALimitEnded {
            project: s(project),
            slot: 1,
            child: 7,
            child_id: some("01945f2c-0000-7000-8000-000000000007"),
            issue: Some(s("152")),
            source: None,
            reset: some("2026-01-02T04:00:00Z"),
        },
        Event::WaitingOnCi {
            project: s(project),
            slot: 1,
            child: 7,
            child_id: some("01945f2c-0000-7000-8000-000000000007"),
            issue: s("152"),
            pr_url: s("https://github.com/example/demo/pull/160"),
            run_url: None,
        },
        Event::WaitingOnCi {
            project: s(project),
            slot: 1,
            child: 7,
            child_id: some("01945f2c-0000-7000-8000-000000000007"),
            issue: s("152"),
            pr_url: s("https://github.com/example/demo/pull/160"),
            run_url: some("https://github.com/example/demo/actions/runs/9001"),
        },
        Event::BoxBuilt {
            project: s(project),
            result: s("failed"),
            output: s("/var/lib/katabatic/projects/demo/box/build-1.log"),
            seconds: 42,
        },
        Event::Stopping,
        Event::EventsLost {
            count: 12,
            from: s("2026-01-02T02:00:00Z"),
            to: s("2026-01-02T02:30:00Z"),
        },
        Event::RequestAccepted {
            request: s("01945f2c-0000-7000-8000-00000000000a"),
            kind: Kind::CheckNow.into(),
            target: s(project),
            origin: Origin::Cli { user: s("alice") }.into(),
        },
        Event::RequestRefused {
            request: s("01945f2c-0000-7000-8000-00000000000b"),
            kind: Some(Kind::CheckNow.into()),
            target: Some(s("gone")),
            origin: Some(Origin::Cli { user: s("alice") }.into()),
            reason: Refusal::NoSuchProject.into(),
        },
        Event::RequestRefused {
            request: s("01945f2c-0000-7000-8000-00000000000c"),
            kind: Some(Kind::CheckNow.into()),
            target: Some(s(project)),
            origin: Some(Origin::Cli { user: s("alice") }.into()),
            reason: Refusal::Stale.into(),
        },
        Event::RequestRefused {
            request: s("01945f2c-0000-7000-8000-00000000000d"),
            kind: None,
            target: None,
            origin: None,
            reason: Refusal::Unreadable.into(),
        },
        Event::RequestAccepted {
            request: s("01945f2c-0000-7000-8000-00000000000e"),
            kind: Kind::TryAgain.into(),
            target: s(project),
            origin: Origin::Cli { user: s("alice") }.into(),
        },
        Event::TrialBroughtForward {
            project: s(project),
            request: s("01945f2c-0000-7000-8000-00000000000e"),
        },
        Event::RequestRefused {
            request: s("01945f2c-0000-7000-8000-00000000000f"),
            kind: Some(Kind::TryAgain.into()),
            target: Some(s(project)),
            origin: Some(Origin::Cli { user: s("alice") }.into()),
            reason: Refusal::NotBackingOff.into(),
        },
        Event::RequestRefused {
            request: s("01945f2c-0000-7000-8000-0000000000f0"),
            kind: Some(Kind::Abort.into()),
            target: Some(s("01945f2c-0000-7000-8000-0000000000c1")),
            origin: Some(Origin::Cli { user: s("alice") }.into()),
            reason: Refusal::NoSuchChild.into(),
        },
        Event::Paused {
            project: s(project),
            made: some("2026-01-02T03:00:00Z"),
            origin: Some(Origin::Cli { user: s("alice") }.into()),
            ends: s("2026-01-02T05:00:00Z"),
        },
        Event::Resumed {
            project: s(project),
        },
        Event::PauseExpired {
            project: s(project),
            ends: s("2026-01-02T05:00:00Z"),
        },
        Event::ImageBuildStarted {
            project: s(project),
            slot: 1,
            child: 7,
            child_id: some("01945f2c-0000-7000-8000-000000000007"),
        },
        Event::ImageBuildFinished {
            project: s(project),
            slot: 1,
            child: 7,
            child_id: some("01945f2c-0000-7000-8000-000000000007"),
        },
    ];
    let start = UNIX_EPOCH + Duration::from_secs(1_767_323_045);
    for (second, event) in events.iter().enumerate() {
        writer
            .write(start + Duration::from_secs(second as u64), event)
            .unwrap();
    }
}
