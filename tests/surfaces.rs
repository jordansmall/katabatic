//! Committed fixtures for the files Katabatic writes, one directory per surface under
//! `tests/fixtures/`. A surface's test drives its real writer into a scratch directory and hands
//! that directory to [`check`]; adding a surface is a new fixture directory plus one such test.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use katabatic::events::{
    BlockedIssue, ClaimedIssue, CredentialFile, Event, HeldCause, HoldEndedCause, Writer,
};
use katabatic::status::{
    self, Applied, BackingOffStatus, ChildStatus, DemandReading, Katabatic, LastSweep,
    LeftoverState, LeftoverStatus, LogRemoval, OlderBuildChild, Pool, ProjectStatus, Replacement,
    Slot, SlotState, StartingTurn, Status, WaitingStatus,
};
use katabatic::status_command;

static COUNTER: AtomicU64 = AtomicU64::new(0);

fn scratch(label: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!(
        "katabatic-surfaces-{label}-{}-{}-{nanos}",
        std::process::id(),
        COUNTER.fetch_add(1, Ordering::Relaxed)
    ));
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn files(dir: &Path) -> BTreeMap<String, String> {
    let Ok(entries) = fs::read_dir(dir) else {
        return BTreeMap::new();
    };
    entries
        .map(|entry| {
            let entry = entry.unwrap();
            let name = entry.file_name().to_string_lossy().into_owned();
            (name, fs::read_to_string(entry.path()).unwrap())
        })
        .collect()
}

/// Compare every file of `produced` with `tests/fixtures/<surface>/`, both ways. Katabatic's own
/// version is masked as `VERSION` in what was produced, because every release bumps it. Only a
/// whole JSON string value is masked, so a longer version or a path containing it is left alone.
fn check(surface: &str, produced: &Path) -> Result<(), String> {
    let fixtures = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures")
        .join(surface);
    let committed = files(&fixtures);
    let quoted_version = format!("\"{}\"", env!("CARGO_PKG_VERSION"));
    let produced: BTreeMap<String, String> = files(produced)
        .into_iter()
        .map(|(name, text)| (name, text.replace(&quoted_version, "\"VERSION\"")))
        .collect();

    let mut problems = Vec::new();
    for (name, text) in &produced {
        if committed.get(name) != Some(text) {
            problems.push(format!(
                "tests/fixtures/{surface}/{name} is out of step with its writer.\n\
                 Replace it with the following:\n{text}"
            ));
        }
    }
    for name in committed
        .keys()
        .filter(|name| !produced.contains_key(*name))
    {
        problems.push(format!(
            "tests/fixtures/{surface}/{name} is out of step with its writer, which no longer \
             produces it.\nDelete it."
        ));
    }
    if problems.is_empty() {
        Ok(())
    } else {
        Err(problems.join("\n"))
    }
}

fn s(text: &str) -> String {
    text.to_string()
}

fn some(text: &str) -> Option<String> {
    Some(s(text))
}

fn issue(kind: &str, number: &str) -> ClaimedIssue {
    ClaimedIssue {
        kind: s(kind),
        issue: s(number),
    }
}

fn blocked(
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
fn blocked_sample() -> Vec<BlockedIssue> {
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

/// Drive the real writer through one of every event shape into a scratch state root and return
/// the root's `events` directory.
fn produce_events() -> PathBuf {
    let root = scratch("events");
    let mut writer = Writer::new(&root, Vec::new()).unwrap();
    let project = "demo";
    let log = "/var/lib/katabatic/projects/demo/logs/child-7.log";
    let pass_log = "/var/lib/katabatic/projects/demo/logs/pass-1.log";
    let events = vec![
        Event::ChildStarted {
            project: s(project),
            slot: 1,
            child: 7,
            kind: s("work"),
            child_log: s(log),
            pin: s("0123456789abcdef0123456789abcdef01234567"),
            spindrift_version: s("1.4.2"),
            configuration_revision: some("fedcba9876543210fedcba9876543210fedcba98"),
        },
        Event::ChildNotStarted {
            project: s(project),
            slot: 2,
            child: 8,
            kind: s("research"),
            why: s("held"),
            error: None,
        },
        Event::ChildNotStarted {
            project: s(project),
            slot: 2,
            child: 9,
            kind: s("research"),
            why: s("launch-failed"),
            error: some("No such file or directory (os error 2)"),
        },
        Event::ChildClaimed {
            project: s(project),
            slot: 1,
            child: 7,
            issue: s("152"),
            record_id: some("rec-152"),
        },
        Event::BoxStarted {
            project: s(project),
            slot: 1,
            child: 7,
            issue: s("152"),
            phase: some("implement"),
            pass_log: some(pass_log),
        },
        Event::PrMerged {
            project: s(project),
            slot: Some(1),
            child: Some(7),
            issue: s("152"),
            pr_url: some("https://github.com/example/demo/pull/153"),
            late: false,
        },
        Event::ChildEnded {
            project: s(project),
            slot: 1,
            child: 7,
            issue: some("152"),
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
            issue: None,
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
            issue: None,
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
            line: s("{\"series\":"),
        },
        Event::TurnExpired {
            project: s(project),
            slot: 1,
            child: 7,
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
            },
        },
        Event::Held {
            project: s(project),
            cause: HeldCause::ForeignClaim {
                issues: vec![issue("work", "152"), issue("research", "153")],
                history: s("not-katabatic"),
                stamped_at: some("2026-01-01T00:00:00Z"),
            },
        },
        Event::HoldEnded {
            project: s(project),
            cause: HoldEndedCause::Credentials,
        },
        Event::HoldEnded {
            project: s(project),
            cause: HoldEndedCause::ForeignClaim {
                issues: vec![issue("work", "152")],
            },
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
            issue: s("152"),
            reset: some("2026-01-02T04:00:00Z"),
        },
        Event::WaitingOutALimit {
            project: s(project),
            slot: 2,
            child: 9,
            issue: s("153"),
            reset: None,
        },
        Event::WaitingOutALimitEnded {
            project: s(project),
            slot: 1,
            child: 7,
            issue: s("152"),
            reset: some("2026-01-02T04:00:00Z"),
        },
        Event::BoxBuilt {
            project: s(project),
            result: s("failed"),
            output: s("/var/lib/katabatic/projects/demo/box/build-1.log"),
            seconds: 42,
        },
        Event::Stopping,
    ];
    // 2026-01-02T03:04:05Z, then a second per event.
    let start = UNIX_EPOCH + Duration::from_secs(1_767_323_045);
    for (second, event) in events.iter().enumerate() {
        writer
            .write(start + Duration::from_secs(second as u64), event)
            .unwrap();
    }
    drop(writer);
    root.join("events")
}

#[test]
fn the_events_file_matches_its_fixture() {
    let produced = produce_events();
    let result = check("events", &produced);
    let _ = fs::remove_dir_all(produced.parent().unwrap());
    if let Err(message) = result {
        panic!("{message}");
    }
}

#[test]
fn a_changed_writer_output_fails_and_prints_the_replacement() {
    let produced = produce_events();
    let file = produced.join("2026-01-02.jsonl");
    let changed = fs::read_to_string(&file)
        .unwrap()
        .replace("\"event\":\"stopping\"", "\"event\":\"stopped\"");
    fs::write(&file, &changed).unwrap();

    let message = check("events", &produced).unwrap_err();
    let _ = fs::remove_dir_all(produced.parent().unwrap());

    assert!(
        message.starts_with(
            "tests/fixtures/events/2026-01-02.jsonl is out of step with its writer.\n\
             Replace it with the following:\n"
        ),
        "{message}"
    );
    assert!(message.ends_with(&changed), "{message}");
}

#[test]
fn a_file_the_writer_adds_fails_and_prints_its_contents() {
    let produced = produce_events();
    fs::write(produced.join("2026-01-03.jsonl"), "new\n").unwrap();

    let message = check("events", &produced).unwrap_err();
    let _ = fs::remove_dir_all(produced.parent().unwrap());

    assert_eq!(
        message,
        "tests/fixtures/events/2026-01-03.jsonl is out of step with its writer.\n\
         Replace it with the following:\nnew\n"
    );
}

#[test]
fn a_fixture_the_writer_no_longer_produces_fails_and_says_to_delete_it() {
    let produced = scratch("empty");

    let message = check("events", &produced).unwrap_err();
    let _ = fs::remove_dir_all(&produced);

    assert!(
        message.contains("tests/fixtures/events/2026-01-02.jsonl"),
        "{message}"
    );
    assert!(message.ends_with("Delete it."), "{message}");
}

#[test]
fn the_crate_version_is_masked_before_comparing() {
    let produced = scratch("version");
    fs::write(
        produced.join("2026-01-02.jsonl"),
        format!(
            "{{\"v\":\"{0}\",\"path\":\"/pkg-{0}/bin\",\"newer\":\"1{0}\"}}\n",
            env!("CARGO_PKG_VERSION")
        ),
    )
    .unwrap();

    let message = check("events", &produced).unwrap_err();
    let _ = fs::remove_dir_all(&produced);

    assert!(
        message.contains(&format!(
            "Replace it with the following:\n\
             {{\"v\":\"VERSION\",\"path\":\"/pkg-{0}/bin\",\"newer\":\"1{0}\"}}\n",
            env!("CARGO_PKG_VERSION")
        )),
        "{message}"
    );
}

fn sample_status() -> Status {
    let pin = "0123456789abcdef0123456789abcdef01234567";
    let revision = "fedcba9876543210fedcba9876543210fedcba98";
    let reading = |count, asked: &str, failed| DemandReading {
        count,
        asked: s(asked),
        failed,
    };
    Status {
        katabatic: Katabatic {
            spindrift_version: s("1.4.2"),
            configuration_revision: some(revision),
            build: s("/nix/store/aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa-katabatic-1.4.2"),
            applied: Applied {
                build: s("/nix/store/bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb-katabatic-1.4.3"),
                at: s("2026-01-02T03:03:30Z"),
            },
            replacement: Some(Replacement::Failed {
                why: s("Permission denied (os error 13)"),
            }),
            log_removal: Some(LogRemoval { days: 14 }),
        },
        pool: Pool {
            size: 3,
            slots: vec![
                Slot {
                    slot: 0,
                    state: SlotState::Busy,
                    project: some("demo"),
                    child: Some(7),
                },
                Slot {
                    slot: 1,
                    state: SlotState::Busy,
                    project: some("demo"),
                    child: Some(8),
                },
                Slot {
                    slot: 2,
                    state: SlotState::Busy,
                    project: some("demo"),
                    child: Some(3),
                },
            ],
            starting_turn: Some(StartingTurn {
                child: 7,
                since: s("2026-01-02T03:04:03Z"),
            }),
        },
        children: vec![
            ChildStatus {
                child: 7,
                project: s("demo"),
                slot: 0,
                kind: s("work"),
                issue: None,
                started: s("2026-01-02T03:04:03Z"),
                claimed: None,
                pin: s(pin),
                spindrift_version: s("1.4.2"),
                configuration_revision: some(revision),
                waiting: Some(WaitingStatus { reset: None }),
            },
            ChildStatus {
                child: 8,
                project: s("demo"),
                slot: 1,
                kind: s("work"),
                issue: some("42"),
                started: s("2026-01-02T03:00:00Z"),
                claimed: some("2026-01-02T03:01:30Z"),
                pin: s(pin),
                spindrift_version: s("1.4.2"),
                configuration_revision: some(revision),
                waiting: Some(WaitingStatus {
                    reset: some("2026-01-02T04:00:00Z"),
                }),
            },
        ],
        leftovers: vec![LeftoverStatus {
            child: 3,
            project: s("demo"),
            slot: 2,
            issue: some("17"),
            state: LeftoverState::AskedToStop,
        }],
        projects: vec![
            ProjectStatus {
                name: s("demo"),
                enabled: true,
                asleep: true,
                weight: Some(2),
                cap: Some(3),
                held: Vec::new(),
                probe_failed: false,
                probe_interval_seconds: Some(8),
                sweep_failing: false,
                last_sweep: Some(LastSweep {
                    ended: s("2026-01-02T03:03:30Z"),
                    succeeded: true,
                    skipped_logs: Vec::new(),
                }),
                backing_off: Some(BackingOffStatus {
                    failures: 3,
                    next_trial: some("2026-01-02T03:04:35Z"),
                }),
                running: 3,
                older_build_children: vec![OlderBuildChild {
                    child: 3,
                    slot: 2,
                    build: s("/nix/store/cccccccccccccccccccccccccccccccc-katabatic-1.4.1"),
                }],
                demand: BTreeMap::from([
                    (
                        s("recover"),
                        reading(Some(0), "2026-01-02T03:04:00Z", false),
                    ),
                    (
                        s("research"),
                        reading(Some(2), "2026-01-02T03:04:00Z", false),
                    ),
                    (s("work"), reading(Some(5), "2026-01-02T03:04:00Z", false)),
                ]),
                external_blockers: blocked_sample(),
                held_on_route: 3,
                pin: some(pin),
                spindrift_version: some("1.4.2"),
            },
            ProjectStatus {
                name: s("locked"),
                enabled: true,
                asleep: false,
                weight: Some(1),
                cap: None,
                held: vec![HeldCause::Credentials {
                    need: vec![
                        vec![s("ANTHROPIC_API_KEY")],
                        vec![s("CLAUDE_CODE_OAUTH_TOKEN")],
                    ],
                    files: vec![CredentialFile {
                        path: s("/etc/katabatic/locked.env"),
                        problem: s("absent"),
                        line: None,
                    }],
                }],
                probe_failed: true,
                probe_interval_seconds: Some(60),
                sweep_failing: true,
                last_sweep: Some(LastSweep {
                    ended: s("2026-01-02T03:03:50Z"),
                    succeeded: false,
                    skipped_logs: vec![s("open /state/logs/run-123.log: permission denied")],
                }),
                backing_off: None,
                running: 0,
                older_build_children: Vec::new(),
                demand: BTreeMap::from([
                    (s("recover"), reading(None, "2026-01-02T03:04:01Z", true)),
                    (s("research"), reading(None, "2026-01-02T03:04:01Z", true)),
                    (s("work"), reading(None, "2026-01-02T03:04:01Z", true)),
                ]),
                external_blockers: Vec::new(),
                held_on_route: 0,
                pin: some(pin),
                spindrift_version: some("1.4.2"),
            },
            ProjectStatus {
                name: s("limited"),
                enabled: true,
                asleep: false,
                weight: Some(1),
                cap: None,
                held: vec![HeldCause::ModelAccount],
                probe_failed: false,
                probe_interval_seconds: Some(30),
                sweep_failing: false,
                last_sweep: None,
                backing_off: None,
                running: 0,
                older_build_children: Vec::new(),
                demand: BTreeMap::new(),
                external_blockers: Vec::new(),
                held_on_route: 0,
                pin: some(pin),
                spindrift_version: some("1.4.2"),
            },
            ProjectStatus {
                name: s("quiet"),
                enabled: false,
                asleep: false,
                weight: None,
                cap: None,
                held: Vec::new(),
                probe_failed: false,
                probe_interval_seconds: None,
                sweep_failing: false,
                last_sweep: None,
                backing_off: None,
                running: 0,
                older_build_children: Vec::new(),
                demand: BTreeMap::new(),
                external_blockers: Vec::new(),
                held_on_route: 0,
                pin: None,
                spindrift_version: None,
            },
        ],
    }
}

/// Drive the real writer into a scratch state root and return that root.
fn produce_status() -> PathBuf {
    let root = scratch("status");
    // 2026-01-02T03:04:05Z
    let at = UNIX_EPOCH + Duration::from_secs(1_767_323_045);
    status::write(&root, at, &sample_status()).unwrap();
    root
}

#[test]
fn the_status_file_matches_its_fixture() {
    let produced = produce_status();
    let result = check("status", &produced);
    let _ = fs::remove_dir_all(&produced);
    if let Err(message) = result {
        panic!("{message}");
    }
}

#[test]
fn writing_the_status_again_replaces_the_document_whole() {
    let root = scratch("status-twice");
    let mut status = sample_status();
    let first = UNIX_EPOCH + Duration::from_secs(1_767_323_045);
    status::write(&root, first, &status).unwrap();

    status.projects.truncate(1);
    status.pool.starting_turn = None;
    status::write(&root, first + Duration::from_secs(9), &status).unwrap();

    let found = files(&root);
    let _ = fs::remove_dir_all(&root);
    assert_eq!(found.keys().collect::<Vec<_>>(), ["status.json"]);
    let document: serde_json::Value = serde_json::from_str(&found["status.json"]).unwrap();
    assert_eq!(document["at"], "2026-01-02T03:04:14Z");
    assert_eq!(document["projects"].as_array().unwrap().len(), 1);
    assert!(document["pool"]["startingTurn"].is_null());
}

#[test]
fn a_reader_polling_while_the_status_is_rewritten_never_sees_a_partial_document() {
    const WRITES: u64 = 1000;
    let root = scratch("status-polled");
    let small = sample_status();
    let mut large = sample_status();
    let projects = large.projects.clone();
    let children = large.children.clone();
    for _ in 0..40 {
        large.projects.extend(projects.iter().cloned());
        large.children.extend(children.iter().cloned());
    }

    let writer = {
        let root = root.clone();
        std::thread::spawn(move || {
            let base = UNIX_EPOCH + Duration::from_secs(1_767_323_045);
            for n in 0..WRITES {
                let status = if n % 2 == 0 { &large } else { &small };
                status::write(&root, base + Duration::from_secs(n), status).unwrap();
            }
        })
    };

    let target = status::path(&root);
    let mut reads = 0_u64;
    while !writer.is_finished() {
        match fs::read_to_string(&target) {
            Ok(text) => {
                let document: serde_json::Value =
                    serde_json::from_str(&text).unwrap_or_else(|error| {
                        panic!("a partial document ({error}): {} bytes", text.len())
                    });
                assert!(
                    document.get("schema").is_some(),
                    "no schema in {} bytes",
                    text.len()
                );
                reads += 1;
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound && reads == 0 => {}
            Err(error) => panic!("reading the status failed: {error}"),
        }
    }
    writer.join().unwrap();
    let _ = fs::remove_dir_all(&root);
    assert!(reads > 0, "the reader never saw the file");
}

#[test]
fn a_status_before_the_epoch_is_refused() {
    let root = scratch("status-early");
    let at = UNIX_EPOCH - Duration::from_secs(1);
    let error = status::write(&root, at, &sample_status()).unwrap_err();
    let found = files(&root);
    let _ = fs::remove_dir_all(&root);
    assert_eq!(error.kind(), std::io::ErrorKind::InvalidInput);
    assert!(found.is_empty());
}

#[test]
fn the_status_command_json_matches_its_fixture() {
    let root = produce_status();
    let document = status_command::read(&root).unwrap();
    // One hour, two minutes and three seconds after the status was written.
    let now = UNIX_EPOCH + Duration::from_secs(1_767_323_045 + 3_723);
    let text = status_command::machine(&document, now, false).unwrap();
    let produced = scratch("status-command");
    fs::write(produced.join("status.json"), text).unwrap();
    let result = check("status-command", &produced);
    let _ = fs::remove_dir_all(&root);
    let _ = fs::remove_dir_all(&produced);
    if let Err(message) = result {
        panic!("{message}");
    }
}

#[test]
fn the_disk_command_json_matches_its_fixture() {
    let scratch_root = scratch("disk-input");
    let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/description.json");
    let mut description: serde_json::Value =
        serde_json::from_slice(&fs::read(fixture).unwrap()).unwrap();
    description["projects"]["off"] = serde_json::json!({ "enabled": false });
    let description_path = scratch_root.join("description.json");
    fs::write(&description_path, description.to_string()).unwrap();

    let root = scratch_root.join("state");
    let write = |relative: &str, bytes: usize| {
        let path = root.join(relative);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, vec![b'x'; bytes]).unwrap();
    };
    write("projects/demo/katabatic-child-1-0.log", 10);
    write("projects/demo/pass-1.log", 100);
    write("projects/gone/old.log", 7);
    write("events/2026-01-02.jsonl", 20);

    let output = std::process::Command::new(env!("CARGO_BIN_EXE_katabatic"))
        .env_clear()
        .arg("--description")
        .arg(&description_path)
        .args(["disk", "--json", "--state-root"])
        .arg(&root)
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    let produced = scratch("disk");
    fs::write(produced.join("disk.json"), &output.stdout).unwrap();
    let result = check("disk", &produced);
    let _ = fs::remove_dir_all(&scratch_root);
    let _ = fs::remove_dir_all(&produced);
    if let Err(message) = result {
        panic!("{message}");
    }
}

#[test]
fn the_comparison_command_json_matches_its_fixtures() {
    let builds = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/comparison-builds");
    let scratch_root = scratch("comparison-input");
    let build = |fixture: &str| {
        let dir = scratch_root.join(fixture);
        fs::create_dir_all(&dir).unwrap();
        fs::copy(
            builds.join(format!("{fixture}.json")),
            dir.join("description.json"),
        )
        .unwrap();
        dir
    };
    let (base, changed) = (build("base"), build("changed"));
    let (before, after) = (build("projects-before"), build("projects-after"));

    let produced = scratch("comparison");
    // No earlier build is one argument: the new build alone.
    let cases: [(&str, Vec<&Path>); 4] = [
        ("changed", vec![&base, &changed]),
        ("identical", vec![&base, &base]),
        ("set-of-projects", vec![&before, &after]),
        ("no-earlier-build", vec![&after]),
    ];
    for (name, builds) in cases {
        let output = std::process::Command::new(env!("CARGO_BIN_EXE_katabatic"))
            .env_clear()
            .arg("compare")
            .args(builds)
            .arg("--json")
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        fs::write(produced.join(format!("{name}.json")), &output.stdout).unwrap();
    }
    let result = check("comparison", &produced);
    let _ = fs::remove_dir_all(&scratch_root);
    let _ = fs::remove_dir_all(&produced);
    if let Err(message) = result {
        panic!("{message}");
    }
}
