//! `katabatic status`: reads the status file and reports it, taking no lock and writing nothing.

use std::fmt;
use std::fs;
use std::io;
use std::path::Path;
use std::time::{Duration, SystemTime};

use serde::Serialize;
use serde_json::Value;

use crate::events::parse_rfc3339;
use crate::status;
use crate::status_reader::{
    self, Child, HoldCause, Leftover, Pause, Project, SecuritySourceState, Slot,
};

/// The machine-readable form's own format marker, independent of the status file's.
pub const SCHEMA: u64 = 1;

#[derive(Debug)]
pub enum Error {
    /// There is no status file at this path.
    Missing(String),
    Read(String, io::Error),
    /// The State root lock could not be probed: the running check's own message.
    Probe(String),
    /// The file is not a status document this command understands.
    Malformed(String),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Missing(path) => write!(f, "no status file at {path}"),
            Error::Read(path, e) => write!(f, "cannot read the status file {path}: {e}"),
            Error::Probe(message) => write!(f, "{message}"),
            Error::Malformed(why) => write!(f, "{why}"),
        }
    }
}

impl std::error::Error for Error {}

/// The status file of `state_root`, parsed.
pub fn read(state_root: &Path) -> Result<Value, Error> {
    let path = status::path(state_root);
    let shown = path.display().to_string();
    let text = fs::read_to_string(&path).map_err(|e| match e.kind() {
        io::ErrorKind::NotFound => Error::Missing(shown.clone()),
        _ => Error::Read(shown.clone(), e),
    })?;
    let document: Value = serde_json::from_str(&text)
        .map_err(|e| Error::Malformed(format!("the status file {shown} is not JSON: {e}")))?;
    stamp(&document).map_err(|why| Error::Malformed(format!("the status file {shown} {why}")))?;
    Ok(document)
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Machine<'a> {
    schema: u64,
    running: bool,
    age_seconds: u64,
    status: &'a Value,
}

/// The document's own `at` text and time, once it carries the `schema` and `at` every form needs;
/// otherwise what it lacks, to follow "the status file".
fn stamp(document: &Value) -> Result<(&str, SystemTime), &'static str> {
    if document.get("schema").and_then(Value::as_u64).is_none() {
        return Err("has no integer \"schema\"");
    }
    let text = document.get("at").and_then(Value::as_str);
    let at = text.and_then(parse_rfc3339);
    at.map(|at| (text.unwrap_or_default(), at))
        .ok_or("has no \"at\" time in RFC 3339 form")
}

/// The document's own `at` text and how long before `now` it was written.
fn written(document: &Value, now: SystemTime) -> Result<(&str, Duration), Error> {
    let (text, at) =
        stamp(document).map_err(|why| Error::Malformed(format!("the status file {why}")))?;
    // A status written in the future (a clock set back) is as fresh as one can be.
    let age = now.duration_since(at).unwrap_or_default();
    Ok((text, age))
}

/// The machine-readable form: the status file's document unchanged, plus whether a Katabatic
/// holds the State root lock and how long before `now` the document was written.
pub fn machine(document: &Value, now: SystemTime, running: bool) -> Result<String, Error> {
    let (_, age) = written(document, now)?;
    let mut text = serde_json::to_string_pretty(&Machine {
        schema: SCHEMA,
        running,
        age_seconds: age.as_secs(),
        status: document,
    })
    .expect("a JSON value and integers always serialize");
    text.push('\n');
    Ok(text)
}

/// A duration as its two largest units: `45s`, `3m 2s`, `1h 2m`, `354d 3h`.
fn compact(age: Duration) -> String {
    let secs = age.as_secs();
    let (days, hours, minutes, seconds) = (
        secs / 86_400,
        secs % 86_400 / 3_600,
        secs % 3_600 / 60,
        secs % 60,
    );
    match (days, hours, minutes) {
        (0, 0, 0) => format!("{seconds}s"),
        (0, 0, _) => format!("{minutes}m {seconds}s"),
        (0, _, _) => format!("{hours}h {minutes}m"),
        _ => format!("{days}d {hours}h"),
    }
}

/// A text the file left empty, shown as `?`.
fn or_unknown(text: &str) -> &str {
    if text.is_empty() { "?" } else { text }
}

/// One hold, by the cause the reader names. A cause this command does not know is shown by its
/// name and remaining fields (`key value`, the value as JSON) rather than dropped; the known
/// causes that carry fields show them the same way, in key order, as the line has always read.
fn held(cause: &HoldCause) -> String {
    match cause {
        HoldCause::Credentials { need, files } => {
            let alternatives: Vec<String> = need.iter().map(|names| names.join(" + ")).collect();
            let mut line = format!("credentials, need {}", alternatives.join(" or "));
            for file in files {
                let (path, problem) = (or_unknown(&file.path), or_unknown(&file.problem));
                line.push_str(&format!("; {path}: {problem}"));
            }
            line
        }
        HoldCause::Box => "box".to_string(),
        HoldCause::ModelAccount => "model-account".to_string(),
        HoldCause::Runtime { reason } => fields(
            "runtime",
            reason.iter().map(|r| ("reason", Value::from(r.as_str()))),
        ),
        HoldCause::ForeignClaim {
            issues,
            history,
            stamped_at,
        } => {
            let issues: Vec<Value> = issues
                .iter()
                .map(|claimed| serde_json::json!({"issue": claimed.issue, "kind": claimed.kind}))
                .collect();
            fields(
                "foreign-claim",
                history
                    .iter()
                    .map(|h| ("history", Value::from(h.as_str())))
                    .chain([("issues", Value::Array(issues))])
                    .chain(
                        stamped_at
                            .iter()
                            .map(|s| ("stampedAt", Value::from(s.as_str()))),
                    ),
            )
        }
        HoldCause::Unknown { name, fields: rest } => fields(
            name.as_deref().unwrap_or("unknown"),
            rest.iter()
                .map(|(key, value)| (key.as_str(), value.clone())),
        ),
    }
}

fn fields<'a>(name: &str, rest: impl Iterator<Item = (&'a str, Value)>) -> String {
    let mut line = name.to_string();
    for (key, value) in rest {
        line.push_str(&format!("; {key} {value}"));
    }
    line
}

/// One Slot: its state, Project and Child. A Child that `leftovers` lists for this Slot reads as a
/// leftover; any other takes its kind and issue from `children`. Both match on Slot as well as id,
/// because a leftover carries the dead Katabatic's id, which a live Child may share.
fn slot_row(slot: &Slot, children: &[Child], leftovers: &[Leftover]) -> String {
    let id = slot.slot.map_or("?".to_string(), |n| n.to_string());
    let mut row = format!("  Slot {id}  {}", or_unknown(&slot.state));
    if let Some(project) = &slot.project {
        row.push_str(&format!("  {project}"));
    }
    if let Some(child) = slot.child {
        row.push_str(&format!("  Child {child}"));
        let details: Vec<String> = if let Some(leftover) = leftovers
            .iter()
            .find(|l| l.child == Some(child) && Some(l.slot) == slot.slot)
        {
            [
                Some("leftover".to_string()),
                leftover
                    .issue
                    .as_ref()
                    .map(|issue| format!("issue {issue}")),
                Some("asked to stop".to_string()),
            ]
            .into_iter()
            .flatten()
            .collect()
        } else {
            children
                .iter()
                .filter(|c| c.child == Some(child) && c.slot == slot.slot)
                .flat_map(|c| {
                    [
                        Some(&c.kind).filter(|kind| !kind.is_empty()).cloned(),
                        c.issue.as_ref().map(|issue| format!("issue {issue}")),
                        c.source.as_ref().map(|source| format!("source {source}")),
                        c.waiting
                            .as_ref()
                            .map(|_| "waiting out a limit".to_string()),
                        c.waiting
                            .as_ref()
                            .and_then(|w| w.reset.as_ref())
                            .map(|reset| format!("resets {reset}")),
                    ]
                })
                .flatten()
                .collect()
        };
        if !details.is_empty() {
            row.push_str(&format!(" ({})", details.join(", ")));
        }
    }
    row
}

/// A pause. `made` and `origin` are absent for a pause file the program could not fully read.
fn paused(pause: &Pause) -> String {
    let mut shown = format!("until {}", or_unknown(&pause.ends));
    if let Some(made) = &pause.made {
        shown.push_str(&format!(", made {made}"));
    }
    if let Some(origin) = &pause.origin {
        if let Some(user) = &origin.user {
            shown.push_str(&format!(" by {user}"));
        }
        if let Some(via) = &origin.via {
            shown.push_str(&format!(" via {via}"));
        }
    }
    shown
}

fn security_state(state: &SecuritySourceState) -> String {
    match state {
        SecuritySourceState::Due => "due".to_string(),
        SecuritySourceState::NotDue { until } => format!("not due until {until}"),
        SecuritySourceState::NotDueUntilTipMove => "not due until the tip moves".to_string(),
        SecuritySourceState::Unreadable {
            reason: Some(reason),
        } => format!("unreadable: {reason}"),
        SecuritySourceState::Unreadable { reason: None } => "unreadable".to_string(),
        SecuritySourceState::NotKnown => "not known".to_string(),
        SecuritySourceState::Unknown { state: Some(state) } => format!("state {state}"),
        SecuritySourceState::Unknown { state: None } => "state unknown".to_string(),
    }
}

fn project_rows(project: &Project) -> Vec<String> {
    let mut row = format!("  {}", project.name);
    match project.enabled {
        Some(true) => row.push_str("  enabled"),
        Some(false) => row.push_str("  disabled"),
        None => {}
    }
    if project.asleep {
        row.push_str("  asleep");
    }
    if let Some(running) = project.running {
        row.push_str(&format!("  {running} running"));
    }
    if project.probe_failed {
        row.push_str("  probe failed");
    }
    if project.sweep_failing {
        row.push_str("  failing to sweep");
    }
    let mut rows = vec![row];
    let demand: Vec<String> = project
        .demand
        .iter()
        .map(|(kind, ask)| match ask.count {
            Some(count) => format!("{kind} {count}"),
            None => format!("{kind} unknown"),
        })
        .collect();
    if !demand.is_empty() {
        rows.push(format!("    Demand: {}", demand.join(", ")));
    }
    for source in &project.security_sources {
        rows.push(format!(
            "    Security source {}: {}",
            source.name,
            security_state(&source.state)
        ));
    }
    for cause in &project.held {
        rows.push(format!("    Held: {}", held(cause)));
    }
    if let Some(pause) = &project.pause {
        rows.push(format!("    Paused: {}", paused(pause)));
    }
    for entry in &project.older_build_children {
        let child = entry.child.map_or("?".to_string(), |c| c.to_string());
        let slot = entry.slot.map_or("?".to_string(), |s| s.to_string());
        rows.push(format!(
            "    Older build: Child {child} in Slot {slot}, {}",
            or_unknown(&entry.build)
        ));
    }
    rows
}

/// The human form: the Pool, each Slot and each Project of the status file's document, whether a
/// Katabatic (the process `holder`) holds the State root lock, and how long ago it was written.
/// Fields beyond the ones shown here are ignored, and an absent one is left out.
pub fn human(document: &Value, now: SystemTime, holder: Option<i32>) -> Result<String, Error> {
    let (at, age) = written(document, now)?;
    let status = status_reader::tolerant(document);
    let mut lines = vec![
        match holder {
            Some(0) => {
                "Katabatic is running (in a process outside this PID namespace).".to_string()
            }
            Some(pid) => format!("Katabatic is running (process {pid})."),
            None => "Katabatic is not running.".to_string(),
        },
        format!("Status written {at}, {} ago.", compact(age)),
    ];
    let versions: Vec<String> = [
        status
            .katabatic
            .spindrift_version
            .map(|v| format!("Spindrift {v}")),
        status
            .katabatic
            .configuration_revision
            .map(|v| format!("configuration {v}")),
    ]
    .into_iter()
    .flatten()
    .collect();
    if !versions.is_empty() {
        lines.push(versions.join(", "));
    }

    let pool = &status.pool;
    lines.push(String::new());
    lines.push(match pool.size {
        Some(size) => format!("Pool: {size} Slots"),
        None => "Pool: size unknown".to_string(),
    });
    lines.extend(
        pool.slots
            .iter()
            .map(|s| slot_row(s, &status.children, &status.leftovers)),
    );
    if let Some(turn) = &pool.starting_turn {
        let child = turn.child.map_or("?".to_string(), |c| c.to_string());
        let mut row = format!("  Starting turn: Child {child}");
        if let Some(since) = &turn.since {
            row.push_str(&format!(" since {since}"));
        }
        lines.push(row);
    }

    lines.push(String::new());
    lines.push("Projects".to_string());
    lines.extend(status.projects.iter().flat_map(project_rows));
    // The status file is data from disk, not trusted text: keep its control bytes (ANSI escapes)
    // off the operator's terminal. No rendered line intentionally holds one.
    let lines: Vec<String> = lines.iter().map(|l| escape_controls(l)).collect();
    Ok(lines.join("\n") + "\n")
}

pub(crate) fn escape_controls(line: &str) -> String {
    let mut out = String::with_capacity(line.len());
    for c in line.chars() {
        if c.is_control() {
            out.extend(c.escape_default());
        } else {
            out.push(c);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn now() -> SystemTime {
        parse_rfc3339("2026-01-02T03:04:10Z").unwrap()
    }

    #[test]
    fn the_human_form_renders_a_document_with_another_marker() {
        let document: Value = serde_json::from_str(include_str!(
            "../tests/fixtures/dashboard/unknown-marker/status.json"
        ))
        .unwrap();
        let text = human(&document, now(), None).unwrap();
        let without_clock: Vec<&str> = text
            .lines()
            .filter(|line| !line.starts_with("Status written"))
            .collect();
        assert_eq!(
            without_clock,
            [
                "Katabatic is not running.",
                "Spindrift 1.4.2, configuration fedcba9876543210fedcba9876543210fedcba98",
                "",
                "Pool: 3 Slots",
                "  Slot 0  busy  marker-two-project-zq  Child 7 (work)",
                "  Slot 1  busy  demo  Child 8 (work, issue 42)",
                "  Slot 2  busy  demo  Child 3 (leftover, issue 17, asked to stop)",
                "  Starting turn: Child 7 since 2026-01-02T03:04:03Z",
                "",
                "Projects",
                "  demo  enabled  3 running",
                "    Demand: recover 0, research 2, work 5",
                "    Older build: Child 3 in Slot 2, /nix/store/cccccccccccccccccccccccccccccccc-katabatic-1.4.1",
                "  locked  enabled  0 running  probe failed  failing to sweep",
                "    Demand: recover unknown, research unknown, work unknown",
                "    Held: credentials, need ANTHROPIC_API_KEY or CLAUDE_CODE_OAUTH_TOKEN; /etc/katabatic/locked.env: absent",
                "  quiet  disabled  0 running",
            ]
        );
    }

    /// The human form of a document whose `pool` and `projects` are as given.
    fn rendered(extra: Value) -> String {
        let mut document = json!({"schema": 1, "at": "2026-01-02T03:04:05Z"});
        document
            .as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        human(&document, now(), None).unwrap()
    }

    #[test]
    fn a_document_with_no_pool_says_its_size_is_unknown() {
        assert!(rendered(json!({})).contains("Pool: size unknown\n"));
    }

    #[test]
    fn a_slot_with_no_slot_number_shows_a_question_mark() {
        let text = rendered(json!({"pool": {"size": 1, "slots": [{"state": "idle"}]}}));
        assert!(text.contains("\n  Slot ?  idle\n"), "{text}");
    }

    #[test]
    fn a_slot_with_no_number_takes_its_child_details_from_an_entry_with_none() {
        let text = rendered(json!({
            "pool": {"size": 1, "slots": [{"state": "busy", "child": 4}]},
            "children": [{"child": 4, "kind": "work"}]
        }));
        assert!(
            text.contains("\n  Slot ?  busy  Child 4 (work)\n"),
            "{text}"
        );
    }

    #[test]
    fn a_project_with_no_name_shows_a_question_mark() {
        let text = rendered(json!({"projects": [{"enabled": true}]}));
        assert!(text.ends_with("\nProjects\n  ?  enabled\n"), "{text}");
    }

    #[test]
    fn a_null_asleep_and_a_dashboard_only_field_of_the_wrong_type_are_read_as_absent() {
        let text = rendered(json!({"projects": [
            {"name": "a", "asleep": null, "backingOff": {"failures": "x"}}
        ]}));
        assert!(text.ends_with("\nProjects\n  a\n"), "{text}");
    }

    #[test]
    fn an_older_build_child_with_no_id_shows_a_question_mark() {
        let text = rendered(json!({"projects": [
            {"name": "a", "olderBuildChildren": [{"slot": 2, "build": "/b"}]}
        ]}));
        assert!(
            text.contains("    Older build: Child ? in Slot 2, /b\n"),
            "{text}"
        );
    }

    /// The Held lines of one Project, as the human form shows them.
    fn held_lines(held: Value) -> Vec<String> {
        let document = json!({
            "schema": 1, "at": "2026-01-02T03:04:05Z", "pool": {"size": 1},
            "projects": [{"name": "a", "held": held}]
        });
        human(&document, now(), None)
            .unwrap()
            .lines()
            .filter_map(|line| line.strip_prefix("    Held: "))
            .map(str::to_string)
            .collect()
    }

    #[test]
    fn a_runtime_hold_shows_its_reason_as_json_text() {
        assert_eq!(
            held_lines(json!([
                {"cause": "runtime", "reason": "docker \"x\" is not running"},
                {"cause": "runtime"}
            ])),
            [
                r#"runtime; reason "docker \"x\" is not running""#,
                "runtime"
            ]
        );
    }

    #[test]
    fn a_foreign_claim_hold_shows_history_issues_and_stamp_in_key_order() {
        assert_eq!(
            held_lines(json!([
                {"cause": "foreign-claim", "history": "not-katabatic", "stampedAt": "2026-01-02T03:04:05Z",
                 "issues": [{"kind": "github", "issue": "42"}]},
                {"cause": "foreign-claim", "history": "already-in-progress", "issues": []}
            ])),
            [
                r#"foreign-claim; history "not-katabatic"; issues [{"issue":"42","kind":"github"}]; stampedAt "2026-01-02T03:04:05Z""#,
                r#"foreign-claim; history "already-in-progress"; issues []"#
            ]
        );
    }

    #[test]
    fn the_simple_and_unknown_holds_show_their_names_and_remaining_fields() {
        assert_eq!(
            held_lines(json!([
                {"cause": "box"}, {"cause": "model-account"},
                {"cause": "blocker", "issue": "9"}, {"issue": "9"}, 7
            ])),
            [
                "box",
                "model-account",
                r#"blocker; issue "9""#,
                r#"unknown; issue "9""#,
                "unknown"
            ]
        );
    }
}
