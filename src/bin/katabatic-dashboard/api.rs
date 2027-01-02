//! The Dashboard's private JSON API under `/api/v0`, which its single-page front end reads. It
//! answers facts, never sentences: times are epoch seconds, and every answer comes from the read
//! model's typed readings, never from the Events database itself.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use katabatic::events::{Event, HeldCause, HoldEndedCause, Open, kinds};
use katabatic::pauses;
use katabatic::read_model::{Child, ChildResult, SlotChildren};
use katabatic::requests;
use katabatic::status_reader::{self, HoldCause, Status, Unread};
use serde::Serialize;
use serde_json::{Map, Value};

use crate::events::{self, FromQuery};
use crate::history;
use crate::http::{Actions, Response};
use crate::logs::{self, LogState};
use crate::markup::is_plain;
use crate::pages::status_projects;
use crate::query::{MAX_FEED_DEPTH, MAX_HISTORY_DEPTH, Query};
use crate::read_model::{
    self, FeedEntry, FeedFilter, Outcome, ReadModel, Reading, Reason, RequestAnswer, Unavailable,
    unix_seconds,
};
use crate::readable;
use crate::slots;
use crate::usage;
use crate::version;

pub fn is_api_path(path: &str) -> bool {
    path == "/api/v0" || path.starts_with("/api/v0/")
}

/// Answers a method the API does not take, in the API's own shape: the build header is on
/// every API response whatever its status, and this one never reaches `route`.
pub fn method_not_allowed() -> Response {
    named_by_build(Response::json(
        405,
        &serde_json::json!({ "error": "method-not-allowed" }),
    ))
}

pub fn route(
    state_root: &Path,
    path: &str,
    query: &Query,
    actions: &Actions,
    if_none_match: Option<&str>,
    now: SystemTime,
) -> Response {
    let version = match path {
        "/api/v0/events" => Some(version::events(state_root)),
        "/api/v0/live" => Some(version::live(state_root, now, actions.token.is_some())),
        "/api/v0/projects" => Some(version::projects(state_root)),
        "/api/v0/history" => Some(version::history(state_root)),
        _ if request_id(path).is_some() => Some(version::events(state_root)),
        _ => child_id(path).map(|id| version::child(state_root, id, now)),
    };
    // Decided before the body is built, so a client that holds the version costs no more than
    // reading it.
    let held = version
        .as_ref()
        .zip(if_none_match)
        .is_some_and(|(version, held)| version.is_named_by(held));
    let mut response = if held {
        Response::not_modified()
    } else {
        match path {
            "/api/v0/events" => events(state_root, query),
            "/api/v0/live" => live(state_root, actions, now),
            "/api/v0/projects" => projects(state_root),
            "/api/v0/history" => history(state_root, query),
            // Hand-written, and served as it is: nothing is generated from it (ADR 0011, the
            // Dashboard as a single-page app over its own private API).
            "/api/v0/openapi.json" => Response::json_text(200, include_str!("openapi.json")),
            _ => match request_id(path) {
                Some(id) => request_answer(state_root, id),
                None => match child_id(path) {
                    Some(id) => child_facts(state_root, id, now),
                    None => Response::json(404, &serde_json::json!({ "error": "not-found" })),
                },
            },
        }
    };
    if let Some(version) = version
        && matches!(response.status, 200 | 304)
    {
        response.headers.push(("ETag", version.tag()));
    }
    // Stable within one build, so a client that sees it change knows a new build is serving.
    named_by_build(response)
}

pub fn named_by_build(mut response: Response) -> Response {
    response
        .headers
        .push(("X-Katabatic-Build", env!("KATABATIC_BUILD").to_string()));
    response
}

/// The Live view as one resource, so a page reads it as one thing.
#[derive(Serialize)]
struct Live {
    status: StatusFile,
    actions: bool,
    /// `null` when there is no status to read it from.
    pool: Option<LivePool>,
    children: Vec<LiveChild>,
    /// `null` while the Events database answers; else why it does not, for the parts that rest on
    /// it besides `usage`: a Holder's `id`, and a Child's `phase`, `building` and `ciWait`.
    events: Option<NotAvailable>,
    usage: LiveUsage,
    projects: Vec<LiveProject>,
    versions: LiveVersions,
}

/// The current version of each list a page reads, each as the `ETag` that list's resource gives,
/// quotes and all, so the app polls this view and asks for a list only when its version moves.
#[derive(Serialize)]
struct LiveVersions {
    /// The Events page's list, which is the same whatever its query.
    events: String,
    /// The Projects resource, which the Projects page reads.
    projects: String,
    /// The History resource, which the Ledger's History reads, the same whatever its query.
    history: String,
}

/// What became of the status file.
#[derive(Serialize)]
#[serde(untagged)]
enum StatusFile {
    /// The file was read and could be parsed; the answer is `{}`.
    Read {},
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

/// The Projects page's facts that the Live view does not carry, by Project in the status's order.
/// Each Project's lists run in step with the same Project's in the Live view, entry for entry.
#[derive(Serialize)]
struct Projects {
    /// Empty when there is no status to read it from, as the Live view's `projects` is.
    projects: Vec<ProjectMore>,
    /// Why a status file that is there could not be read, for the app to word; `null`
    /// when it was read, and when there is no file.
    unread: Option<NotRead>,
}

#[derive(Serialize)]
struct NotRead {
    /// What the page gives after "The status file cannot be read:" or "is shown raw, not interpreted.".
    why: String,
    /// The file's text when it was read but is not JSON; `null` when it could not be read at all.
    text: Option<String>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ProjectMore {
    name: String,
    /// One for each of the Project's Live `held`.
    held: Vec<HoldMore>,
    /// One for each of the Project's Live `externalBlockers`: what the launcher said when it
    /// could not read the blocker, as text for the person to read and not as a fact.
    blocker_errors: Vec<Option<String>>,
    /// Each card time below is the status file's own text where the Live view's time is `null`
    /// because it does not read as one, and `null` otherwise, so the page can show it as written.
    pause_ends: Option<String>,
    next_trial: Option<String>,
    last_sweep_ended: Option<String>,
    /// One for each kind of the Project's Live `demand`.
    demand_asked: BTreeMap<String, Option<String>>,
}

/// `at` as written, when `unix_seconds` (the Live view's reading of a time) finds no time in it.
fn unread_time(at: &str) -> Option<String> {
    unix_seconds(at).is_none().then(|| at.to_string())
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct HoldMore {
    /// What a Runtime hold gives as its reason; `null` for any other cause, or none given.
    reason: Option<String>,
    /// The `cause` an Unknown hold was written with, as it was written, which the Live view
    /// gives only when it is one bare word; `null` for any other cause, or one written with none.
    written: Option<String>,
    /// A Foreign claim's stamp, as written when the Live view's `stampedAt` is `null` for it.
    stamped_at: Option<String>,
}

pub(crate) fn projects(state_root: &Path) -> Response {
    let read = status_reader::read_tolerant_or_why(state_root);
    let projects = read
        .as_ref()
        .map(|status| {
            status
                .projects
                .iter()
                .map(|project| ProjectMore {
                    name: project.name.clone(),
                    held: project
                        .held
                        .iter()
                        .map(|cause| match cause {
                            HoldCause::Runtime { reason } => HoldMore {
                                reason: reason.clone(),
                                written: None,
                                stamped_at: None,
                            },
                            HoldCause::Unknown { name, .. } => HoldMore {
                                reason: None,
                                written: name.clone(),
                                stamped_at: None,
                            },
                            HoldCause::ForeignClaim { stamped_at, .. } => HoldMore {
                                reason: None,
                                written: None,
                                stamped_at: stamped_at.as_deref().and_then(unread_time),
                            },
                            _ => HoldMore {
                                reason: None,
                                written: None,
                                stamped_at: None,
                            },
                        })
                        .collect(),
                    blocker_errors: project
                        .external_blockers
                        .iter()
                        .map(|blocker| blocker.error.clone())
                        .collect(),
                    pause_ends: project
                        .pause
                        .as_ref()
                        .and_then(|pause| unread_time(&pause.ends)),
                    next_trial: project
                        .backing_off
                        .as_ref()
                        .and_then(|backing| backing.next_trial.as_deref())
                        .and_then(unread_time),
                    last_sweep_ended: project
                        .last_sweep
                        .as_ref()
                        .and_then(|sweep| unread_time(&sweep.ended)),
                    demand_asked: project
                        .demand
                        .iter()
                        .map(|(kind, demand)| (kind.clone(), unread_time(&demand.asked)))
                        .collect(),
                })
                .collect()
        })
        .unwrap_or_default();
    // The tolerant read has no wording, so the page's own reading is asked only when it failed.
    let unread = match read {
        Err(Unread::Unreadable | Unread::NotJson) => match status_reader::read(state_root) {
            status_reader::Reading::Unreadable(why) => Some(NotRead { why, text: None }),
            status_reader::Reading::Raw { text, why } => Some(NotRead {
                why,
                text: Some(text),
            }),
            _ => None,
        },
        _ => None,
    };
    Response::json(200, &Projects { projects, unread })
}

pub(crate) fn live(state_root: &Path, actions: &Actions, now: SystemTime) -> Response {
    let read = status_reader::read_tolerant_or_why(state_root);
    let model = read_model::open(state_root);
    let held = match (&read, &model) {
        (Ok(status), Ok(model)) => model.children_of_slots(&slots::holders(status)),
        _ => SlotChildren::default(),
    };
    let events = model
        .as_ref()
        .err()
        .or(held.unavailable.as_ref())
        .map(|why| NotAvailable {
            unavailable: Case::of(why),
        });
    let children = read
        .as_ref()
        .map(|status| {
            let busy = status.pool.slots.iter().filter(|slot| slot.state == "busy");
            busy.map(|slot| LiveChild::of(status, slot, slots::matched(&held.children, slot)))
                .collect()
        })
        .unwrap_or_default();
    let (status, pool, projects) = match &read {
        Ok(status) => {
            let projects = status
                .projects
                .iter()
                .map(|project| LiveProject::of(project, state_root, now))
                .collect();
            (
                StatusFile::Read {},
                Some(LivePool::of(status, &held.children)),
                projects,
            )
        }
        Err(unread) => {
            let unreadable = match unread {
                Unread::Absent => Why::Missing,
                Unread::Unreadable => Why::Unreadable,
                Unread::NotJson => Why::NotJson,
            };
            (StatusFile::Unreadable { unreadable }, None, Vec::new())
        }
    };
    Response::json(
        200,
        &Live {
            status,
            actions: actions.token.is_some(),
            pool,
            children,
            events,
            usage: LiveUsage::of(&model, epoch(now).and_then(|now| i64::try_from(now).ok())),
            projects,
            versions: LiveVersions {
                events: version::events(state_root).tag(),
                projects: version::projects(state_root).tag(),
                history: version::history(state_root).tag(),
            },
        },
    )
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct LivePool {
    /// `null` when the file gives no size that reads.
    size: Option<u64>,
    slots: Vec<LiveSlot>,
    starting_turn: Option<LiveStartingTurn>,
}

#[derive(Serialize)]
struct LiveSlot {
    slot: Option<u64>,
    /// The writer's word for it: `idle` or `busy`.
    state: String,
    /// Who holds it; `null` for a Slot that is not busy.
    holder: Option<SlotHolder>,
}

/// A Child that holds a Slot, by the identities it is known by.
#[derive(Serialize)]
struct SlotHolder {
    project: Option<String>,
    /// The Child's number, which restarts with each Katabatic.
    child: Option<u64>,
    /// The identity the Events database keys it by; `null` while the Events database cannot say.
    id: Option<String>,
    /// `null` until the Child has claimed one, or when the tracker's id is not a number.
    issue: Option<u64>,
    /// The Security source a security Child sweeps; `null` for every other kind, and before it has claimed.
    source: Option<String>,
    /// One an earlier Katabatic left, still holding the Slot until its process is gone.
    leftover: bool,
}

impl LivePool {
    fn of(status: &Status, found: &[(u64, Child)]) -> Self {
        LivePool {
            size: status.pool.size,
            slots: status
                .pool
                .slots
                .iter()
                .map(|slot| LiveSlot {
                    slot: slot.slot,
                    state: slot.state.clone(),
                    holder: (slot.state == "busy")
                        .then(|| SlotHolder::of(status, slot, slots::matched(found, slot))),
                })
                .collect(),
            starting_turn: status
                .pool
                .starting_turn
                .as_ref()
                .map(|turn| LiveStartingTurn {
                    child: turn.child,
                    since: turn.since.as_deref().and_then(unix_seconds),
                }),
        }
    }
}

impl SlotHolder {
    fn of(status: &Status, slot: &status_reader::Slot, matched: Option<&Child>) -> Self {
        let live = slots::live_child(status, slot);
        let leftover = match live {
            Some(_) => None,
            None => status.leftovers.iter().find(|l| Some(l.slot) == slot.slot),
        };
        SlotHolder {
            project: live
                .and_then(|c| c.project.clone())
                .or_else(|| leftover.and_then(|l| l.project.clone()))
                .or_else(|| slot.project.clone()),
            child: live
                .and_then(|c| c.child)
                .or_else(|| leftover.and_then(|l| l.child))
                .or(slot.child),
            id: matched.and_then(|child| child.id.clone()),
            issue: live
                .and_then(|c| c.issue.as_deref())
                .or_else(|| leftover.and_then(|l| l.issue.as_deref()))
                .and_then(|issue| issue.parse().ok()),
            // `issue` stays status-file-only so research and work Slots render as before; `source`
            // also falls back to the Child's claim Event, so a security Child whose status entry
            // lacks it still shows it, never "claiming".
            source: match live {
                Some(c) => c.source.clone(),
                None => leftover.and_then(|l| l.source.clone()),
            }
            .or_else(|| matched.and_then(|child| child.source.clone())),
            leftover: leftover.is_some(),
        }
    }
}

#[derive(Serialize)]
struct LiveStartingTurn {
    child: Option<u64>,
    since: Option<i64>,
}

fn epoch(time: SystemTime) -> Option<u64> {
    Some(time.duration_since(UNIX_EPOCH).ok()?.as_secs())
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct LiveProject {
    name: String,
    /// `null` when the file says nothing that reads.
    enabled: Option<bool>,
    asleep: bool,
    held: Vec<Hold>,
    pause: Option<LivePause>,
    /// `null` while no Tracker is known, as when the Project is disabled.
    tracker: Option<LiveTracker>,
    /// `null` while the writer holds no Weight for the Project, as when it is disabled.
    weight: Option<u64>,
    /// `null` when the Project has no Cap or is disabled.
    cap: Option<u64>,
    /// `null` when the file gives no count that reads.
    running: Option<u64>,
    probe_failed: bool,
    probe_interval_seconds: Option<u64>,
    sweep_failing: bool,
    /// `null` until the Project's first sweep ends.
    last_sweep: Option<LiveSweep>,
    /// `null` unless the Project is Backing off.
    backing_off: Option<LiveBackingOff>,
    /// By the kind asked about: `recover`, `research` or `work`.
    demand: BTreeMap<String, LiveDemand>,
    external_blockers: Vec<LiveBlocker>,
    held_on_route: u64,
    older_build_children: Vec<LiveOlderBuild>,
    pin: Option<String>,
    spindrift_version: Option<String>,
    /// `null` when the file gives none; empty when the Project has no window of its own.
    awake_window: Option<Vec<LiveSpan>>,
}

#[derive(Serialize)]
struct LiveTracker {
    name: String,
    scope: String,
}

#[derive(Serialize)]
struct LiveSweep {
    /// Epoch seconds; `null` when the file gives no time that reads.
    ended: Option<i64>,
    succeeded: bool,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct LiveBackingOff {
    failures: u64,
    /// Epoch seconds the Trial Child may start; `null` while it runs.
    next_trial: Option<i64>,
}

#[derive(Serialize)]
struct LiveDemand {
    /// `null` while no ask has succeeded.
    count: Option<u64>,
    /// Epoch seconds the latest ask began.
    asked: Option<i64>,
    failed: bool,
}

#[derive(Serialize)]
struct LiveBlocker {
    issue: String,
    blocker: String,
    /// The configured Project that owns the blocker, when one does.
    project: Option<String>,
    /// `open` or `unreadable`; what the launcher said of an unreadable one is in the Projects
    /// resource.
    state: String,
}

#[derive(Serialize)]
struct LiveOlderBuild {
    child: Option<u64>,
    slot: Option<u64>,
    build: String,
}

/// A span of a Project's Awake window, as the Configuration wrote it: `HH:MM` in the host's zone.
#[derive(Serialize)]
struct LiveSpan {
    start: String,
    end: String,
    /// `mon` to `sun`; `null` is every day.
    days: Option<Vec<String>>,
}

impl LiveProject {
    /// The `pause` comes from the Project's pause file, not the status: Katabatic reads pause files
    /// once per check interval, so the status's pause can trail a pause or resume by that long.
    fn of(project: &status_reader::Project, state_root: &Path, now: SystemTime) -> Self {
        let pause = Some(project.name.as_str())
            .filter(|name| version::names_one_directory(name))
            .and_then(|name| pauses::read(state_root, name))
            // Katabatic removes an expired pause on its next scan; until then it is not a pause.
            .filter(|found| found.ends() > now)
            .map(|found| LivePause::from(&found));
        LiveProject {
            name: project.name.clone(),
            enabled: project.enabled,
            asleep: project.asleep,
            held: project.held.iter().map(Hold::from).collect(),
            pause,
            tracker: project.tracker.as_ref().map(|tracker| LiveTracker {
                name: tracker.name.clone(),
                scope: tracker.scope.clone(),
            }),
            weight: project.weight,
            cap: project.cap,
            running: project.running,
            probe_failed: project.probe_failed,
            probe_interval_seconds: project.probe_interval_seconds,
            sweep_failing: project.sweep_failing,
            last_sweep: project.last_sweep.as_ref().map(|sweep| LiveSweep {
                ended: unix_seconds(&sweep.ended),
                succeeded: sweep.succeeded,
            }),
            backing_off: project.backing_off.as_ref().map(|backing| LiveBackingOff {
                failures: backing.failures,
                next_trial: backing.next_trial.as_deref().and_then(unix_seconds),
            }),
            demand: project
                .demand
                .iter()
                .map(|(kind, demand)| {
                    let live = LiveDemand {
                        count: demand.count,
                        asked: unix_seconds(&demand.asked),
                        failed: demand.failed,
                    };
                    (kind.clone(), live)
                })
                .collect(),
            external_blockers: project
                .external_blockers
                .iter()
                .map(|blocker| LiveBlocker {
                    issue: blocker.issue.clone(),
                    blocker: blocker.blocker.clone(),
                    project: blocker.project.clone(),
                    state: blocker.state.clone(),
                })
                .collect(),
            held_on_route: project.held_on_route,
            older_build_children: project
                .older_build_children
                .iter()
                .map(|child| LiveOlderBuild {
                    child: child.child,
                    slot: child.slot,
                    build: child.build.clone(),
                })
                .collect(),
            pin: project.pin.clone(),
            spindrift_version: project.spindrift_version.clone(),
            awake_window: project.awake_window.as_ref().map(|window| {
                window
                    .iter()
                    .map(|span| LiveSpan {
                        start: span.start.clone(),
                        end: span.end.clone(),
                        days: span.days.clone(),
                    })
                    .collect()
            }),
        }
    }
}

/// Why a Project is Held, by `cause`. What a failed Runtime check said is left out, as an
/// external tool's own text is not a fact: the Projects resource gives it, as text.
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
    Runtime,
    ModelAccount,
    /// A cause this build has no case for, by the word it was written with (`null` when it was
    /// written with none, or with more than a word). What else it carried is not given: it is
    /// whatever a newer build wrote.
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
            HoldCause::Runtime { .. } => Hold::Runtime,
            HoldCause::ModelAccount => Hold::ModelAccount,
            HoldCause::Unknown { name, .. } => Hold::Unknown {
                name: name.as_deref().and_then(cause_word).map(str::to_string),
            },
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
}

impl From<&pauses::Found> for LivePause {
    fn from(found: &pauses::Found) -> Self {
        let seconds = |at: SystemTime| {
            at.duration_since(UNIX_EPOCH)
                .ok()
                .and_then(|since| i64::try_from(since.as_secs()).ok())
        };
        match found {
            pauses::Found::Known(pause) => LivePause {
                made: seconds(pause.made),
                origin: Some(match &pause.origin {
                    requests::Origin::Cli { user } => LiveOrigin {
                        via: Via::Cli,
                        user: Some(user.clone()),
                    },
                    requests::Origin::Dashboard => LiveOrigin {
                        via: Via::Dashboard,
                        user: None,
                    },
                }),
                ends: seconds(pause.ends),
            },
            pauses::Found::Partial { ends } => LivePause {
                made: None,
                origin: None,
                ends: seconds(*ends),
            },
        }
    }
}

/// The answer to a pause or a resume: the Project and the pause it has now, if any.
pub fn paused(project: &str, found: Option<&pauses::Found>) -> Response {
    named_by_build(Response::json(
        200,
        &serde_json::json!({
            "project": project,
            "pause": found.map(LivePause::from),
        }),
    ))
}

/// A page of the feed, with the selection the Events page would have applied to the query.
#[derive(Serialize)]
struct Page<'a> {
    events: Vec<Entry>,
    filter: Applied<'a>,
    size: usize,
    before: Option<&'a str>,
    /// The `through` event the query named, as the id's shape allows it; whether it names a row
    /// is for `older` and `capped` to say.
    through: Option<&'a str>,
    /// The id to ask `before` with for the next older page; present when older rows remain past the
    /// page, capped or not.
    older: Option<String>,
    /// The Projects the page knew and those of every row read, kept or not, so the app can offer
    /// a filter for each.
    projects: BTreeSet<String>,
    /// Whether any row was read, kept or not; false only for a feed with nothing in it.
    #[serde(rename = "readAny")]
    read_any: bool,
    /// Whether reading stopped at `cap` rows with more still to read at or above `through`.
    capped: bool,
    /// The most rows one answer holds, whatever `size` and `through` ask.
    cap: usize,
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
    /// `null` for a line the read model read as an event: it keeps no text for one, and its
    /// fields written out again would carry what `typed` leaves out.
    line: Option<String>,
}

/// The Projects resource and the `ETag` it is served under, the version taken first as in
/// `events_with_etag`.
pub(crate) fn projects_with_etag(state_root: &Path) -> (String, Vec<u8>) {
    let etag = version::projects(state_root).tag();
    (etag, projects(state_root).body)
}

/// What a Child's page carries of its resource.
pub(crate) enum InlineChild {
    /// No started Child has the id: the address has no page.
    Unknown,
    /// The Child could not be read: the page is the app's, which asks and says so.
    Unread,
    /// The resource as `route` answers it, and the `ETag` it gives.
    Found(String, Vec<u8>),
}

/// The Child `id` as `route` answers it, for a page that carries it.
pub(crate) fn child_with_etag(state_root: &Path, id: &str, now: SystemTime) -> InlineChild {
    // The version first, for the reason `events_with_etag` gives.
    let etag = version::child(state_root, id, now).tag();
    let answer = child_facts(state_root, id, now);
    match answer.status {
        200 => InlineChild::Found(etag, answer.body),
        404 => InlineChild::Unknown,
        _ => InlineChild::Unread,
    }
}

/// The History page as `route` answers it and the `ETag` it gives, for the Ledger's page, as
/// `events_with_etag` does for Events.
pub(crate) fn history_with_etag(state_root: &Path, query: &Query) -> Option<(String, Vec<u8>)> {
    // The version first, for the reason `events_with_etag` gives.
    let etag = version::history(state_root).tag();
    let answer = history(state_root, query);
    (answer.status == 200).then_some((etag, answer.body))
}

/// The Events list as `route` answers it and the `ETag` it gives, for a page that carries the
/// list it asks for; `None` unless the answer is a 200, which is the only one that has an `ETag`.
pub(crate) fn events_with_etag(state_root: &Path, query: &Query) -> Option<(String, Vec<u8>)> {
    // The version first, as `route` does: a write in between makes the list newer than its tag,
    // so the app asks again rather than holds a list its tag names too late.
    let etag = version::events(state_root).tag();
    let answer = events(state_root, query);
    (answer.status == 200).then_some((etag, answer.body))
}

fn events(state_root: &Path, query: &Query) -> Response {
    let model = match read_model::open(state_root) {
        Ok(model) => model,
        Err(why) => return unavailable(&why),
    };
    let size = query.page_size();
    // The strict read the Events page makes, so a project filter selects what the page selects.
    let projects = status_projects(state_root);
    let page = match model.feed(
        FeedFilter::from_query(query),
        query.before(),
        query.through(),
        size,
        &projects,
    ) {
        Ok(page) => page,
        Err(why) => return unavailable(&why),
    };
    let events = page
        .entries
        .into_iter()
        .map(|FeedEntry { id, reading, .. }| entry(id, reading))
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
            through: query.through(),
            older: page.older,
            projects: page.projects,
            read_any: page.read_any,
            capped: page.capped,
            cap: MAX_FEED_DEPTH,
        },
    )
}

/// One stored line as the API gives it: an event it reads, or the line told apart by `kind`.
fn entry(id: String, reading: Reading) -> Entry {
    match reading {
        Reading::Known { event, fields } => {
            let kind = word(&fields, "event");
            let at = word(&fields, "at").as_deref().and_then(unix_seconds);
            match (kind, at.zip(typed(&event))) {
                (Some(kind), Some((at, typed))) => Entry::Event(Known {
                    kind,
                    id,
                    at,
                    fields: typed,
                }),
                (event, _) => Entry::Other(Other::Unreadable(Written {
                    id,
                    event,
                    line: None,
                })),
            }
        }
        Reading::Unknown { fields, line } => {
            let event = word(&fields, "event");
            let known = event.as_deref().is_some_and(|kind| kinds().contains(&kind));
            let written = Written {
                id,
                event,
                line: Some(line),
            };
            Entry::Other(if known {
                Other::Unreadable(written)
            } else {
                Other::Unknown(written)
            })
        }
        Reading::NotBuiltFor { line } => Entry::Other(Other::NotBuiltFor(Raw { id, line })),
        Reading::NotJson { line } => Entry::Other(Other::NotJson(Raw { id, line })),
    }
}

/// The id in `/api/v0/requests/<id>`: one non-empty segment.
fn request_id(path: &str) -> Option<&str> {
    path.strip_prefix("/api/v0/requests/")
        .filter(|id| !id.is_empty() && !id.contains('/'))
}

/// How Katabatic has answered a Request.
#[derive(Serialize)]
#[serde(tag = "answer", rename_all = "kebab-case")]
enum Answer {
    Pending,
    Accepted {
        at: Option<i64>,
        kind: Option<requests::Kind>,
        target: Option<String>,
    },
    Refused {
        at: Option<i64>,
        kind: Option<requests::Kind>,
        target: Option<String>,
        #[serde(flatten)]
        reason: Refused,
    },
}

/// Why a Request was refused, in the word the Events feed gives a `request-refused`'s `reason`. A
/// reason this build has no word for is `unknown`, with what was written only when that is a plain
/// word, so a newer build's wording or markup is never carried.
#[derive(Serialize)]
#[serde(untagged)]
enum Refused {
    Known {
        reason: requests::Refusal,
    },
    Unknown {
        reason: &'static str,
        written: Option<String>,
    },
}

fn request_answer(state_root: &Path, id: &str) -> Response {
    let model = match read_model::open(state_root) {
        Ok(model) => model,
        Err(why) => return unavailable(&why),
    };
    let answer = match model.request_answer(id) {
        Ok(RequestAnswer::Pending) => Answer::Pending,
        Ok(RequestAnswer::Answered {
            at,
            kind,
            target,
            outcome,
        }) => {
            let at = unix_seconds(&at);
            match outcome {
                Outcome::Accepted => Answer::Accepted { at, kind, target },
                Outcome::Refused(reason) => Answer::Refused {
                    at,
                    kind,
                    target,
                    reason: match reason {
                        Reason::Known(reason) => Refused::Known { reason },
                        Reason::Unknown(written) => Refused::Unknown {
                            reason: "unknown",
                            written: written.as_deref().and_then(cause_word).map(str::to_string),
                        },
                    },
                },
            }
        }
        Err(why) => return unavailable(&why),
    };
    Response::json(200, &answer)
}

/// The id in `/api/v0/children/<id>`: one plain segment, as the Child page's `/child/<id>` has.
fn child_id(path: &str) -> Option<&str> {
    path.strip_prefix("/api/v0/children/")
        .filter(|id| is_plain(id))
}

/// One Child's facts: what its page shows, and where its logs are. The Live view's Child has no
/// outcome or logs, which only an ended or logging Child has.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ChildFacts {
    id: String,
    project: String,
    number: u64,
    kind: Option<Word>,
    /// `null` when none, or when it is not a number.
    issue: Option<u64>,
    /// The Security source a security Child swept; `null` for every other kind.
    source: Option<String>,
    slot: Option<u64>,
    note: Option<String>,
    why: Option<String>,
    /// Epoch seconds; `null` when no start reads.
    started: Option<i64>,
    /// Epoch seconds; `null` while it runs, and when no end reads.
    ended: Option<i64>,
    /// `null` while it runs.
    result: Option<Ended>,
    /// The number of its pull request; `null` when it has none, or its URL gives none.
    pr: Option<u64>,
    /// `null` unless it is waiting on CI.
    ci_wait: Option<LiveCiWait>,
    /// `null` while the status file names no Tracker for its Project, or does not read.
    tracker: Option<LiveTracker>,
    /// Its own image build events, oldest first, as the Events resource gives them.
    image_builds: Vec<Entry>,
    logs: ChildLogs,
}

/// A word the Events database records that a newer build may write another of: the case this build
/// has, or what was written when that is as plain as a cause's word.
#[derive(Serialize)]
#[serde(tag = "case", rename_all = "kebab-case")]
enum Word {
    Known { word: String },
    Unknown { written: Option<String> },
}

impl<T: Serialize> From<&Open<T>> for Word {
    fn from(open: &Open<T>) -> Self {
        match open {
            Open::Known(_) => Word::Known { word: open.text() },
            Open::Unknown(written) => Word::Unknown {
                written: written.as_str().and_then(cause_word).map(str::to_string),
            },
        }
    }
}

/// How an ended Child went, with the words today's page gives it as its outcome: the verdict of
/// a research Child, else the outcome, else the reason; none of the three is `none recorded`.
#[derive(Serialize)]
struct Ended {
    went: Went,
    verdict: Option<String>,
    outcome: Option<Word>,
    reason: Option<Word>,
}

impl Ended {
    fn of(child: &Child) -> Self {
        Ended {
            went: match child.result() {
                ChildResult::Succeeded => Went::Succeeded,
                ChildResult::FoundNothing => Went::FoundNothing,
                ChildResult::Failed => Went::Failed,
            },
            verdict: history::verdict(child).map(str::to_string),
            outcome: child.outcome.as_ref().map(Word::from),
            reason: child.reason.as_ref().map(Word::from),
        }
    }
}

#[derive(Serialize)]
#[serde(rename_all = "kebab-case")]
enum Went {
    Succeeded,
    FoundNothing,
    Failed,
}

#[derive(Serialize)]
struct ChildLogs {
    /// `null` when the Child has none.
    child: Option<ChildLog>,
    /// In pass order.
    passes: Vec<ChildLog>,
}

#[derive(Serialize)]
struct ChildLog {
    /// The Dashboard path the log is served at, which only the server encodes.
    address: String,
    state: LogWas,
    /// Whether it reads as rows, which only a present Pass log can.
    readable: bool,
}

#[derive(Serialize)]
#[serde(rename_all = "kebab-case")]
enum LogWas {
    Present,
    Pruned,
    Missing,
}

impl ChildLog {
    fn of(
        path: &str,
        removable_at: Option<&str>,
        removal_days: Option<u64>,
        now: SystemTime,
        pass: bool,
    ) -> Self {
        let (state, present) = match logs::log_state(path, removable_at, removal_days, now) {
            LogState::Present => (LogWas::Present, true),
            LogState::Pruned => (LogWas::Pruned, false),
            LogState::Missing => (LogWas::Missing, false),
        };
        // The Child log is never read as rows: it is not stream-json.
        let readable = pass
            && present
            && logs::tail(path, logs::READABLE_WINDOW, true)
                .is_some_and(|text| readable::read(&text).is_some());
        ChildLog {
            address: logs::url(path),
            state,
            readable,
        }
    }
}

fn child_facts(state_root: &Path, id: &str, now: SystemTime) -> Response {
    let model = match read_model::open(state_root) {
        Ok(model) => model,
        Err(why) => return unavailable(&why),
    };
    let child = match model.child(id) {
        Ok(Some(child)) => child,
        Ok(None) => return Response::json(404, &serde_json::json!({ "error": "not-found" })),
        Err(why) => return unavailable(&why),
    };
    let image_builds = match model.image_builds(id) {
        Ok(builds) => builds
            .into_iter()
            .map(|event| entry(event.id, event.reading))
            .collect(),
        Err(why) => return unavailable(&why),
    };
    let removal_days = logs::removal_days(state_root);
    let result = child.ended.then(|| Ended::of(&child));
    let facts = ChildFacts {
        id: id.to_string(),
        project: child.project.clone(),
        number: child.number,
        kind: child.kind.as_ref().map(Word::from),
        issue: child.issue.as_deref().and_then(|issue| issue.parse().ok()),
        source: child.source.clone(),
        slot: child.slot.as_deref().and_then(|slot| slot.parse().ok()),
        note: child.note.clone(),
        why: child.why.clone(),
        started: child.started.as_deref().and_then(unix_seconds),
        ended: child.ended_at.as_deref().and_then(unix_seconds),
        result,
        pr: child.pr_url.as_deref().and_then(page_number),
        ci_wait: child.ci_wait.as_ref().map(|wait| LiveCiWait {
            pr: page_number(&wait.pr_url),
            run: wait.run_url.as_deref().and_then(page_number),
        }),
        tracker: trackers_of(state_root).remove(&child.project),
        image_builds,
        logs: ChildLogs {
            child: child.child_log.as_deref().map(|path| {
                ChildLog::of(
                    path,
                    child.child_log_at.as_deref(),
                    removal_days,
                    now,
                    false,
                )
            }),
            passes: child
                .pass_logs
                .iter()
                .map(|path| ChildLog::of(path, None, removal_days, now, true))
                .collect(),
        },
    };
    Response::json(200, &facts)
}

/// History as one resource: the Ledger's History section, as facts. The rows run newest first,
/// each Child under its own finish and each of the Project's own events among them by when it
/// happened, as the section lists them.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct HistoryPage<'a> {
    rows: Vec<HistoryRow>,
    filter: HistoryApplied<'a>,
    /// The Projects of every finished Child, sorted, before the filter narrowed them: the choices
    /// a filter offers.
    projects: Vec<String>,
    /// The Tracker of each Project the status file names one for, by Project, which a row's issue
    /// is a page of. Empty when there is no status to read it from.
    trackers: BTreeMap<String, LiveTracker>,
    size: usize,
    /// The `through` Child the query named, as the page's shape allows it; whether it names a row
    /// is for `older` and `capped` to say.
    through: Option<&'a str>,
    /// The id to ask `before` with for the next older page; present exactly when the section
    /// offers Older.
    older: Option<String>,
    /// Whether the page follows a `before` cursor that was accepted.
    paged: bool,
    /// Whether reading stopped at `cap` Children with more still to read at or above `through`.
    capped: bool,
    /// The most Children one answer holds, whatever `size` and `through` ask.
    cap: usize,
}

/// The filter as applied, as the section would have applied it to the query.
#[derive(Serialize)]
struct HistoryApplied<'a> {
    project: Option<&'a str>,
    failed: bool,
}

#[derive(Serialize)]
#[serde(tag = "row", rename_all = "kebab-case")]
enum HistoryRow {
    Child(Box<HistoryChild>),
    /// One of a Project's own Requests or pauses, which only a page narrowed to one Project, and
    /// not to failures only, has.
    Event {
        /// Epoch seconds; `null` when no time reads.
        at: Option<i64>,
        event: Entry,
    },
}

/// One finished Child's row, with every fact the row's wording rests on.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct HistoryChild {
    /// `null` for a Child the Events database keys by no identity.
    id: Option<String>,
    project: String,
    number: u64,
    kind: Option<Word>,
    /// As written; the Child resource gives only one that is a number.
    issue: Option<String>,
    /// The Security source a security Child swept; `null` for every other kind.
    source: Option<String>,
    /// The note its end recorded, as written.
    note: Option<String>,
    /// Epoch seconds; `null` when no start reads.
    started: Option<i64>,
    /// Epoch seconds; `null` when no end reads.
    ended: Option<i64>,
    /// Seconds from start to end; `null` when either is missing or the end is before the start.
    duration: Option<u64>,
    result: Ended,
    /// The reason its end settled on, as written, which names what became of its pull request.
    settle_reason: Option<String>,
    /// A late `pr-merged` for its Project and issue came after it ended.
    merged_later: bool,
    /// The number of its pull request; `null` when it has none, or its URL gives none.
    pr: Option<u64>,
}

fn history(state_root: &Path, query: &Query) -> Response {
    let model = match read_model::open(state_root) {
        Ok(model) => model,
        Err(why) => return unavailable(&why),
    };
    let filter = history::Filter::from_query(query);
    let size = query.page_size();
    let page = match model.history(
        filter.history_filter(),
        None,
        query.before(),
        query.through(),
        size,
    ) {
        Ok(page) => page,
        Err(why) => return unavailable(&why),
    };
    let mut children = page.children.into_iter().peekable();
    let mut events = page.events.into_iter().peekable();
    let mut rows = Vec::new();
    // The order the section lists them in: an event goes before a Child that finished earlier.
    loop {
        let event_first = match (children.peek(), events.peek()) {
            (None, None) => break,
            (None, Some(_)) => true,
            (Some(_), None) => false,
            (Some(child), Some(event)) => child.ended_at.as_deref() < Some(event.at.as_str()),
        };
        if !event_first {
            rows.extend(children.next().map(|child| {
                HistoryRow::Child(Box::new(HistoryChild {
                    id: child.id.clone(),
                    project: child.project.clone(),
                    number: child.number,
                    kind: child.kind.as_ref().map(Word::from),
                    issue: child.issue.clone(),
                    source: child.source.clone(),
                    note: child.note.clone(),
                    started: child.started.as_deref().and_then(unix_seconds),
                    ended: child.ended_at.as_deref().and_then(unix_seconds),
                    duration: history::duration(&child),
                    result: Ended::of(&child),
                    settle_reason: child.settle_reason.clone(),
                    merged_later: child.merged_later,
                    pr: child.pr_url.as_deref().and_then(page_number),
                }))
            }));
        } else if let Some(event) = events.next() {
            // A line that is not an interpreted event has no row, as in the section.
            if events::shown_fields(&event.reading).is_some() {
                rows.push(HistoryRow::Event {
                    at: unix_seconds(&event.at),
                    event: entry(event.id, event.reading),
                });
            }
        }
    }
    let trackers = trackers_of(state_root);
    Response::json(
        200,
        &HistoryPage {
            rows,
            filter: HistoryApplied {
                project: filter.project,
                failed: filter.failed,
            },
            projects: page.projects,
            trackers,
            size,
            through: query.through(),
            older: page.older,
            paged: page.paged,
            capped: page.capped,
            cap: MAX_HISTORY_DEPTH,
        },
    )
}

/// The Tracker of each Project the status file names one for; empty when it does not read.
fn trackers_of(state_root: &Path) -> BTreeMap<String, LiveTracker> {
    status_reader::read_tolerant_or_why(state_root)
        .map(|status| {
            status
                .projects
                .iter()
                .filter_map(|project| {
                    let tracker = project.tracker.as_ref()?;
                    Some((
                        project.name.clone(),
                        LiveTracker {
                            name: tracker.name.clone(),
                            scope: tracker.scope.clone(),
                        },
                    ))
                })
                .collect()
        })
        .unwrap_or_default()
}

fn word(fields: &Map<String, Value>, key: &str) -> Option<String> {
    fields.get(key)?.as_str().map(str::to_string)
}

/// A cause this build has no case for, when it is written as a cause's word is; anything else a
/// newer build put there may be wording, markup or a URL.
fn cause_word(written: &str) -> Option<&str> {
    let bare = |c: char| c.is_ascii_alphanumeric() || c == '-' || c == '_';
    (!written.is_empty() && written.chars().all(bare)).then_some(written)
}

/// The fields an event writes as RFC 3339 text, which the API gives as epoch seconds.
const TIMES: [&str; 5] = ["startedAt", "reset", "stampedAt", "made", "ends"];

/// The first and last time an `events-lost` covers; `pool-resized` also has a `from` and a `to`,
/// which are sizes.
const LOST_TIMES: [&str; 2] = ["from", "to"];

/// An event's own fields under the names the library writes them with, less the `event` tag
/// that `kind` replaces. `None` when they cannot be given as facts.
fn typed(event: &Event) -> Option<Map<String, Value>> {
    if let Event::Held {
        project,
        cause: Open::Unknown(written),
    }
    | Event::HoldEnded {
        project,
        cause: Open::Unknown(written),
    } = event
    {
        // As the Live view does: the word the cause was written with, and nothing else of it.
        let name = written
            .get("cause")
            .and_then(Value::as_str)
            .and_then(cause_word);
        return Some(Map::from_iter([
            ("project".into(), project.as_str().into()),
            ("cause".into(), "unknown".into()),
            ("name".into(), name.into()),
        ]));
    }
    if written_by_a_newer_build(event) {
        return None;
    }
    let Value::Object(mut fields) = serde_json::to_value(event).ok()? else {
        return None;
    };
    fields.remove("event");
    for key in prose(event) {
        fields.remove(*key);
    }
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
        let claimed = claimed.as_object_mut()?;
        // The launcher's text, on a blocker that is `unreadable`; a claimed issue has no `error`.
        claimed.remove("error");
        numbered(claimed)?;
    }
    Some(fields)
}

/// The fields of `event` that carry an external tool's or the OS's own text, which the API leaves
/// out as it does the database's (see `Case`): the typed fact beside each (`why: launch-failed`,
/// `cause: exited`, `cause: runtime`) stays. A `reason` is prose only for a Runtime hold; for a
/// Child's end or a refused Request it is one of the program's own words.
fn prose(event: &Event) -> &'static [&'static str] {
    match event {
        Event::ChildNotStarted { .. } => &["error"],
        Event::ChildEnded { .. } => &["why", "settleReason"],
        Event::ReportLineUndecodable { .. } => &["line"],
        Event::ProbeFailed { .. } => &["class", "message"],
        Event::ReplacementFailed { .. } => &["why"],
        Event::Held {
            cause: Open::Known(HeldCause::Runtime { .. }),
            ..
        }
        | Event::HoldEnded {
            cause: Open::Known(HoldEndedCause::Runtime { .. }),
            ..
        } => &["reason"],
        _ => &[],
    }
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

impl Case {
    fn of(why: &Unavailable) -> Self {
        match why {
            Unavailable::Missing => Case::Missing,
            Unavailable::Unopenable(_) => Case::Unopenable,
            Unavailable::Unreadable(_) => Case::Unreadable,
            Unavailable::NoViews => Case::NoViews,
        }
    }
}

/// What a part of an answer that rests on the Events database is when the database cannot be read.
#[derive(Serialize)]
struct NotAvailable {
    unavailable: Case,
}

fn unavailable(why: &Unavailable) -> Response {
    Response::json(
        503,
        &NotAvailable {
            unavailable: Case::of(why),
        },
    )
}

/// The Last 24 hours: how many of each Project's Children were running, per half hour.
#[derive(Serialize)]
#[serde(untagged)]
enum LiveUsage {
    Counted(Usage),
    Unavailable(NotAvailable),
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Usage {
    bucket_seconds: i64,
    /// Oldest first; the last is the half hour that holds now.
    buckets: Vec<UsageBucket>,
    /// Over the buckets that have data; `null` when none does.
    summary: Option<UsageSummary>,
}

#[derive(Serialize)]
struct UsageBucket {
    /// Epoch seconds the half hour begins.
    start: i64,
    /// `null` when the Events database does not reach back over the whole half hour, which is not
    /// the same as nothing running.
    segments: Option<Vec<UsageSegment>>,
}

#[derive(Serialize)]
struct UsageSegment {
    project: String,
    /// The average number of the Project's Children running over the half hour.
    value: f64,
}

/// The busiest half hour, by its index in `buckets` (the most recent when several tie), and the
/// Slots in use then and on average.
#[derive(Serialize)]
struct UsageSummary {
    busiest: usize,
    total: f64,
    mean: f64,
}

impl LiveUsage {
    fn of(model: &Result<ReadModel, Unavailable>, now: Option<i64>) -> Self {
        let now = now.unwrap_or_default();
        let spans = match model {
            Ok(model) => model.spans(usage::window_start(now)),
            Err(why) => Err(why.clone()),
        };
        match spans {
            Ok(spans) => {
                let built = usage::build(now, &spans.children, spans.oldest);
                LiveUsage::Counted(Usage {
                    bucket_seconds: usage::BUCKET_SECS,
                    buckets: built
                        .buckets
                        .into_iter()
                        .map(|bucket| UsageBucket {
                            start: bucket.start,
                            segments: bucket.segments.map(|segments| {
                                segments
                                    .into_iter()
                                    .map(|segment| UsageSegment {
                                        project: segment.project,
                                        value: segment.value,
                                    })
                                    .collect()
                            }),
                        })
                        .collect(),
                    summary: built.summary.map(|summary| UsageSummary {
                        busiest: summary.busiest,
                        total: summary.total,
                        mean: summary.mean,
                    }),
                })
            }
            Err(why) => LiveUsage::Unavailable(NotAvailable {
                unavailable: Case::of(&why),
            }),
        }
    }
}

/// A Child running in a Slot, with the facts the Ledger's card shows of it.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct LiveChild {
    slot: Option<u64>,
    #[serde(flatten)]
    holder: SlotHolder,
    /// `null` for a leftover the Events database cannot name the kind of.
    kind: Option<String>,
    /// Epoch seconds; `null` when no start reads.
    started_at: Option<i64>,
    /// The pass it is on, by the word the Events database records; `null` before it has a Box.
    phase: Option<String>,
    /// Building its Box image, which takes the pass's place until it ends.
    building: bool,
    /// `null` unless it is waiting on CI.
    ci_wait: Option<LiveCiWait>,
    /// `null` unless it is waiting out a limit of its Model account.
    waiting: Option<LiveWaiting>,
    /// The last three lines of its Child log, from at most its last 4 KiB, as the Ledger's card
    /// peeks at them; `null` when it has no log that reads or the log is blank. A line is text an
    /// external tool wrote, so it is shown as text and never read as a fact.
    peek: Option<String>,
}

/// The pull request and CI run it waits for, by their numbers; each `null` when its URL gives none.
#[derive(Serialize)]
struct LiveCiWait {
    pr: Option<u64>,
    run: Option<u64>,
}

#[derive(Serialize)]
struct LiveWaiting {
    /// Epoch seconds the limit resets; `null` when it reported none, or none that reads.
    reset: Option<i64>,
}

impl LiveChild {
    fn of(status: &Status, slot: &status_reader::Slot, matched: Option<&Child>) -> Self {
        let live = slots::live_child(status, slot);
        let kind = match (live, matched.and_then(|child| child.kind.as_ref())) {
            (Some(live), _) => Some(live.kind.clone()),
            (None, Some(Open::Known(kind))) => Some(kind.name().to_string()),
            _ => None,
        };
        let started = matched
            .and_then(|child| child.started.as_deref())
            .or_else(|| live?.started.as_deref());
        LiveChild {
            slot: slot.slot,
            holder: SlotHolder::of(status, slot, matched),
            kind,
            started_at: started.and_then(unix_seconds),
            phase: matched.and_then(|child| child.phase.clone()),
            building: matched.is_some_and(|child| child.building),
            ci_wait: matched
                .and_then(|child| child.ci_wait.as_ref())
                .map(|wait| LiveCiWait {
                    pr: page_number(&wait.pr_url),
                    run: wait.run_url.as_deref().and_then(page_number),
                }),
            waiting: live
                .and_then(|child| child.waiting.as_ref())
                .map(|waiting| LiveWaiting {
                    reset: waiting.reset.as_deref().and_then(unix_seconds),
                }),
            peek: matched
                .and_then(|child| child.child_log.as_deref())
                .and_then(slots::peek),
        }
    }
}
