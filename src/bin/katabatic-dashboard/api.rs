//! The Dashboard's private JSON API under `/api/v0`, which its single-page front end reads. It
//! answers facts, never sentences: times are epoch seconds, and every answer comes from the read
//! model's typed readings, never from the Events database itself.

use std::path::Path;

use katabatic::events::kinds;
use serde::Serialize;
use serde_json::{Map, Value};

use crate::http::Response;
use crate::query::PAGE_SIZE;
use crate::read_model::{self, FeedEntry, FeedFilter, Reading, unix_seconds};

pub fn route(state_root: &Path, path: &str) -> Response {
    match path {
        "/api/v0/events" => events(state_root),
        _ => Response::json(404, &serde_json::json!({ "error": "not-found" })),
    }
}

#[derive(Serialize)]
struct Page {
    events: Vec<Entry>,
    older: bool,
}

#[derive(Serialize)]
#[serde(untagged)]
enum Entry {
    Event(Event),
    Other(Other),
}

#[derive(Serialize)]
struct Event {
    kind: String,
    id: String,
    at: i64,
}

/// A line that is not one of this build's events, told apart by `kind`.
#[derive(Serialize)]
#[serde(tag = "kind", rename_all = "kebab-case")]
enum Other {
    /// A kind this build does not know.
    Unknown(Written),
    /// A kind this build knows, whose fields do not read.
    Unreadable(Written),
    /// A schema marker other than this build's, or JSON that is not an object.
    NotBuiltFor(Raw),
    /// Not JSON; a write may have been cut short.
    NotJson(Raw),
}

#[derive(Serialize)]
struct Raw {
    id: String,
    line: String,
}

/// A line as written, with the kind it names.
#[derive(Serialize)]
struct Written {
    id: String,
    event: Option<String>,
    line: String,
}

fn events(state_root: &Path) -> Response {
    let model = match read_model::open(state_root) {
        Ok(model) => model,
        Err(_) => return Response::json(503, &Value::Null),
    };
    let page = match model.feed(FeedFilter::default(), None, PAGE_SIZE, &[]) {
        Ok(page) => page,
        Err(_) => return Response::json(503, &Value::Null),
    };
    let events = page
        .entries
        .into_iter()
        .filter_map(|FeedEntry { id, reading, .. }| match reading {
            Reading::Known { fields, .. } => {
                let kind = word(&fields, "event")?;
                match word(&fields, "at").as_deref().and_then(unix_seconds) {
                    Some(at) => Some(Entry::Event(Event { kind, id, at })),
                    // The read model keeps no text for an event it read, so this is its fields
                    // written out again, not the bytes of the line.
                    None => Some(Entry::Other(Other::Unreadable(Written {
                        id,
                        event: Some(kind),
                        line: Value::Object(fields).to_string(),
                    }))),
                }
            }
            Reading::Unknown { fields, line } => {
                let event = word(&fields, "event");
                let known = event.as_deref().is_some_and(|kind| kinds().contains(&kind));
                let written = Written { id, event, line };
                Some(Entry::Other(if known {
                    Other::Unreadable(written)
                } else {
                    Other::Unknown(written)
                }))
            }
            Reading::NotBuiltFor { line } => {
                Some(Entry::Other(Other::NotBuiltFor(Raw { id, line })))
            }
            Reading::NotJson { line } => Some(Entry::Other(Other::NotJson(Raw { id, line }))),
        })
        .collect();
    Response::json(
        200,
        &Page {
            events,
            older: page.older.is_some(),
        },
    )
}

fn word(fields: &Map<String, Value>, key: &str) -> Option<String> {
    fields.get(key)?.as_str().map(str::to_string)
}
