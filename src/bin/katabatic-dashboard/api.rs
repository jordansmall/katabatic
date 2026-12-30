//! The Dashboard's private JSON API under `/api/v0`, which its single-page front end reads. It
//! answers facts, never sentences: times are epoch seconds, and every answer comes from the read
//! model's typed readings, never from the Events database itself.

use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use katabatic::events::{Event, Open, kinds};
use katabatic::status_reader::{self, HoldCause, Unread};
use serde::Serialize;
use serde_json::{Map, Value};

use crate::events::FromQuery;
use crate::http::{Actions, Response};
use crate::pages::{status_epoch, status_projects};
use crate::query::Query;
use crate::read_model::{self, FeedEntry, FeedFilter, Reading, Unavailable, unix_seconds};

pub fn route(
    state_root: &Path,
    path: &str,
    query: &Query,
    actions: &Actions,
    now: SystemTime,
) -> Response {
    match path {
        "/api/v0/events" => events(state_root, query),
        "/api/v0/live" => live(state_root, actions, now),
        _ => Response::json(404, &serde_json::json!({ "error": "not-found" })),
    }
}

/// The Live view as one resource, so a page reads it as one thing.
#[derive(Serialize)]
struct Live {
    status: StatusFile,
    actions: bool,
    projects: Vec<LiveProject>,
}

/// What became of the status file.
#[derive(Serialize)]
#[serde(untagged)]
enum StatusFile {
    /// Epoch seconds the file says it was written, and how long before now; each `null` when the
    /// file gives no time that reads.
    Read {
        written: Option<u64>,
        age: Option<u64>,
    },
    Unreadable {
        unreadable: Why,
    },
}

/// Why there is no status to answer from.
#[derive(Serialize)]
#[serde(rename_all = "kebab-case")]
enum Why {
    Missing,
    Unreadable,
    NotJson,
}

fn live(state_root: &Path, actions: &Actions, now: SystemTime) -> Response {
    let (status, projects) = match status_reader::read_tolerant_or_why(state_root) {
        Ok(status) => {
            let written = status_epoch(&status);
            // A status written in the future (a clock set back) is as fresh as one can be.
            let age = written.zip(epoch(now)).map(|(w, n)| n.saturating_sub(w));
            let projects = status.projects.iter().map(LiveProject::from).collect();
            (StatusFile::Read { written, age }, projects)
        }
        Err(unread) => {
            let unreadable = match unread {
                Unread::Absent => Why::Missing,
                Unread::Unreadable => Why::Unreadable,
                Unread::NotJson => Why::NotJson,
            };
            (StatusFile::Unreadable { unreadable }, Vec::new())
        }
    };
    Response::json(
        200,
        &Live {
            status,
            actions: actions.token.is_some(),
            projects,
        },
    )
}
fn epoch(time: SystemTime) -> Option<u64> {
    Some(time.duration_since(UNIX_EPOCH).ok()?.as_secs())
}

#[derive(Serialize)]
struct LiveProject {
    name: String,
    /// `null` when the file says nothing that reads.
    enabled: Option<bool>,
    asleep: bool,
    held: Vec<Hold>,
    pause: Option<LivePause>,
}

impl From<&status_reader::Project> for LiveProject {
    fn from(project: &status_reader::Project) -> Self {
        LiveProject {
            name: project.name.clone(),
            enabled: project.enabled,
            asleep: project.asleep,
            held: project.held.iter().map(Hold::from).collect(),
            pause: project.pause.as_ref().map(LivePause::from),
        }
    }
}

/// Why a Project is Held, by `cause`.
#[derive(Serialize)]
#[serde(
    tag = "cause",
    rename_all = "kebab-case",
    rename_all_fields = "camelCase"
)]
enum Hold {
    Credentials {
        need: Vec<Vec<String>>,
        files: Vec<CredentialFile>,
    },
    ForeignClaim {
        issues: Vec<ClaimedIssue>,
        history: Option<String>,
        stamped_at: Option<i64>,
    },
    Box,
    Runtime {
        reason: Option<String>,
    },
    ModelAccount,
    /// A cause this build has no case for, by the word it was written with (`null` when it was
    /// written with none). What else it carried is not given: it is whatever a newer build wrote.
    Unknown {
        name: Option<String>,
    },
}

#[derive(Serialize)]
struct CredentialFile {
    path: String,
    problem: String,
    line: Option<u64>,
}

#[derive(Serialize)]
struct ClaimedIssue {
    kind: String,
    /// `null` when the tracker's id is not a number.
    issue: Option<u64>,
}

impl From<&HoldCause> for Hold {
    fn from(cause: &HoldCause) -> Self {
        match cause {
            HoldCause::Credentials { need, files } => Hold::Credentials {
                need: need.clone(),
                files: files
                    .iter()
                    .map(|file| CredentialFile {
                        path: file.path.clone(),
                        problem: file.problem.clone(),
                        line: file.line,
                    })
                    .collect(),
            },
            HoldCause::ForeignClaim {
                issues,
                history,
                stamped_at,
            } => Hold::ForeignClaim {
                issues: issues
                    .iter()
                    .map(|claimed| ClaimedIssue {
                        kind: claimed.kind.clone(),
                        issue: claimed.issue.parse().ok(),
                    })
                    .collect(),
                history: history.clone(),
                stamped_at: stamped_at.as_deref().and_then(unix_seconds),
            },
            HoldCause::Box => Hold::Box,
            HoldCause::Runtime { reason } => Hold::Runtime {
                reason: reason.clone(),
            },
            HoldCause::ModelAccount => Hold::ModelAccount,
            HoldCause::Unknown { name, .. } => Hold::Unknown { name: name.clone() },
        }
    }
}

/// A Pause, with `made` and `origin` `null` when the pause file could not be fully read.
#[derive(Serialize)]
struct LivePause {
    made: Option<i64>,
    origin: Option<LiveOrigin>,
    ends: Option<i64>,
}

#[derive(Serialize)]
struct LiveOrigin {
    via: Via,
    user: Option<String>,
}

#[derive(Serialize)]
#[serde(rename_all = "kebab-case")]
enum Via {
    Cli,
    Dashboard,
    /// Made through something this build has no case for.
    Unknown,
}

impl From<&status_reader::Pause> for LivePause {
    fn from(pause: &status_reader::Pause) -> Self {
        LivePause {
            made: pause.made.as_deref().and_then(unix_seconds),
            origin: pause.origin.as_ref().map(|origin| LiveOrigin {
                via: match origin.via.as_deref() {
                    Some("cli") => Via::Cli,
                    Some("dashboard") => Via::Dashboard,
                    _ => Via::Unknown,
                },
                user: origin.user.clone(),
            }),
            ends: unix_seconds(&pause.ends),
        }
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
