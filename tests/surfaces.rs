//! Committed fixtures for the files Katabatic writes, one directory per surface under
//! `tests/fixtures/`. A surface's test drives its real writer into a scratch directory and hands
//! that directory to [`check`]; adding a surface is a new fixture directory plus one such test.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use katabatic::events::{ClaimedIssue, CredentialFile, Event, HeldCause, HoldEndedCause, Writer};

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
            reason: some("nothing-to-do"),
            time_limit_seconds: None,
            outcome: None,
            recover: None,
            note: None,
            why: None,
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
        Event::PoolResized { from: 2, to: 3 },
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
