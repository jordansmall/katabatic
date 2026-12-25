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

/// The machine-readable form's own format marker, independent of the status file's.
pub const SCHEMA: u64 = 1;

#[derive(Debug)]
pub enum Error {
    /// There is no status file at this path.
    Missing(String),
    Read(String, io::Error),
    /// The State root lock could not be probed.
    Probe(io::Error),
    /// The file is not a status document this command understands.
    Malformed(String),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Missing(path) => write!(f, "no status file at {path}"),
            Error::Read(path, e) => write!(f, "cannot read the status file {path}: {e}"),
            Error::Probe(e) => write!(f, "cannot tell whether a Katabatic is running: {e}"),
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

fn text<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
    value.get(key).and_then(Value::as_str)
}

fn number(value: &Value, key: &str) -> Option<u64> {
    value.get(key).and_then(Value::as_u64)
}

fn list<'a>(value: &'a Value, key: &str) -> &'a [Value] {
    value
        .get(key)
        .and_then(Value::as_array)
        .map_or(&[], Vec::as_slice)
}

/// One hold, from the shape `events::HeldCause` serializes to. A cause this command does not know
/// is shown by its name and remaining fields rather than dropped.
fn held(entry: &Value) -> String {
    let cause = text(entry, "cause").unwrap_or("unknown");
    if cause == "credentials" {
        let alternatives: Vec<String> = list(entry, "need")
            .iter()
            .map(|names| {
                let names: Vec<&str> = names
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(Value::as_str)
                    .collect();
                names.join(" + ")
            })
            .collect();
        let mut line = format!("credentials, need {}", alternatives.join(" or "));
        for file in list(entry, "files") {
            let path = text(file, "path").unwrap_or("?");
            let problem = text(file, "problem").unwrap_or("?");
            line.push_str(&format!("; {path}: {problem}"));
        }
        return line;
    }
    let mut line = cause.to_string();
    for (key, value) in entry.as_object().into_iter().flatten() {
        if key != "cause" {
            line.push_str(&format!("; {key} {value}"));
        }
    }
    line
}

/// One Slot: its state, Project and Child. A Child that `leftovers` lists for this Slot reads as a
/// leftover; any other takes its kind and issue from `children`. Both match on Slot as well as id,
/// because a leftover carries the dead Katabatic's id, which a live Child may share.
fn slot_row(slot: &Value, children: &[Value], leftovers: &[Value]) -> String {
    let id = number(slot, "slot");
    let mut row = format!(
        "  Slot {}  {}",
        id.map_or("?".to_string(), |n| n.to_string()),
        text(slot, "state").unwrap_or("?")
    );
    if let Some(project) = text(slot, "project") {
        row.push_str(&format!("  {project}"));
    }
    if let Some(child) = number(slot, "child") {
        row.push_str(&format!("  Child {child}"));
        let same = |c: &&Value| number(c, "child") == Some(child) && number(c, "slot") == id;
        let details: Vec<String> = if let Some(leftover) = leftovers.iter().find(same) {
            [
                Some("leftover".to_string()),
                text(leftover, "issue").map(|issue| format!("issue {issue}")),
                Some("asked to stop".to_string()),
            ]
            .into_iter()
            .flatten()
            .collect()
        } else {
            children
                .iter()
                .filter(same)
                .flat_map(|c| {
                    let waiting = c.get("waiting").filter(|w| w.is_object());
                    [
                        text(c, "kind").map(str::to_string),
                        text(c, "issue").map(|issue| format!("issue {issue}")),
                        waiting.map(|_| "waiting out a limit".to_string()),
                        waiting
                            .and_then(|w| text(w, "reset"))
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

/// A pause, from the shape `status::PauseStatus` serializes to. `made` and `origin` are absent
/// for a pause file the program could not fully read.
fn paused(pause: &Value) -> String {
    let mut shown = format!("until {}", text(pause, "ends").unwrap_or("?"));
    if let Some(made) = text(pause, "made") {
        shown.push_str(&format!(", made {made}"));
    }
    if let Some(origin) = pause.get("origin").filter(|o| o.is_object()) {
        if let Some(user) = text(origin, "user") {
            shown.push_str(&format!(" by {user}"));
        }
        if let Some(via) = text(origin, "via") {
            shown.push_str(&format!(" via {via}"));
        }
    }
    shown
}

fn project_rows(project: &Value) -> Vec<String> {
    let mut row = format!("  {}", text(project, "name").unwrap_or("?"));
    match project.get("enabled").and_then(Value::as_bool) {
        Some(true) => row.push_str("  enabled"),
        Some(false) => row.push_str("  disabled"),
        None => {}
    }
    if project.get("asleep").and_then(Value::as_bool) == Some(true) {
        row.push_str("  asleep");
    }
    if let Some(running) = number(project, "running") {
        row.push_str(&format!("  {running} running"));
    }
    if project.get("probeFailed").and_then(Value::as_bool) == Some(true) {
        row.push_str("  probe failed");
    }
    if project.get("sweepFailing").and_then(Value::as_bool) == Some(true) {
        row.push_str("  failing to sweep");
    }
    let mut rows = vec![row];
    let demand: Vec<String> = project
        .get("demand")
        .and_then(Value::as_object)
        .into_iter()
        .flatten()
        .map(|(kind, ask)| match number(ask, "count") {
            Some(count) => format!("{kind} {count}"),
            None => format!("{kind} unknown"),
        })
        .collect();
    if !demand.is_empty() {
        rows.push(format!("    Demand: {}", demand.join(", ")));
    }
    for entry in list(project, "held") {
        rows.push(format!("    Held: {}", held(entry)));
    }
    if let Some(pause) = project.get("pause").filter(|p| p.is_object()) {
        rows.push(format!("    Paused: {}", paused(pause)));
    }
    for entry in list(project, "olderBuildChildren") {
        let child = number(entry, "child").map_or("?".to_string(), |c| c.to_string());
        let slot = number(entry, "slot").map_or("?".to_string(), |s| s.to_string());
        let build = text(entry, "build").unwrap_or("?");
        rows.push(format!(
            "    Older build: Child {child} in Slot {slot}, {build}"
        ));
    }
    rows
}

/// The human form: the Pool, each Slot and each Project of the status file's document, whether a
/// Katabatic (the process `holder`) holds the State root lock, and how long ago it was written.
/// Fields beyond the ones shown here are ignored, and an absent one is left out.
pub fn human(document: &Value, now: SystemTime, holder: Option<i32>) -> Result<String, Error> {
    let (at, age) = written(document, now)?;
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
    let katabatic = document.get("katabatic").unwrap_or(&Value::Null);
    let versions: Vec<String> = [
        text(katabatic, "spindriftVersion").map(|v| format!("Spindrift {v}")),
        text(katabatic, "configurationRevision").map(|v| format!("configuration {v}")),
    ]
    .into_iter()
    .flatten()
    .collect();
    if !versions.is_empty() {
        lines.push(versions.join(", "));
    }

    let pool = document.get("pool").unwrap_or(&Value::Null);
    lines.push(String::new());
    lines.push(match number(pool, "size") {
        Some(size) => format!("Pool: {size} Slots"),
        None => "Pool: size unknown".to_string(),
    });
    let children = list(document, "children");
    let leftovers = list(document, "leftovers");
    lines.extend(
        list(pool, "slots")
            .iter()
            .map(|s| slot_row(s, children, leftovers)),
    );
    if let Some(turn) = pool.get("startingTurn").filter(|t| !t.is_null()) {
        let child = number(turn, "child").map_or("?".to_string(), |c| c.to_string());
        let mut row = format!("  Starting turn: Child {child}");
        if let Some(since) = text(turn, "since") {
            row.push_str(&format!(" since {since}"));
        }
        lines.push(row);
    }

    lines.push(String::new());
    lines.push("Projects".to_string());
    lines.extend(list(document, "projects").iter().flat_map(project_rows));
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
