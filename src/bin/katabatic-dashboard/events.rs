//! The Dashboard's own reading of the Events files. It names only the fields it shows and
//! ignores the rest, so a writer that adds a field or an event kind does not break it.

use std::collections::HashMap;
use std::fs;
use std::io::ErrorKind;
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::Value;

use crate::logs;
use crate::pages::escape;
use crate::status::{self, Reading};

/// How many of the most recent lines the page shows.
const LIMIT: usize = 200;

/// `YYYY-MM-DD.jsonl`; anything else in the directory is not an Events file.
fn is_day_file(path: &Path) -> bool {
    let name = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("");
    let Some(day) = name.strip_suffix(".jsonl") else {
        return false;
    };
    day.len() == 10
        && day.bytes().enumerate().all(|(at, byte)| match at {
            4 | 7 => byte == b'-',
            _ => byte.is_ascii_digit(),
        })
}

/// One thing to show: a line to interpret, or a row that is already known to be raw.
enum Entry {
    Line(String),
    Raw { shown: String, why: String },
}

/// The Events lines, newest first, at most `LIMIT`. Files are `<UTC day>.jsonl`, so name order
/// is time order; a line within a file is appended after the ones before it.
fn recent(state_root: &Path) -> Vec<Entry> {
    let dir = state_root.join("events");
    let mut entries = Vec::new();
    let unlisted = |error: std::io::Error| Entry::Raw {
        shown: dir.display().to_string(),
        why: format!("Shown raw, not interpreted: this directory could not be listed ({error})."),
    };
    let listing = match fs::read_dir(&dir) {
        Ok(listing) => listing,
        // Katabatic has not written an event yet.
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return entries,
        Err(error) => return vec![unlisted(error)],
    };
    let mut files = Vec::new();
    for entry in listing {
        match entry {
            Ok(entry) if is_day_file(&entry.path()) => files.push(entry.path()),
            Ok(_) => {}
            Err(error) => entries.push(unlisted(error)),
        }
    }
    files.sort();
    for path in files.iter().rev() {
        // Bytes, not a string: one line torn mid-character must not hide the lines around it.
        let bytes = match fs::read(path) {
            Ok(bytes) => bytes,
            Err(error) => {
                entries.push(Entry::Raw {
                    shown: path.display().to_string(),
                    why: format!(
                        "Shown raw, not interpreted: this file could not be read ({error})."
                    ),
                });
                continue;
            }
        };
        entries.extend(
            bytes
                .split(|&byte| byte == b'\n')
                .rev()
                .filter(|line| !line.iter().all(u8::is_ascii_whitespace))
                .map(|line| match String::from_utf8(line.to_vec()) {
                    Ok(line) => Entry::Line(line),
                    Err(_) => Entry::Raw {
                        shown: String::from_utf8_lossy(line).into_owned(),
                        why: "Shown raw, not interpreted: it is not valid UTF-8 (a write may \
                              have been cut short)."
                            .into(),
                    },
                }),
        );
        if entries.len() >= LIMIT {
            break;
        }
    }
    entries.truncate(LIMIT);
    entries
}

/// One interpreted event: an object that carries the marker this Dashboard was built for.
pub type Fields = serde_json::Map<String, Value>;

/// Every interpreted event, in the order written (files by name, lines as appended). Unlike
/// `recent` it is not capped, so an old Child is still found. Lines that are not interpreted
/// are skipped here; the Events page is where they are shown raw.
pub fn interpreted(state_root: &Path) -> Vec<Fields> {
    let Ok(listing) = fs::read_dir(state_root.join("events")) else {
        return Vec::new();
    };
    let mut files: Vec<_> = listing
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| is_day_file(path))
        .collect();
    files.sort();
    let mut events = Vec::new();
    for path in files {
        let Ok(bytes) = fs::read(path) else { continue };
        for line in bytes.split(|&byte| byte == b'\n') {
            if let Some(fields) = std::str::from_utf8(line).ok().and_then(interpret) {
                events.push(fields);
            }
        }
    }
    events
}

fn interpret(line: &str) -> Option<Fields> {
    match serde_json::from_str::<Value>(line) {
        Ok(Value::Object(fields))
            if fields.get("schema").and_then(Value::as_u64) == Some(SCHEMA) =>
        {
            Some(fields)
        }
        _ => None,
    }
}

fn text<'a>(fields: &'a Fields, key: &str) -> Option<&'a str> {
    fields.get(key).and_then(Value::as_str)
}

/// The Pass log paths one event names: `passLog` on a started box, `passLogs` on an ended Child.
fn pass_logs(event: &Fields) -> Vec<&str> {
    let mut paths: Vec<&str> = text(event, "passLog").into_iter().collect();
    paths.extend(
        event
            .get("passLogs")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(Value::as_str),
    );
    paths
}

/// What the events of one Child say about it.
#[derive(Default)]
struct Child {
    project: String,
    child: String,
    /// The `at` of its `child-started`.
    started: Option<String>,
    #[cfg_attr(
        not(test),
        expect(
            dead_code,
            reason = "read once the Ledger's Usage and Running land (#326, #327)"
        )
    )]
    slot: Option<String>,
    ended: bool,
    /// The `at` of the first event that ended it. For a `leftover-child-gone` or
    /// `leftover-child-ended` that is when the next run noticed the Child had gone,
    /// not when it ended.
    ended_at: Option<String>,
    outcome: Option<String>,
    note: Option<String>,
    issue: Option<String>,
    pr_url: Option<String>,
    child_log: Option<String>,
    /// The `at` of the newest event of this Child that names the Child log.
    child_log_at: Option<String>,
    pass_logs: Vec<String>,
}

/// Every Child, in the order its `child-started` was written, from one reading of the Events.
/// Child ids restart on a fresh run, so a Child's own events end where the same id starts
/// again. The next Katabatic run writes the `leftover-child-gone` / `leftover-child-ended` of a
/// Child it finds left behind, and its `leftover-child-asked-to-stop` of one it asks to stop,
/// possibly after that run started the same id itself, so those are applied to every Child of
/// that id, and kept only when their `childLog` is that Child's.
fn children(state_root: &Path) -> Vec<Child> {
    let mut all: Vec<Child> = Vec::new();
    // Indexes into `all` per (project, child id); the last is the one still receiving events.
    let mut by_key: HashMap<(String, String), Vec<usize>> = HashMap::new();
    for event in interpreted(state_root) {
        let (Some(project), Some(id)) = (text(&event, "project"), event.get("child").map(plain))
        else {
            continue;
        };
        let key = (project.to_string(), id);
        let kind = text(&event, "event").unwrap_or("");
        let at = text(&event, "at").map(str::to_string);
        if matches!(
            kind,
            "leftover-child-asked-to-stop" | "leftover-child-gone" | "leftover-child-ended"
        ) {
            for &index in by_key.get(&key).into_iter().flatten() {
                let child = &mut all[index];
                if child.child_log.is_none()
                    || text(&event, "childLog") != child.child_log.as_deref()
                {
                    continue;
                }
                // The Child may still be running after an ask to stop, so that only freshens
                // the log's time.
                if kind != "leftover-child-asked-to-stop" {
                    child.ended = true;
                    if child.ended_at.is_none() {
                        child.ended_at = at.clone();
                    }
                    if child.issue.is_none() {
                        child.issue = event.get("issue").map(plain);
                    }
                }
                child.child_log_at = at.clone();
            }
            continue;
        }
        if kind == "child-started" {
            by_key.entry(key.clone()).or_default().push(all.len());
            all.push(Child {
                project: key.0.clone(),
                child: key.1.clone(),
                started: at.clone(),
                slot: event.get("slot").map(plain),
                ..Child::default()
            });
        }
        let Some(&index) = by_key.get(&key).and_then(|indexes| indexes.last()) else {
            continue;
        };
        let child = &mut all[index];
        if matches!(kind, "child-claimed" | "child-ended")
            && let Some(issue) = event.get("issue")
        {
            child.issue = Some(plain(issue));
        }
        if kind == "child-ended" {
            child.ended = true;
            if child.ended_at.is_none() {
                child.ended_at = at.clone();
            }
            child.outcome = event.get("outcome").map(plain);
            child.note = event.get("note").map(plain);
            child.pr_url = text(&event, "prUrl").map(str::to_string);
        }
        if matches!(kind, "child-started" | "child-ended") && child.child_log.is_none() {
            child.child_log = text(&event, "childLog").map(str::to_string);
        }
        if child.child_log.is_some() && text(&event, "childLog") == child.child_log.as_deref() {
            child.child_log_at = at;
        }
        if matches!(kind, "box-started" | "child-ended") {
            for path in pass_logs(&event) {
                if !child.pass_logs.iter().any(|known| known == path) {
                    child.pass_logs.push(path.to_string());
                }
            }
        }
    }
    all
}

/// The drill-in for one Child, or `None` when no such Child started then.
pub fn render_child(
    state_root: &Path,
    project: &str,
    child: &str,
    started: &str,
) -> Option<String> {
    let facts = children(state_root).into_iter().find(|c| {
        c.project == project && c.child == child && c.started.as_deref() == Some(started)
    })?;
    let outcome = match (&facts.outcome, facts.ended) {
        (Some(outcome), _) => escape(outcome),
        (None, true) => "none recorded".into(),
        (None, false) => "none yet: this Child is still running".into(),
    };
    let pull_request = match facts.pr_url.as_deref() {
        Some(url) if url.starts_with("http://") || url.starts_with("https://") => {
            format!("<a href=\"{0}\">{0}</a>", escape(url))
        }
        Some(url) => escape(url),
        None => "none".into(),
    };
    let shown = |value: &Option<String>| value.as_deref().map_or("none".into(), escape);
    let removal_days = match status::read(state_root) {
        Reading::Decoded(status) => status.katabatic.log_removal.map(|removal| removal.days),
        _ => None,
    };
    let log_link = |path: &str, removable_at: Option<&str>| {
        if matches!(fs::metadata(path), Err(error) if error.kind() == ErrorKind::NotFound) {
            let pruned = removal_days
                .zip(removable_at)
                .is_some_and(|(days, at)| older_than(at, days));
            let word = if pruned { "pruned" } else { "missing" };
            return format!("{} <span class=\"{word}\">{word}</span>", escape(path));
        }
        format!(
            "<a href=\"{}\">{}</a>",
            escape(&logs::url(path)),
            escape(path)
        )
    };
    let passes = if facts.pass_logs.is_empty() {
        "none".into()
    } else {
        let links: Vec<String> = facts
            .pass_logs
            .iter()
            .map(|path| log_link(path, None))
            .collect();
        links.join("<br>")
    };
    Some(format!(
        "<h1>Child {} of {}, started {}</h1>\n<dl>\n<dt>Outcome</dt><dd>{outcome}</dd>\n\
         <dt>Note</dt><dd>{}</dd>\n<dt>Issue</dt><dd>{}</dd>\n\
         <dt>Pull request</dt><dd>{pull_request}</dd>\n<dt>Child log</dt><dd>{}</dd>\n\
         <dt>Pass logs</dt><dd>{passes}</dd>\n</dl>",
        escape(child),
        escape(project),
        escape(started),
        shown(&facts.note),
        shown(&facts.issue),
        facts
            .child_log
            .as_deref()
            .map_or("none".into(), |path| log_link(
                path,
                facts.child_log_at.as_deref()
            )),
    ))
}

/// A string as itself, anything else as compact JSON.
fn plain(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        other => other.to_string(),
    }
}

/// The marker this Dashboard was built for, carried on every line.
const SCHEMA: u64 = 1;

/// A line that is not interpreted, shown as written with why.
fn raw_row(line: &str, why: &str) -> String {
    format!(
        "<tr class=\"raw\"><td colspan=\"6\">{why} <code>{}</code></td></tr>\n",
        escape(line)
    )
}

/// The fields that get a column of their own.
const COLUMNS: [&str; 5] = ["at", "event", "project", "slot", "child"];

/// Every `child-started` as `(project, child id, at, childLog)`, in the order written.
type Starts = Vec<(String, String, String, Option<String>)>;

fn starts(state_root: &Path) -> Starts {
    interpreted(state_root)
        .iter()
        .filter(|event| text(event, "event") == Some("child-started"))
        .filter_map(|event| {
            Some((
                text(event, "project")?.to_string(),
                event.get("child").map(plain)?,
                text(event, "at")?.to_string(),
                text(event, "childLog").map(str::to_string),
            ))
        })
        .collect()
}

/// The leftover events that repeat the `childLog` their Child's `child-started` named.
const LEFTOVER_KINDS: [&str; 3] = [
    "leftover-child-gone",
    "leftover-child-asked-to-stop",
    "leftover-child-ended",
];

/// The drill-in link for the Child an event belongs to. Ids restart on a fresh run, and a
/// Child that fails to start still uses one up, so an id alone can name a different Child:
/// - `child-not-started` is never linked, as that Child has no start.
/// - a leftover event, written by a later run, is linked to the start whose `childLog` it
///   repeats, never to a start of the same id by position.
/// - any other event is linked to its latest start at or before it.
///
/// `None` when no such start is known, or when a segment is not plain: the drill-in route
/// compares its segments as received, so a segment that would need percent-encoding could
/// not be matched.
fn child_href(starts: &Starts, fields: &Fields) -> Option<String> {
    let event = text(fields, "event")?;
    let (project, child, at) = (
        text(fields, "project")?,
        fields.get("child").map(plain)?,
        text(fields, "at")?,
    );
    let same_child =
        |(p, c, _, _): &&(String, String, String, Option<String>)| p == project && *c == child;
    let (_, _, started, _) = if event == "child-not-started" {
        return None;
    } else if LEFTOVER_KINDS.contains(&event) {
        let log = text(fields, "childLog")?;
        starts
            .iter()
            .filter(same_child)
            .find(|(_, _, _, started_log)| started_log.as_deref() == Some(log))?
    } else {
        starts
            .iter()
            .filter(same_child)
            .rfind(|(_, _, started, _)| started.as_str() <= at)?
    };
    let plain_segment = |segment: &str| {
        !segment.is_empty()
            && segment
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || b"-._~:".contains(&byte))
    };
    [project, child.as_str(), started.as_str()]
        .iter()
        .all(|segment| plain_segment(segment))
        .then(|| format!("/child/{project}/{child}/{started}"))
}

fn event_row(fields: &Fields, starts: &Starts) -> String {
    let cell = |key: &str| escape(&fields.get(key).map(plain).unwrap_or_default());
    let child = match child_href(starts, fields) {
        Some(href) => format!("<a href=\"{}\">{}</a>", escape(&href), cell("child")),
        None => cell("child"),
    };
    let details: Vec<String> = fields
        .iter()
        .filter(|(key, _)| key.as_str() != "schema" && !COLUMNS.contains(&key.as_str()))
        .map(|(key, value)| format!("{}: {}", escape(key), escape(&plain(value))))
        .collect();
    format!(
        "<tr class=\"event\"><td>{}</td><td>{}</td><td>{}</td><td>{}</td><td>{}</td>\
         <td>{}</td></tr>\n",
        cell("at"),
        cell("event"),
        cell("project"),
        cell("slot"),
        child,
        details.join("<br>")
    )
}

fn line_row(line: &str, starts: &Starts) -> String {
    match serde_json::from_str::<Value>(line) {
        Ok(Value::Object(fields))
            if fields.get("schema").and_then(Value::as_u64) == Some(SCHEMA) =>
        {
            event_row(&fields, starts)
        }
        Ok(_) => raw_row(
            line,
            "Shown raw, not interpreted: it carries a marker this Dashboard was not built for.",
        ),
        Err(_) => raw_row(
            line,
            "Shown raw, not interpreted: it is not valid JSON (a write may have been cut short).",
        ),
    }
}

pub fn render(state_root: &Path) -> String {
    let entries = recent(state_root);
    if entries.is_empty() {
        return "<p>No events yet in this State root.</p>".into();
    }
    let mut out = String::from(
        "<table>\n<tr><th>At</th><th>Event</th><th>Project</th><th>Slot</th><th>Child</th>\
         <th>Details</th></tr>\n",
    );
    let starts = starts(state_root);
    for entry in entries {
        out.push_str(&match entry {
            Entry::Line(line) => line_row(&line, &starts),
            Entry::Raw { shown, why } => raw_row(&shown, &why),
        });
    }
    out.push_str("</table>");
    out
}

/// Every log path any event names: the only files the Dashboard serves.
pub fn named_logs(state_root: &Path) -> Vec<String> {
    let mut paths = Vec::new();
    for event in interpreted(state_root) {
        paths.extend(text(&event, "childLog").map(str::to_string));
        paths.extend(pass_logs(&event).into_iter().map(str::to_string));
    }
    paths
}

/// Whether `at`, in the writer's `YYYY-MM-DDTHH:MM:SSZ` form, is more than `days` days before
/// now. A time that does not parse, or lies in the future, is not old.
fn older_than(at: &str, days: u64) -> bool {
    let Some(then) = unix_seconds(at) else {
        return false;
    };
    let Ok(now) = SystemTime::now().duration_since(UNIX_EPOCH) else {
        return false;
    };
    let age = i128::from(now.as_secs()) - i128::from(then);
    age > i128::from(days) * 86_400
}

fn unix_seconds(at: &str) -> Option<i64> {
    let bytes = at.as_bytes();
    let shape = b"dddd-dd-ddTdd:dd:ddZ";
    if bytes.len() != shape.len()
        || !bytes.iter().zip(shape).all(|(byte, want)| {
            if *want == b'd' {
                byte.is_ascii_digit()
            } else {
                byte == want
            }
        })
    {
        return None;
    }
    let number = |from: usize, to: usize| at[from..to].parse::<i64>().ok();
    let (year, month, day) = (number(0, 4)?, number(5, 7)?, number(8, 10)?);
    let (hour, minute, second) = (number(11, 13)?, number(14, 16)?, number(17, 19)?);
    if !(1..=12).contains(&month)
        || !(1..=31).contains(&day)
        || hour > 23
        || minute > 59
        || second > 60
    {
        return None;
    }
    // Days from civil, counting March as the first month so the leap day ends the year.
    let year = if month <= 2 { year - 1 } else { year };
    let era = year.div_euclid(400);
    let year_of_era = year - era * 400;
    let day_of_year = (153 * ((month + 9) % 12) + 2) / 5 + day - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    let days = era * 146_097 + day_of_era - 719_468;
    Some(days * 86_400 + hour * 3_600 + minute * 60 + second)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn state_root_with(label: &str, days: &[(&str, &[&str])]) -> std::path::PathBuf {
        let root = std::env::temp_dir().join(format!(
            "katabatic-dashboard-events-{label}-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(root.join("events")).unwrap();
        for (day, lines) in days {
            let body: String = lines.iter().map(|line| format!("{line}\n")).collect();
            fs::write(root.join("events").join(format!("{day}.jsonl")), body).unwrap();
        }
        root
    }

    #[test]
    fn children_reads_every_child_of_every_project_from_one_pass() {
        let root = state_root_with(
            "children",
            &[
                (
                    "2026-06-01",
                    &[
                        r#"{"schema":1,"at":"2026-06-01T10:00:00Z","event":"child-started","project":"a","slot":"s1","child":1,"childLog":"/l/a1"}"#,
                        r#"{"schema":1,"at":"2026-06-01T10:00:01Z","event":"child-claimed","project":"a","child":1,"issue":5}"#,
                        r#"{"schema":1,"at":"2026-06-01T10:00:02Z","event":"box-started","project":"a","child":1,"passLog":"/p/a1"}"#,
                        r#"{"schema":1,"at":"2026-06-01T10:01:00Z","event":"child-started","project":"b","slot":"s2","child":1,"childLog":"/l/b1"}"#,
                        r#"{"schema":1,"at":"2026-06-01T10:02:00Z","event":"child-not-started","project":"a","child":2}"#,
                        r#"{"schema":1,"at":"2026-06-01T10:03:00Z","event":"child-ended","project":"b","child":1,"outcome":"merged","note":"ok","prUrl":"https://example/pr/1","passLogs":["/p/b1"]}"#,
                    ],
                ),
                (
                    "2026-06-02",
                    &[
                        r#"{"schema":1,"at":"2026-06-02T09:00:00Z","event":"child-started","project":"a","slot":"s3","child":1,"childLog":"/l/a1-again"}"#,
                        r#"{"schema":1,"at":"2026-06-02T09:00:01Z","event":"leftover-child-ended","project":"a","child":1,"childLog":"/l/a1","issue":9}"#,
                        r#"{"schema":1,"at":"2026-06-02T09:00:02Z","event":"leftover-child-asked-to-stop","project":"a","child":1,"childLog":"/l/a1-again"}"#,
                    ],
                ),
            ],
        );
        let children = children(&root);
        let _ = fs::remove_dir_all(&root);

        let seen: Vec<_> = children
            .iter()
            .map(|c| (c.project.as_str(), c.child.as_str(), c.started.as_deref()))
            .collect();
        assert_eq!(
            seen,
            [
                ("a", "1", Some("2026-06-01T10:00:00Z")),
                ("b", "1", Some("2026-06-01T10:01:00Z")),
                ("a", "1", Some("2026-06-02T09:00:00Z")),
            ]
        );

        let first = &children[0];
        assert_eq!(first.slot.as_deref(), Some("s1"));
        assert!(first.ended);
        assert_eq!(first.ended_at.as_deref(), Some("2026-06-02T09:00:01Z"));
        assert_eq!(first.outcome, None);
        assert_eq!(first.issue.as_deref(), Some("5"));
        assert_eq!(first.child_log.as_deref(), Some("/l/a1"));
        assert_eq!(first.child_log_at.as_deref(), Some("2026-06-02T09:00:01Z"));
        assert_eq!(first.pass_logs, ["/p/a1"]);

        let second = &children[1];
        assert_eq!(second.slot.as_deref(), Some("s2"));
        assert!(second.ended);
        assert_eq!(second.ended_at.as_deref(), Some("2026-06-01T10:03:00Z"));
        assert_eq!(second.outcome.as_deref(), Some("merged"));
        assert_eq!(second.pr_url.as_deref(), Some("https://example/pr/1"));
        assert_eq!(second.note.as_deref(), Some("ok"));
        assert_eq!(second.child_log_at.as_deref(), Some("2026-06-01T10:01:00Z"));
        assert_eq!(second.pass_logs, ["/p/b1"]);

        let third = &children[2];
        assert_eq!(third.slot.as_deref(), Some("s3"));
        assert!(!third.ended);
        assert_eq!(third.ended_at, None);
        assert_eq!(third.issue, None);
        assert_eq!(third.child_log.as_deref(), Some("/l/a1-again"));
        assert_eq!(third.child_log_at.as_deref(), Some("2026-06-02T09:00:02Z"));
        assert!(third.pass_logs.is_empty());
    }
}
