//! The human form rendered from the committed status fixture at a fixed `now`.

use std::fs;
use std::path::Path;
use std::time::{Duration, UNIX_EPOCH};

use katabatic::status_command::human;
use serde_json::{Value, json};

/// The fixture's `at`: 2026-01-02T03:04:05Z
const AT: u64 = 1_767_323_045;

fn fixture() -> Value {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/status/status.json");
    serde_json::from_str(&fs::read_to_string(path).unwrap()).unwrap()
}

/// The "Status written" line of the fixture rendered `after` seconds past its `at`.
fn written_line(after: u64) -> String {
    let now = UNIX_EPOCH + Duration::from_secs(AT + after);
    let text = human(&fixture(), now, None).unwrap();
    text.lines().nth(1).unwrap().to_string()
}

#[test]
fn the_age_is_shown_as_its_two_largest_units() {
    let day = 86_400;
    let cases = [
        (0, "0s"),
        (45, "45s"),
        (60, "1m 0s"),
        (182, "3m 2s"),
        (3_599, "59m 59s"),
        (3_600, "1h 0m"),
        (3_723, "1h 2m"),
        (day - 1, "23h 59m"),
        (day, "1d 0h"),
        (354 * day + 3 * 3_600 + 59 * 60 + 59, "354d 3h"),
    ];
    for (after, age) in cases {
        assert_eq!(
            written_line(after),
            format!("Status written 2026-01-02T03:04:05Z, {age} ago."),
            "{after}s after"
        );
    }
}

#[test]
fn a_status_written_in_the_future_is_zero_seconds_old() {
    let now = UNIX_EPOCH + Duration::from_secs(AT - 3_600);
    let text = human(&fixture(), now, None).unwrap();
    assert_eq!(
        text.lines().nth(1).unwrap(),
        "Status written 2026-01-02T03:04:05Z, 0s ago."
    );
}

#[test]
fn the_whole_human_form_of_the_fixture() {
    let now = UNIX_EPOCH + Duration::from_secs(AT + 182);
    let text = human(&fixture(), now, Some(4242)).unwrap();
    let expected = "\
Katabatic is running (process 4242).
Status written 2026-01-02T03:04:05Z, 3m 2s ago.
Spindrift 1.4.2, configuration fedcba9876543210fedcba9876543210fedcba98

Pool: 3 Slots
  Slot 0  busy  demo  Child 7 (work, waiting out a limit)
  Slot 1  busy  demo  Child 8 (work, issue 42, waiting out a limit, resets 2026-01-02T04:00:00Z)
  Slot 2  busy  demo  Child 3 (leftover, issue 17, asked to stop)
  Starting turn: Child 7 since 2026-01-02T03:04:03Z

Projects
  demo  enabled  asleep  3 running
    Demand: recover 0, research 2, work 5
    Security source osv: due
    Security source nvd: not due until 2026-01-03T00:00:00Z
    Security source feed: unreadable: no such file
    Older build: Child 3 in Slot 2, /nix/store/cccccccccccccccccccccccccccccccc-katabatic-1.4.1
  locked  enabled  0 running  probe failed  failing to sweep
    Demand: recover unknown, research unknown, work unknown
    Held: credentials, need ANTHROPIC_API_KEY or CLAUDE_CODE_OAUTH_TOKEN; /etc/katabatic/locked.env: absent
  limited  enabled  0 running
    Held: model-account
    Paused: until 2026-01-02T05:00:00Z, made 2026-01-02T03:00:00Z by alice via cli
  quiet  disabled  0 running
";
    assert_eq!(text, expected);
}

#[test]
fn a_hold_of_a_cause_the_command_does_not_know_shows_its_name_and_fields() {
    let mut document = fixture();
    document["projects"] = json!([{
        "name": "stuck",
        "enabled": true,
        "held": [{"cause": "blocker", "issue": "9"}],
    }]);
    let text = human(&document, UNIX_EPOCH + Duration::from_secs(AT), None).unwrap();
    assert!(
        text.lines().any(|l| l == "    Held: blocker; issue \"9\""),
        "{text}"
    );
}

#[test]
fn a_credentials_hold_joins_names_with_plus_and_lists_every_file() {
    let mut document = fixture();
    document["projects"] = json!([{
        "name": "locked",
        "held": [{
            "cause": "credentials",
            "need": [["ID", "SECRET"], ["TOKEN"]],
            "files": [
                {"path": "/a.env", "problem": "absent"},
                {"path": "/b.env", "problem": "unreadable"},
            ],
        }],
    }]);
    let text = human(&document, UNIX_EPOCH + Duration::from_secs(AT), None).unwrap();
    let held =
        "    Held: credentials, need ID + SECRET or TOKEN; /a.env: absent; /b.env: unreadable";
    assert!(text.lines().any(|l| l == held), "{text}");
}

#[test]
fn control_characters_in_the_status_file_are_escaped() {
    let mut document = fixture();
    document["projects"] = json!([{"name": "\u{1b}[31mred\nnext", "enabled": true}]);
    let text = human(&document, UNIX_EPOCH + Duration::from_secs(AT), None).unwrap();
    assert!(!text.contains('\u{1b}'), "{text:?}");
    assert!(
        text.lines().any(|l| l == r"  \u{1b}[31mred\nnext  enabled"),
        "{text}"
    );
}

#[test]
fn a_holder_reported_as_pid_zero_is_a_process_outside_this_pid_namespace() {
    let text = human(&fixture(), UNIX_EPOCH + Duration::from_secs(AT), Some(0)).unwrap();
    assert_eq!(
        text.lines().next().unwrap(),
        "Katabatic is running (in a process outside this PID namespace)."
    );
}

#[test]
fn a_pool_without_a_size_says_so() {
    let mut document = fixture();
    document["pool"].as_object_mut().unwrap().remove("size");
    let text = human(&document, UNIX_EPOCH + Duration::from_secs(AT), None).unwrap();
    assert!(text.lines().any(|l| l == "Pool: size unknown"), "{text}");
}

#[test]
fn a_project_failing_to_sweep_says_so() {
    let mut document = fixture();
    document["projects"] = json!([{
        "name": "stale",
        "enabled": true,
        "running": 0,
        "sweepFailing": true,
    }]);
    let text = human(&document, UNIX_EPOCH + Duration::from_secs(AT), None).unwrap();
    assert!(
        text.lines()
            .any(|l| l == "  stale  enabled  0 running  failing to sweep"),
        "{text}"
    );
}

#[test]
fn a_leftover_is_named_in_its_slot_without_borrowing_a_live_childs_details() {
    let mut document = fixture();
    document["pool"]["slots"][2] =
        json!({"slot": 2, "state": "busy", "project": "demo", "child": 8});
    document["leftovers"] = json!([
        {"child": 8, "project": "demo", "slot": 2, "issue": "17", "state": "asked-to-stop"},
    ]);
    let text = human(&document, UNIX_EPOCH + Duration::from_secs(AT), None).unwrap();
    let leftover = "  Slot 2  busy  demo  Child 8 (leftover, issue 17, asked to stop)";
    assert!(text.lines().any(|l| l == leftover), "{text}");
    let live = "  Slot 1  busy  demo  Child 8 (work, issue 42, waiting out a limit, resets 2026-01-02T04:00:00Z)";
    assert!(text.lines().any(|l| l == live), "{text}");
}

#[test]
fn a_leftover_not_yet_claimed_leaves_its_issue_out() {
    let mut document = fixture();
    document["pool"]["slots"][2] =
        json!({"slot": 2, "state": "busy", "project": "demo", "child": 3});
    document["leftovers"][0]["issue"] = Value::Null;
    let text = human(&document, UNIX_EPOCH + Duration::from_secs(AT), None).unwrap();
    let row = "  Slot 2  busy  demo  Child 3 (leftover, asked to stop)";
    assert!(text.lines().any(|l| l == row), "{text}");
}

#[test]
fn a_child_waiting_out_a_limit_says_so_with_the_reset_it_reported() {
    let mut document = fixture();
    document["children"][1]["waiting"] = json!({"reset": "2026-03-14T12:30:00Z"});
    let text = human(&document, UNIX_EPOCH + Duration::from_secs(AT), None).unwrap();
    let row = "  Slot 1  busy  demo  Child 8 (work, issue 42, waiting out a limit, resets 2026-03-14T12:30:00Z)";
    assert!(text.lines().any(|l| l == row), "{text}");

    document["children"][1]["waiting"] = json!({"reset": null});
    let text = human(&document, UNIX_EPOCH + Duration::from_secs(AT), None).unwrap();
    let row = "  Slot 1  busy  demo  Child 8 (work, issue 42, waiting out a limit)";
    assert!(text.lines().any(|l| l == row), "{text}");
}

#[test]
fn a_waiting_childs_reset_holding_a_newline_stays_on_its_own_row_with_the_newline_escaped() {
    let mut document = fixture();
    document["children"][1]["waiting"] = json!({"reset": "soon\nProjects"});
    let text = human(&document, UNIX_EPOCH + Duration::from_secs(AT), None).unwrap();
    let row = r"  Slot 1  busy  demo  Child 8 (work, issue 42, waiting out a limit, resets soon\nProjects)";
    assert!(text.lines().any(|l| l == row), "{text}");
}

#[test]
fn a_pause_this_build_could_not_fully_read_shows_only_its_end() {
    let mut document = fixture();
    document["projects"] = json!([{
        "name": "half",
        "enabled": true,
        "running": 0,
        "pause": {"ends": "2026-01-02T05:00:00Z"},
    }]);
    let text = human(&document, UNIX_EPOCH + Duration::from_secs(AT), None).unwrap();
    assert!(
        text.lines()
            .any(|l| l == "    Paused: until 2026-01-02T05:00:00Z"),
        "{text}"
    );
}

#[test]
fn a_security_childs_slot_line_shows_its_kind_and_source() {
    let mut document = fixture();
    document["children"][1]["kind"] = json!("security");
    document["children"][1]["issue"] = Value::Null;
    document["children"][1]["source"] = json!("osv");
    let text = human(&document, UNIX_EPOCH + Duration::from_secs(AT), None).unwrap();
    assert!(
        text.lines()
            .any(|l| l.starts_with("  Slot 1  busy  demo  Child 8 (security, source osv,")),
        "{text}"
    );
}

#[test]
fn a_demand_map_with_security_shows_its_count_between_research_and_work() {
    let mut document = fixture();
    document["projects"][0]["demand"]["security"] =
        json!({"count": 3, "asked": "2026-01-02T03:04:00Z", "failed": false});
    let text = human(&document, UNIX_EPOCH + Duration::from_secs(AT), None).unwrap();
    assert!(
        text.lines()
            .any(|l| l == "    Demand: recover 0, research 2, security 3, work 5"),
        "{text}"
    );
}

#[test]
fn each_security_source_is_a_row_after_the_demand_in_file_order() {
    let mut document = fixture();
    document["projects"][0]["securitySources"] = json!([
        {"name": "osv", "state": "due"},
        {"name": "nvd", "state": "not-due", "until": "2026-01-03T00:00:00Z"},
        {"name": "git", "state": "not-due-until-tip-move"},
        {"name": "feed", "state": "unreadable", "reason": "no such file"},
        {"name": "bare", "state": "unreadable"},
        {"name": "new", "state": "not-known"},
        {"name": "odd", "state": "sideways"},
        {"name": "odder"},
    ]);
    let text = human(&document, UNIX_EPOCH + Duration::from_secs(AT), None).unwrap();
    let lines: Vec<&str> = text.lines().collect();
    let at = lines
        .iter()
        .position(|l| *l == "    Demand: recover 0, research 2, work 5")
        .unwrap();
    assert_eq!(
        lines[at + 1..at + 9],
        [
            "    Security source osv: due",
            "    Security source nvd: not due until 2026-01-03T00:00:00Z",
            "    Security source git: not due until the tip moves",
            "    Security source feed: unreadable: no such file",
            "    Security source bare: unreadable",
            "    Security source new: not known",
            "    Security source odd: state sideways",
            "    Security source odder: state unknown",
        ],
        "{text}"
    );
    assert!(lines[at + 9].starts_with("    Older build:"), "{text}");
}
