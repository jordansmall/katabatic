//! The Dashboard's own reading of the Events files. It names only the fields it shows and
//! ignores the rest, so a writer that adds a field or an event kind does not break it.

use std::fs;
use std::path::Path;

use serde_json::Value;

use crate::pages::escape;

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

fn event_row(fields: &serde_json::Map<String, Value>) -> String {
    let cell = |key: &str| escape(&fields.get(key).map(plain).unwrap_or_default());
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
        cell("child"),
        details.join("<br>")
    )
}

fn line_row(line: &str) -> String {
    match serde_json::from_str::<Value>(line) {
        Ok(Value::Object(fields))
            if fields.get("schema").and_then(Value::as_u64) == Some(SCHEMA) =>
        {
            event_row(&fields)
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
    for entry in entries {
        out.push_str(&match entry {
            Entry::Line(line) => line_row(&line),
            Entry::Raw { shown, why } => raw_row(&shown, &why),
        });
    }
    out.push_str("</table>");
    out
}
