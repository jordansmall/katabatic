//! The Dashboard's private JSON API under `/api/v0`, which its single-page front end reads. It
//! answers facts, never sentences: times are epoch seconds, and every answer comes from the read
//! model's typed readings, never from the Events database itself.

use std::path::Path;

use katabatic::events::{Event, Open, kinds};
use serde::Serialize;
use serde_json::{Map, Value};

use crate::events::FromQuery;
use crate::http::Response;
use crate::pages::status_projects;
use crate::query::Query;
use crate::read_model::{self, FeedEntry, FeedFilter, Reading, Unavailable, unix_seconds};

pub fn route(state_root: &Path, path: &str, query: &Query) -> Response {
    match path {
        "/api/v0/events" => events(state_root, query),
        _ => Response::json(404, &serde_json::json!({ "error": "not-found" })),
    }
}

/// A page of the feed, with the selection the Events page would have applied to the query.
#[derive(Serialize)]
struct Page<'a> {
    events: Vec<Entry>,
    filter: Applied<'a>,
    size: usize,
    before: Option<&'a str>,
    /// The id to ask `before` with for the next older page; present exactly when the Events page
    /// offers Older.
    older: Option<String>,
}

/// The filter as applied: a project or kind nothing names is left out, as the page leaves it out.
#[derive(Serialize)]
struct Applied<'a> {
    project: Option<&'a str>,
    kind: Option<&'a str>,
    routine: bool,
}

#[derive(Serialize)]
#[serde(untagged)]
enum Entry {
    Event(Known),
    Other(Other),
}

#[derive(Serialize)]
struct Known {
    kind: String,
    id: String,
    at: i64,
    /// The event's own fields, as `typed` makes them.
    #[serde(flatten)]
    fields: Map<String, Value>,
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

fn events(state_root: &Path, query: &Query) -> Response {
    let model = match read_model::open(state_root) {
        Ok(model) => model,
        Err(why) => return unavailable(&why),
    };
    let size = query.page_size();
    let projects = status_projects(state_root);
    let page = match model.feed(
        FeedFilter::from_query(query),
        query.before(),
        size,
        &projects,
    ) {
        Ok(page) => page,
        Err(why) => return unavailable(&why),
    };
    let events = page
        .entries
        .into_iter()
        .filter_map(|FeedEntry { id, reading, .. }| match reading {
            Reading::Known { event, fields } => {
                let kind = word(&fields, "event")?;
                let at = word(&fields, "at").as_deref().and_then(unix_seconds);
                match at.zip(typed(&event)) {
                    Some((at, typed)) => Some(Entry::Event(Known {
                        kind,
                        id,
                        at,
                        fields: typed,
                    })),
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
            filter: Applied {
                project: page.filter.project,
                kind: page.filter.kind,
                routine: page.filter.routine,
            },
            size,
            before: page.before,
            older: page.older,
        },
    )
}

fn word(fields: &Map<String, Value>, key: &str) -> Option<String> {
    fields.get(key)?.as_str().map(str::to_string)
}

/// The fields an event writes as RFC 3339 text, which the API gives as epoch seconds.
const TIMES: [&str; 5] = ["startedAt", "reset", "stampedAt", "made", "ends"];

/// The first and last time an `events-lost` covers; `pool-resized` also has a `from` and a `to`,
/// which are sizes.
const LOST_TIMES: [&str; 2] = ["from", "to"];

/// An event's own fields under the names the library writes them with, less the `event` tag
/// that `kind` replaces. `None` when they cannot be given as facts.
fn typed(event: &Event) -> Option<Map<String, Value>> {
    if written_by_a_newer_build(event) {
        return None;
    }
    let Value::Object(mut fields) = serde_json::to_value(event).ok()? else {
        return None;
    };
    fields.remove("event");
    // `kind` tags the union, so an event's own kind goes by another name.
    let own = match event {
        Event::RequestAccepted { .. } | Event::RequestRefused { .. } => "requestKind",
        _ => "childKind",
    };
    if let Some(own_kind) = fields.remove("kind") {
        fields.insert(own.into(), own_kind);
    }
    let lost = matches!(event, Event::EventsLost { .. }).then_some(LOST_TIMES);
    for key in TIMES.into_iter().chain(lost.into_iter().flatten()) {
        if let Some(text) = fields.get_mut(key) {
            *text = unix_seconds(text.as_str()?)?.into();
        }
    }
    numbered(&mut fields)?;
    for (url, number) in [("prUrl", "pr"), ("runUrl", "run")] {
        if let Some(text) = fields.remove(url) {
            fields.insert(number.into(), page_number(text.as_str()?)?.into());
        }
    }
    for claimed in fields
        .get_mut("issues")
        .and_then(Value::as_array_mut)
        .into_iter()
        .flatten()
    {
        numbered(claimed.as_object_mut()?)?;
    }
    Some(fields)
}

/// `issue` as the number it reads as; `None` when it is not one.
fn numbered(fields: &mut Map<String, Value>) -> Option<()> {
    if let Some(issue) = fields.get_mut("issue") {
        *issue = issue.as_str()?.parse::<u64>().ok()?.into();
    }
    Some(())
}

/// The number a forge's pull request or CI run URL ends in, as in `https://forge/o/r/pull/41`;
/// forges differ in the rest of the path, so only the last segment is read.
fn page_number(url: &str) -> Option<u64> {
    let (_, path) = url.split_once("://")?;
    let path = path.split(['?', '#']).next()?.trim_end_matches('/');
    path.rsplit_once('/')?.1.parse().ok()
}

/// Whether a cause, kind, origin or reason is one this build has no case for: it would arrive as
/// whatever JSON the newer build wrote, which no field of this API may carry unchecked.
fn written_by_a_newer_build(event: &Event) -> bool {
    match event {
        Event::Held { cause, .. } => newer(cause),
        Event::HoldEnded { cause, .. } => newer(cause),
        Event::RequestAccepted { kind, origin, .. } => newer(kind) || newer(origin),
        Event::RequestRefused {
            kind,
            origin,
            reason,
            ..
        } => {
            kind.as_ref().is_some_and(newer) || origin.as_ref().is_some_and(newer) || newer(reason)
        }
        Event::Paused { origin, .. } => origin.as_ref().is_some_and(newer),
        _ => false,
    }
}

fn newer<T>(open: &Open<T>) -> bool {
    matches!(open, Open::Unknown(_))
}

/// Which of the read model's cases there is no page for. The reason the library gives for an
/// unopenable or unreadable database is the database's own text, not a fact, so it is left out.
#[derive(Serialize)]
#[serde(rename_all = "kebab-case")]
enum Case {
    Missing,
    Unopenable,
    Unreadable,
    NoViews,
}

fn unavailable(why: &Unavailable) -> Response {
    let case = match why {
        Unavailable::Missing => Case::Missing,
        Unavailable::Unopenable(_) => Case::Unopenable,
        Unavailable::Unreadable(_) => Case::Unreadable,
        Unavailable::NoViews => Case::NoViews,
    };
    Response::json(503, &serde_json::json!({ "unavailable": case }))
}
