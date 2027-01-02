//! The reading of the status file. The Dashboard reads it strictly through `read`: a file that
//! carries another marker or lacks a field it needs is shown raw, with why. The status command's
//! human form and Apply's wait read it through `tolerant` and `read_tolerant`, which take any
//! marker and read each field they show on its own. Both name only the fields they show and
//! ignore the rest, so a writer that adds a field does not break them; neither uses the
//! writer's types (only the file's name), so the file stays the only contract between them.

use std::collections::BTreeMap;
use std::fs;
use std::io::ErrorKind;
use std::path::Path;

use serde::Deserialize;
use serde_json::Value;

/// The status file marker this reader was built for, kept apart from the writer's so a bump
/// there cannot pass as understood here.
const SCHEMA: u64 = 1;

/// Also what an absent marker earns: a file with none is not one this Dashboard understands.
const NOT_BUILT_FOR: &str = "It carries a marker this Dashboard was not built for.";

pub enum Reading {
    /// Katabatic may never have run against this State root.
    Absent,
    Unreadable(String),
    /// The file as written, with why it is not interpreted.
    Raw {
        text: String,
        why: String,
    },
    Decoded(Box<Status>),
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Status {
    /// RFC 3339 time the file was written; kept as text so an unreadable one can still be shown.
    #[serde(default)]
    pub at: Option<String>,
    #[serde(default)]
    pub katabatic: Katabatic,
    pub pool: Pool,
    #[serde(default)]
    pub children: Vec<Child>,
    #[serde(default)]
    pub leftovers: Vec<Leftover>,
    #[serde(default)]
    pub projects: Vec<Project>,
}

#[derive(Debug, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct Katabatic {
    #[serde(default, deserialize_with = "lenient")]
    pub spindrift_version: Option<String>,
    #[serde(default, deserialize_with = "lenient")]
    pub configuration_revision: Option<String>,
    /// The build the program runs from.
    #[serde(default, deserialize_with = "lenient")]
    pub build: Option<String>,
    #[serde(default, deserialize_with = "lenient")]
    pub applied: Option<Applied>,
    /// `None` unless the program waits to replace itself or could not.
    #[serde(default, deserialize_with = "lenient")]
    pub replacement: Option<Replacement>,
    /// `None` when log removal is disabled.
    #[serde(default)]
    pub log_removal: Option<LogRemoval>,
}

impl Katabatic {
    /// How many days a log is kept, or `None` when the status file names no removal.
    pub fn removal_days(&self) -> Option<u64> {
        self.log_removal.as_ref().map(|removal| removal.days)
    }
}

#[derive(Debug, Deserialize)]
pub struct LogRemoval {
    pub days: u64,
}

/// What the Applied-build link named when the writer last read it.
#[derive(Debug, Deserialize)]
pub struct Applied {
    #[serde(default, deserialize_with = "lenient")]
    pub build: Option<String>,
    /// RFC 3339, as the status file wrote it.
    #[serde(default, deserialize_with = "lenient")]
    pub at: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct Replacement {
    /// The writer's state name (`waiting`, `waiting-for-turn`, `failed`), kept as text so a
    /// state added later still shows.
    #[serde(default, deserialize_with = "lenient")]
    pub state: String,
    /// Only a failed replacement says why.
    #[serde(default, deserialize_with = "lenient")]
    pub why: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Pool {
    /// Always `Some` once decoded: required, as it was before the commands read it.
    #[serde(deserialize_with = "present")]
    pub size: Option<u64>,
    #[serde(default)]
    pub slots: Vec<Slot>,
    /// `None` unless a Child is starting its first turn.
    #[serde(default, deserialize_with = "lenient")]
    pub starting_turn: Option<StartingTurn>,
}

#[derive(Debug, Deserialize)]
pub struct StartingTurn {
    #[serde(default, deserialize_with = "lenient")]
    pub child: Option<u64>,
    /// RFC 3339, as the status file wrote it.
    #[serde(default, deserialize_with = "lenient")]
    pub since: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct Slot {
    /// Always `Some` once decoded: required, as it was before the commands read it.
    #[serde(deserialize_with = "present")]
    pub slot: Option<u64>,
    #[serde(default)]
    pub state: String,
    #[serde(default)]
    pub project: Option<String>,
    #[serde(default, deserialize_with = "lenient")]
    pub child: Option<u64>,
}

/// A Child left by a dead Katabatic; it holds its Slot until its process is gone.
#[derive(Debug, Deserialize)]
pub struct Leftover {
    pub slot: u64,
    #[serde(default)]
    pub child: Option<u64>,
    #[serde(default)]
    pub project: Option<String>,
    #[serde(default)]
    pub issue: Option<String>,
    /// The Security source a `security` leftover was sweeping, in place of an issue.
    #[serde(default)]
    pub source: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct Child {
    /// Child ids restart, so a Slot is matched to its Child by this, not by id.
    #[serde(default)]
    pub slot: Option<u64>,
    #[serde(default)]
    pub child: Option<u64>,
    #[serde(default)]
    pub project: Option<String>,
    /// RFC 3339 time the Child started, as the status file wrote it.
    #[serde(default)]
    pub started: Option<String>,
    #[serde(default)]
    pub kind: String,
    #[serde(default)]
    pub issue: Option<String>,
    /// The Security source a `security` Child sweeps, in place of an issue.
    #[serde(default)]
    pub source: Option<String>,
    #[serde(default)]
    pub waiting: Option<Waiting>,
}

/// Present while the Child waits out a usage limit.
#[derive(Debug, Deserialize)]
pub struct Waiting {
    /// `None` when the limit reported no reset.
    #[serde(default)]
    pub reset: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Project {
    pub name: String,
    #[serde(default)]
    pub enabled: Option<bool>,
    #[serde(default)]
    pub asleep: bool,
    /// A cause this reader does not know reads as `HoldCause::Unknown`, not an error.
    #[serde(default)]
    pub held: Vec<HoldCause>,
    #[serde(default)]
    pub probe_failed: bool,
    #[serde(default)]
    pub probe_interval_seconds: Option<u64>,
    #[serde(default)]
    pub sweep_failing: bool,
    #[serde(default)]
    pub last_sweep: Option<LastSweep>,
    #[serde(default)]
    pub backing_off: Option<BackingOff>,
    /// `None` unless the Project is Paused.
    #[serde(default)]
    pub pause: Option<Pause>,
    #[serde(default, deserialize_with = "present")]
    pub running: Option<u64>,
    #[serde(default)]
    pub older_build_children: Vec<OlderBuildChild>,
    #[serde(default)]
    pub demand: BTreeMap<String, Demand>,
    /// Absent when the writer has no Security source to show for the Project.
    #[serde(default)]
    pub security_sources: Vec<SecuritySource>,
    #[serde(default)]
    pub external_blockers: Vec<ExternalBlocker>,
    #[serde(default)]
    pub held_on_route: u64,
    #[serde(default)]
    pub pin: Option<String>,
    #[serde(default)]
    pub spindrift_version: Option<String>,
    /// `None` while the writer holds no Weight for the Project, as when it is disabled.
    #[serde(default)]
    pub weight: Option<u64>,
    /// `None` when the Project has no Cap or is disabled.
    #[serde(default)]
    pub cap: Option<u64>,
    /// `None` when the Project is disabled, so no Tracker is known.
    #[serde(default)]
    pub tracker: Option<Tracker>,
    /// `None` when the Project is disabled, or the file predates the field; empty when the
    /// Project has no window of its own.
    #[serde(default)]
    pub awake_window: Option<Vec<Span>>,
}

/// Why a Project is Held, read from the status file by its own wire names. A cause this reader
/// does not know, or an entry that does not fit one, is `Unknown` rather than an error, so one
/// odd entry never turns the whole file into a raw view.
#[derive(Debug, PartialEq)]
pub enum HoldCause {
    Credentials {
        need: Vec<Vec<String>>,
        files: Vec<CredentialFile>,
    },
    ForeignClaim {
        issues: Vec<ClaimedIssue>,
        history: Option<String>,
        stamped_at: Option<String>,
    },
    Box,
    Runtime {
        reason: Option<String>,
    },
    ModelAccount,
    /// A cause added later, or an entry that fits none: `name` is the `cause` when it is a string,
    /// and `fields` every other key of the entry, so a reader can still show what it carried.
    Unknown {
        name: Option<String>,
        fields: serde_json::Map<String, Value>,
    },
}

#[derive(Debug, PartialEq, Default)]
pub struct CredentialFile {
    pub path: String,
    pub problem: String,
    pub line: Option<u64>,
}

#[derive(Debug, PartialEq, Default)]
pub struct ClaimedIssue {
    pub kind: String,
    pub issue: String,
}

impl<'de> Deserialize<'de> for HoldCause {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let value = serde_json::Value::deserialize(deserializer)?;
        let text = |key: &str| value.get(key).and_then(Value::as_str).map(str::to_string);
        let items = |key: &str| {
            value
                .get(key)
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
        };
        let name = text("cause");
        Ok(match name.as_deref() {
            Some("credentials") => HoldCause::Credentials {
                need: items("need")
                    .map(|alternative| {
                        alternative
                            .as_array()
                            .into_iter()
                            .flatten()
                            .filter_map(|item| item.as_str().map(str::to_string))
                            .collect()
                    })
                    .collect(),
                files: items("files")
                    .map(|file| CredentialFile {
                        path: string_in(file, "path"),
                        problem: string_in(file, "problem"),
                        line: file.get("line").and_then(Value::as_u64),
                    })
                    .collect(),
            },
            Some("foreign-claim") => HoldCause::ForeignClaim {
                issues: items("issues")
                    .map(|claimed| ClaimedIssue {
                        kind: string_in(claimed, "kind"),
                        issue: string_in(claimed, "issue"),
                    })
                    .collect(),
                history: text("history"),
                stamped_at: text("stampedAt"),
            },
            Some("box") => HoldCause::Box,
            Some("runtime") => HoldCause::Runtime {
                reason: text("reason"),
            },
            Some("model-account") => HoldCause::ModelAccount,
            _ => HoldCause::Unknown {
                fields: value
                    .as_object()
                    .into_iter()
                    .flatten()
                    .filter(|(key, _)| key.as_str() != "cause")
                    .map(|(key, field)| (key.clone(), field.clone()))
                    .collect(),
                name,
            },
        })
    }
}

/// The string at `key`, or empty: a field that is missing or the wrong type is shown blank.
fn string_in(value: &Value, key: &str) -> String {
    value
        .get(key)
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string()
}

/// One span of a Project's Awake window, as the Configuration flake wrote it.
#[derive(Debug, Deserialize)]
pub struct Span {
    #[serde(default)]
    pub start: String,
    #[serde(default)]
    pub end: String,
    /// Lowercase three-letter weekdays; `None` is every day.
    #[serde(default)]
    pub days: Option<Vec<String>>,
}

/// Where a Project's issues live; `scope` is as the Tracker names it (`owner/repo` on GitHub).
#[derive(Debug, Deserialize)]
pub struct Tracker {
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub scope: String,
}

#[derive(Debug, Deserialize)]
pub struct LastSweep {
    #[serde(default)]
    pub ended: String,
    #[serde(default)]
    pub succeeded: bool,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BackingOff {
    #[serde(default)]
    pub failures: u64,
    #[serde(default)]
    pub next_trial: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct Pause {
    /// Absent, with `origin`, for a pause file the writer could not fully read.
    #[serde(default, deserialize_with = "lenient")]
    pub made: Option<String>,
    #[serde(default, deserialize_with = "lenient")]
    pub origin: Option<Origin>,
    #[serde(default)]
    pub ends: String,
}

/// Who made a Pause and through what.
#[derive(Debug)]
pub struct Origin {
    pub user: Option<String>,
    pub via: Option<String>,
}

/// Only an object is an origin; a field of it that is not text reads as absent.
impl<'de> Deserialize<'de> for Origin {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let value = Value::deserialize(deserializer)?;
        if !value.is_object() {
            return Err(serde::de::Error::custom("an origin is an object"));
        }
        let text = |key: &str| value.get(key).and_then(Value::as_str).map(str::to_string);
        Ok(Origin {
            user: text("user"),
            via: text("via"),
        })
    }
}

/// A field the Dashboard never read: one of the wrong type reads as absent rather than turning
/// the whole file into a raw view.
fn lenient<'de, D: serde::Deserializer<'de>, T: Deserialize<'de> + Default>(
    deserializer: D,
) -> Result<T, D::Error> {
    let value = Value::deserialize(deserializer)?;
    Ok(T::deserialize(value).unwrap_or_default())
}

/// A field that must be there and of the right type, as the Dashboard has always required, but
/// that the commands read as optional.
fn present<'de, D: serde::Deserializer<'de>, T: Deserialize<'de>>(
    deserializer: D,
) -> Result<Option<T>, D::Error> {
    T::deserialize(deserializer).map(Some)
}

#[derive(Debug, Deserialize)]
pub struct OlderBuildChild {
    /// Always `Some` once decoded: required, as it was before the commands read it.
    #[serde(deserialize_with = "present")]
    pub child: Option<u64>,
    #[serde(default, deserialize_with = "lenient")]
    pub slot: Option<u64>,
    #[serde(default)]
    pub build: String,
}

/// One Security source's state, read by the writer's wire names. A state this reader does not
/// know, or one missing what it needs, is `Unknown` rather than an error; an entry that is not an
/// object is an error, as for the other lists.
#[derive(Debug, PartialEq)]
pub struct SecuritySource {
    pub name: String,
    pub state: SecuritySourceState,
}

#[derive(Debug, PartialEq)]
pub enum SecuritySourceState {
    Due,
    /// `until` is RFC 3339.
    NotDue {
        until: String,
    },
    NotDueUntilTipMove,
    Unreadable {
        reason: Option<String>,
    },
    NotKnown,
    /// `state` is the wire word when it is a string.
    Unknown {
        state: Option<String>,
    },
}

impl<'de> Deserialize<'de> for SecuritySource {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let value = Value::deserialize(deserializer)?;
        if !value.is_object() {
            return Err(serde::de::Error::custom("a Security source is an object"));
        }
        let state = text(&value, "state");
        let state = match (state.as_deref(), text(&value, "until")) {
            (Some("due"), _) => SecuritySourceState::Due,
            (Some("not-due"), Some(until)) => SecuritySourceState::NotDue { until },
            (Some("not-due-until-tip-move"), _) => SecuritySourceState::NotDueUntilTipMove,
            (Some("unreadable"), _) => SecuritySourceState::Unreadable {
                reason: text(&value, "reason"),
            },
            (Some("not-known"), _) => SecuritySourceState::NotKnown,
            _ => SecuritySourceState::Unknown { state },
        };
        Ok(SecuritySource {
            name: string_in(&value, "name"),
            state,
        })
    }
}

#[derive(Debug, Deserialize)]
pub struct Demand {
    #[serde(default)]
    pub count: Option<u64>,
    #[serde(default)]
    pub asked: String,
    #[serde(default)]
    pub failed: bool,
}

#[derive(Debug, Deserialize)]
pub struct ExternalBlocker {
    #[serde(default)]
    pub issue: String,
    #[serde(default)]
    pub blocker: String,
    #[serde(default)]
    pub project: Option<String>,
    #[serde(default)]
    pub state: String,
    #[serde(default)]
    pub error: Option<String>,
}

/// The text of the status file, or the reading that stands in for a file that cannot be read.
fn file_text(state_root: &Path) -> Result<String, Reading> {
    match fs::read_to_string(state_root.join(crate::status::FILE)) {
        Ok(text) => Ok(text),
        Err(error) if error.kind() == ErrorKind::NotFound => Err(Reading::Absent),
        Err(error) => Err(Reading::Unreadable(error.to_string())),
    }
}

pub fn read(state_root: &Path) -> Reading {
    let text = match file_text(state_root) {
        Ok(text) => text,
        Err(reading) => return reading,
    };
    let document: Value = match serde_json::from_str(&text) {
        Ok(document) => document,
        Err(error) => {
            return Reading::Raw {
                why: format!("It is not valid JSON ({error})."),
                text,
            };
        }
    };
    match decode(document) {
        Ok(status) => Reading::Decoded(Box::new(status)),
        Err(why) => Reading::Raw { text, why },
    }
}

/// The status file read as far as it goes, for the commands that report what a file says rather
/// than judge it: `None` when it is absent, unreadable or not JSON, else what `tolerant` makes of
/// it.
pub fn read_tolerant(state_root: &Path) -> Option<Status> {
    read_tolerant_or_why(state_root).ok()
}

/// Why `read_tolerant_or_why` has no status, as the fact and not the operating system's or the
/// parser's wording.
#[derive(Debug, PartialEq, Eq, Clone, Copy)]
pub enum Unread {
    Absent,
    Unreadable,
    NotJson,
}

/// `read_tolerant` that keeps the reason there is no status.
pub fn read_tolerant_or_why(state_root: &Path) -> Result<Status, Unread> {
    let text = file_text(state_root).map_err(|reading| match reading {
        Reading::Absent => Unread::Absent,
        _ => Unread::Unreadable,
    })?;
    let document = serde_json::from_str(&text).map_err(|_| Unread::NotJson)?;
    Ok(tolerant(&document))
}

/// Reads a status document field by field, never refusing it: another marker reads, and a field
/// that is missing or of the wrong type is absent (`None`, false, empty) while the rest still
/// reads. A Project with no text `name` is named `?`, as the status command has always shown it.
/// A Leftover with no integer `slot` is left out, and a Slot or Child entry that is not an
/// object reads as one with every field absent.
pub fn tolerant(document: &Value) -> Status {
    let katabatic = document.get("katabatic").unwrap_or(&Value::Null);
    let pool = document.get("pool").unwrap_or(&Value::Null);
    Status {
        at: text(document, "at"),
        katabatic: Katabatic {
            spindrift_version: text(katabatic, "spindriftVersion"),
            configuration_revision: text(katabatic, "configurationRevision"),
            build: text(katabatic, "build"),
            applied: object(katabatic, "applied").map(|applied| Applied {
                build: text(applied, "build"),
                at: text(applied, "at"),
            }),
            replacement: object(katabatic, "replacement").map(|replacement| Replacement {
                state: text(replacement, "state").unwrap_or_default(),
                why: text(replacement, "why"),
            }),
            log_removal: nested(katabatic, "logRemoval"),
        },
        pool: Pool {
            size: number(pool, "size"),
            slots: list(pool, "slots")
                .iter()
                .map(|slot| Slot {
                    slot: number(slot, "slot"),
                    state: text(slot, "state").unwrap_or_default(),
                    project: text(slot, "project"),
                    child: number(slot, "child"),
                })
                .collect(),
            starting_turn: pool
                .get("startingTurn")
                .filter(|turn| !turn.is_null())
                .map(|turn| StartingTurn {
                    child: number(turn, "child"),
                    since: text(turn, "since"),
                }),
        },
        children: list(document, "children")
            .iter()
            .map(|child| Child {
                source: text(child, "source"),
                slot: number(child, "slot"),
                child: number(child, "child"),
                project: text(child, "project"),
                started: text(child, "started"),
                kind: text(child, "kind").unwrap_or_default(),
                issue: text(child, "issue"),
                waiting: object(child, "waiting").map(|waiting| Waiting {
                    reset: text(waiting, "reset"),
                }),
            })
            .collect(),
        leftovers: list(document, "leftovers")
            .iter()
            .filter_map(|leftover| {
                Some(Leftover {
                    slot: number(leftover, "slot")?,
                    child: number(leftover, "child"),
                    project: text(leftover, "project"),
                    issue: text(leftover, "issue"),
                    source: text(leftover, "source"),
                })
            })
            .collect(),
        projects: list(document, "projects").iter().map(project).collect(),
    }
}

fn project(project: &Value) -> Project {
    Project {
        name: text(project, "name").unwrap_or_else(|| "?".to_string()),
        enabled: project.get("enabled").and_then(Value::as_bool),
        asleep: flag(project, "asleep"),
        held: list(project, "held")
            .iter()
            .filter_map(|entry| HoldCause::deserialize(entry).ok())
            .collect(),
        probe_failed: flag(project, "probeFailed"),
        probe_interval_seconds: number(project, "probeIntervalSeconds"),
        sweep_failing: flag(project, "sweepFailing"),
        last_sweep: nested(project, "lastSweep"),
        backing_off: nested(project, "backingOff"),
        pause: object(project, "pause").map(|pause| Pause {
            made: text(pause, "made"),
            origin: object(pause, "origin").map(|origin| Origin {
                user: text(origin, "user"),
                via: text(origin, "via"),
            }),
            ends: text(pause, "ends").unwrap_or_default(),
        }),
        running: number(project, "running"),
        older_build_children: list(project, "olderBuildChildren")
            .iter()
            .map(|entry| OlderBuildChild {
                child: number(entry, "child"),
                slot: number(entry, "slot"),
                build: text(entry, "build").unwrap_or_default(),
            })
            .collect(),
        // The human form names every kind that has an entry, so a count that is not a number
        // still leaves the kind in.
        demand: project
            .get("demand")
            .and_then(Value::as_object)
            .into_iter()
            .flatten()
            .map(|(kind, ask)| {
                let demand = Demand {
                    count: number(ask, "count"),
                    asked: text(ask, "asked").unwrap_or_default(),
                    failed: flag(ask, "failed"),
                };
                (kind.clone(), demand)
            })
            .collect(),
        security_sources: list(project, "securitySources")
            .iter()
            .filter_map(|entry| SecuritySource::deserialize(entry).ok())
            .collect(),
        external_blockers: list(project, "externalBlockers")
            .iter()
            .filter_map(|blocker| ExternalBlocker::deserialize(blocker).ok())
            .collect(),
        held_on_route: number(project, "heldOnRoute").unwrap_or_default(),
        pin: text(project, "pin"),
        spindrift_version: text(project, "spindriftVersion"),
        weight: number(project, "weight"),
        cap: number(project, "cap"),
        tracker: nested(project, "tracker"),
        awake_window: nested(project, "awakeWindow"),
    }
}

fn text(value: &Value, key: &str) -> Option<String> {
    value.get(key).and_then(Value::as_str).map(str::to_string)
}

fn number(value: &Value, key: &str) -> Option<u64> {
    value.get(key).and_then(Value::as_u64)
}

fn flag(value: &Value, key: &str) -> bool {
    value.get(key).and_then(Value::as_bool) == Some(true)
}

fn list<'a>(value: &'a Value, key: &str) -> &'a [Value] {
    value
        .get(key)
        .and_then(Value::as_array)
        .map_or(&[], Vec::as_slice)
}

fn object<'a>(value: &'a Value, key: &str) -> Option<&'a Value> {
    value.get(key).filter(|section| section.is_object())
}

/// A field only the Dashboard shows, read whole: one that does not fit reads as absent.
fn nested<T: serde::de::DeserializeOwned>(value: &Value, key: &str) -> Option<T> {
    value.get(key).and_then(|field| T::deserialize(field).ok())
}

/// Reads an already parsed status document, or says why it is not one this reader understands.
fn decode(document: Value) -> Result<Status, String> {
    if document.get("schema").and_then(Value::as_u64) != Some(SCHEMA) {
        return Err(NOT_BUILT_FOR.into());
    }
    serde_json::from_value(document)
        .map_err(|error| format!("It does not have the shape this Dashboard reads ({error})."))
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    /// Writes `text` as the status file of a fresh State root and reads it back through `read`.
    fn read_text(label: &str, text: &str) -> Reading {
        let root = std::env::temp_dir().join(format!(
            "katabatic-status-reader-{label}-{}",
            std::process::id()
        ));
        fs::create_dir_all(&root).unwrap();
        fs::write(root.join(crate::status::FILE), text).unwrap();
        let reading = read(&root);
        fs::remove_dir_all(&root).unwrap();
        reading
    }

    fn decoded(label: &str, text: &str) -> Status {
        match read_text(label, text) {
            Reading::Decoded(status) => *status,
            _ => panic!("expected a decoded status file"),
        }
    }

    fn raw(label: &str, text: &str) -> (String, String) {
        match read_text(label, text) {
            Reading::Raw { text, why } => (text, why),
            _ => panic!("expected the file to be shown raw"),
        }
    }

    #[test]
    fn a_projects_weight_and_cap_decode_and_default_to_absent() {
        let both: Project = serde_json::from_str(r#"{"name":"a","weight":2,"cap":3}"#).unwrap();
        assert_eq!((both.weight, both.cap), (Some(2), Some(3)));
        let neither: Project = serde_json::from_str(r#"{"name":"a"}"#).unwrap();
        assert_eq!((neither.weight, neither.cap), (None, None));
    }

    #[test]
    fn a_projects_tracker_decodes_and_defaults_to_absent() {
        let github: Project = serde_json::from_str(
            r#"{"name":"a","tracker":{"name":"github","scope":"owner/repo"}}"#,
        )
        .unwrap();
        let tracker = github.tracker.unwrap();
        assert_eq!(
            (tracker.name.as_str(), tracker.scope.as_str()),
            ("github", "owner/repo")
        );
        let disabled: Project = serde_json::from_str(r#"{"name":"a","tracker":null}"#).unwrap();
        assert!(disabled.tracker.is_none());
        let missing: Project = serde_json::from_str(r#"{"name":"a"}"#).unwrap();
        assert!(missing.tracker.is_none());
    }

    const FIXTURE: &str = include_str!("../tests/fixtures/status/status.json");

    /// The fixture is what the writer's pin in tests/surfaces.rs regenerates, so a field the
    /// writer renames or drops falls to a default here and fails one of these values.
    #[test]
    fn the_writers_fixture_reads_completely() {
        let status = decoded("fixture", FIXTURE);
        assert_eq!(status.at.as_deref(), Some("2026-01-02T03:04:05Z"));
        assert_eq!(status.katabatic.removal_days(), Some(14));

        assert_eq!(status.pool.size, Some(3));
        let slots: Vec<_> = status
            .pool
            .slots
            .iter()
            .map(|slot| {
                (
                    slot.slot.unwrap(),
                    slot.state.as_str(),
                    slot.project.as_deref(),
                )
            })
            .collect();
        assert_eq!(
            slots,
            [
                (0, "busy", Some("demo")),
                (1, "busy", Some("demo")),
                (2, "busy", Some("demo"))
            ]
        );

        assert_eq!(status.children.len(), 2);
        let first = &status.children[0];
        assert_eq!(
            (first.slot, first.child, first.project.as_deref()),
            (Some(0), Some(7), Some("demo"))
        );
        assert_eq!(first.started.as_deref(), Some("2026-01-02T03:04:03Z"));
        assert_eq!(
            (first.kind.as_str(), first.issue.as_deref()),
            ("work", None)
        );
        assert_eq!(first.waiting.as_ref().unwrap().reset, None);
        let second = &status.children[1];
        assert_eq!(
            (second.slot, second.child, second.project.as_deref()),
            (Some(1), Some(8), Some("demo"))
        );
        assert_eq!(second.started.as_deref(), Some("2026-01-02T03:00:00Z"));
        assert_eq!(
            (second.kind.as_str(), second.issue.as_deref()),
            ("work", Some("42"))
        );
        assert_eq!(
            second.waiting.as_ref().unwrap().reset.as_deref(),
            Some("2026-01-02T04:00:00Z")
        );

        assert_eq!(status.leftovers.len(), 1);
        let leftover = &status.leftovers[0];
        assert_eq!(
            (
                leftover.slot,
                leftover.child,
                leftover.project.as_deref(),
                leftover.issue.as_deref()
            ),
            (2, Some(3), Some("demo"), Some("17"))
        );

        let names: Vec<_> = status.projects.iter().map(|p| p.name.as_str()).collect();
        assert_eq!(names, ["demo", "locked", "limited", "quiet"]);
        let [demo, locked, limited, quiet] = &status.projects[..] else {
            panic!("four Projects")
        };

        assert_eq!(demo.enabled, Some(true));
        let tracker = demo.tracker.as_ref().unwrap();
        assert_eq!(
            (tracker.name.as_str(), tracker.scope.as_str()),
            ("github", "example/demo")
        );
        assert!(demo.asleep);
        let window = demo.awake_window.as_ref().unwrap();
        assert_eq!(window.len(), 2);
        assert_eq!(
            (window[0].start.as_str(), window[0].end.as_str()),
            ("09:00", "17:30")
        );
        assert_eq!(
            window[0].days.as_deref(),
            Some(&["mon".to_string(), "tue".to_string(), "fri".to_string()][..])
        );
        assert_eq!(
            (window[1].start.as_str(), window[1].end.as_str()),
            ("22:00", "06:00")
        );
        assert_eq!(window[1].days, None);
        assert_eq!((demo.weight, demo.cap), (Some(2), Some(3)));
        assert!(demo.held.is_empty());
        assert!(!demo.probe_failed);
        assert_eq!(demo.probe_interval_seconds, Some(8));
        assert!(!demo.sweep_failing);
        let sweep = demo.last_sweep.as_ref().unwrap();
        assert_eq!(sweep.ended, "2026-01-02T03:03:30Z");
        assert!(sweep.succeeded);
        let backing_off = demo.backing_off.as_ref().unwrap();
        assert_eq!(backing_off.failures, 3);
        assert_eq!(
            backing_off.next_trial.as_deref(),
            Some("2026-01-02T03:04:35Z")
        );
        assert!(demo.pause.is_none());
        assert_eq!(demo.running, Some(3));
        assert_eq!(demo.older_build_children.len(), 1);
        assert_eq!(demo.older_build_children[0].child, Some(3));
        assert_eq!(
            demo.older_build_children[0].build,
            "/nix/store/cccccccccccccccccccccccccccccccc-katabatic-1.4.1"
        );
        let demand: Vec<_> = demo
            .demand
            .iter()
            .map(|(kind, d)| (kind.as_str(), d.count, d.asked.as_str(), d.failed))
            .collect();
        assert_eq!(
            demand,
            [
                ("recover", Some(0), "2026-01-02T03:04:00Z", false),
                ("research", Some(2), "2026-01-02T03:04:00Z", false),
                ("work", Some(5), "2026-01-02T03:04:00Z", false)
            ]
        );
        let blockers: Vec<_> = demo
            .external_blockers
            .iter()
            .map(|b| {
                (
                    b.issue.as_str(),
                    b.blocker.as_str(),
                    b.project.as_deref(),
                    b.state.as_str(),
                    b.error.as_deref(),
                )
            })
            .collect();
        assert_eq!(
            blockers,
            [
                ("152", "example/other#5", Some("other"), "open", None),
                ("153", "#9", None, "open", None),
                (
                    "154",
                    "example/gone#2",
                    None,
                    "unreadable",
                    Some("could not read the issue")
                ),
            ]
        );
        assert_eq!(demo.held_on_route, 3);
        assert_eq!(
            demo.pin.as_deref(),
            Some("0123456789abcdef0123456789abcdef01234567")
        );
        assert_eq!(demo.spindrift_version.as_deref(), Some("1.4.2"));

        assert_eq!(
            locked.held,
            [HoldCause::Credentials {
                need: vec![
                    vec!["ANTHROPIC_API_KEY".to_string()],
                    vec!["CLAUDE_CODE_OAUTH_TOKEN".to_string()]
                ],
                files: vec![CredentialFile {
                    path: "/etc/katabatic/locked.env".into(),
                    problem: "absent".into(),
                    line: None
                }]
            }]
        );
        assert!(locked.probe_failed);
        assert_eq!(locked.probe_interval_seconds, Some(60));
        assert!(locked.sweep_failing);
        assert!(!locked.last_sweep.as_ref().unwrap().succeeded);
        assert_eq!(locked.weight, Some(1));
        assert_eq!(locked.cap, None);
        assert_eq!(locked.awake_window.as_ref().unwrap().len(), 1);
        assert!(locked.demand["work"].failed);
        assert_eq!(locked.demand["work"].count, None);

        assert_eq!(limited.held, [HoldCause::ModelAccount]);
        assert_eq!(limited.pause.as_ref().unwrap().ends, "2026-01-02T05:00:00Z");
        assert_eq!(limited.awake_window.as_ref().unwrap().len(), 0);
        assert!(limited.demand.is_empty());

        assert_eq!(quiet.enabled, Some(false));
        assert!(quiet.tracker.is_none());
        assert!(quiet.awake_window.is_none());
        assert_eq!((quiet.weight, quiet.cap), (None, None));
        assert_eq!(quiet.probe_interval_seconds, None);
        assert_eq!(
            (quiet.pin.as_deref(), quiet.spindrift_version.as_deref()),
            (None, None)
        );
    }

    #[test]
    fn optional_fields_default_and_unknown_fields_are_ignored() {
        let status = decoded(
            "defaults",
            r#"{"schema":1,"pool":{"size":2,"future":true},"later":{"x":1},
                "projects":[{"name":"a","novel":[1]}]}"#,
        );
        assert_eq!(status.at, None);
        assert_eq!(status.katabatic.removal_days(), None);
        assert!(status.pool.slots.is_empty());
        assert!(status.children.is_empty() && status.leftovers.is_empty());
        let project = &status.projects[0];
        assert_eq!(project.enabled, None);
        assert!(!project.asleep && !project.probe_failed && !project.sweep_failing);
        assert!(project.held.is_empty() && project.demand.is_empty());
        assert_eq!(project.running, None);
        assert!(project.awake_window.is_none() && project.tracker.is_none());
    }

    #[test]
    fn another_marker_or_none_shows_the_file_raw() {
        for (label, text) in [
            ("marker-two", r#"{"schema":2,"pool":{"size":1}}"#),
            ("no-marker", r#"{"pool":{"size":1}}"#),
        ] {
            let (shown, why) = raw(label, text);
            assert_eq!(shown, text);
            assert_eq!(why, "It carries a marker this Dashboard was not built for.");
        }
    }

    #[test]
    fn the_fixtures_katabatic_reads_its_build_and_replacement() {
        let katabatic = decoded("fixture-katabatic", FIXTURE).katabatic;
        assert_eq!(katabatic.spindrift_version.as_deref(), Some("1.4.2"));
        assert_eq!(
            katabatic.configuration_revision.as_deref(),
            Some("fedcba9876543210fedcba9876543210fedcba98")
        );
        assert_eq!(
            katabatic.build.as_deref(),
            Some("/nix/store/aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa-katabatic-1.4.2")
        );
        let applied = katabatic.applied.unwrap();
        assert_eq!(
            applied.build.as_deref(),
            Some("/nix/store/bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb-katabatic-1.4.3")
        );
        assert_eq!(applied.at.as_deref(), Some("2026-01-02T03:03:30Z"));
        let replacement = katabatic.replacement.unwrap();
        assert_eq!(replacement.state, "failed");
        assert_eq!(
            replacement.why.as_deref(),
            Some("Permission denied (os error 13)")
        );
        let bare = decoded("bare-katabatic", r#"{"schema":1,"pool":{"size":1}}"#).katabatic;
        assert!(bare.build.is_none() && bare.applied.is_none() && bare.replacement.is_none());
        let waiting: Katabatic =
            serde_json::from_str(r#"{"replacement":{"state":"waiting"}}"#).unwrap();
        let waiting = waiting.replacement.unwrap();
        assert_eq!((waiting.state.as_str(), waiting.why), ("waiting", None));
    }

    #[test]
    fn the_fixtures_pool_pause_and_older_build_read_what_the_human_form_names() {
        let status = decoded("fixture-more", FIXTURE);
        let children: Vec<_> = status.pool.slots.iter().map(|slot| slot.child).collect();
        assert_eq!(children, [Some(7), Some(8), Some(3)]);
        let turn = status.pool.starting_turn.as_ref().unwrap();
        assert_eq!(
            (turn.child, turn.since.as_deref()),
            (Some(7), Some("2026-01-02T03:04:03Z"))
        );
        let [demo, _, limited, _] = &status.projects[..] else {
            panic!("four Projects")
        };
        assert_eq!(demo.older_build_children[0].slot, Some(2));
        let pause = limited.pause.as_ref().unwrap();
        assert_eq!(pause.made.as_deref(), Some("2026-01-02T03:00:00Z"));
        let origin = pause.origin.as_ref().unwrap();
        assert_eq!(
            (origin.user.as_deref(), origin.via.as_deref()),
            (Some("alice"), Some("cli"))
        );
        assert_eq!(pause.ends, "2026-01-02T05:00:00Z");
    }

    #[test]
    fn a_project_without_running_or_the_fields_only_the_commands_read_decodes_as_absent() {
        let status = decoded(
            "no-running",
            r#"{"schema":1,"pool":{"size":1},"projects":[{"name":"a","pause":{"ends":"x"},
                "olderBuildChildren":[{"child":1}]}]}"#,
        );
        assert!(status.pool.starting_turn.is_none());
        let project = &status.projects[0];
        assert_eq!(project.running, None);
        let pause = project.pause.as_ref().unwrap();
        assert!(pause.made.is_none() && pause.origin.is_none());
        assert_eq!(project.older_build_children[0].slot, None);
    }

    #[test]
    fn a_project_whose_running_is_null_still_shows_the_file_raw() {
        let (_, why) = raw(
            "null-running",
            r#"{"schema":1,"pool":{"size":1},"projects":[{"name":"a","running":null}]}"#,
        );
        assert!(why.contains("null"), "{why}");
    }

    #[test]
    fn a_pause_origin_that_is_not_an_object_reads_as_absent() {
        for origin in [r#""operator""#, "7", "null", "[]"] {
            let pause: Pause =
                serde_json::from_str(&format!(r#"{{"origin":{origin},"ends":"x"}}"#)).unwrap();
            assert!(pause.origin.is_none(), "{origin}");
        }
        let odd: Pause = serde_json::from_str(r#"{"origin":{"user":3,"via":"cli"}}"#).unwrap();
        let origin = odd.origin.unwrap();
        assert_eq!((origin.user, origin.via.as_deref()), (None, Some("cli")));
    }

    #[test]
    fn decode_refuses_another_marker_and_a_wrong_shape_with_the_reads_why() {
        let other: Value = serde_json::from_str(r#"{"schema":2,"pool":{"size":1}}"#).unwrap();
        assert_eq!(decode(other).err().as_deref(), Some(NOT_BUILT_FOR));
        let shapeless: Value = serde_json::from_str(r#"{"schema":1}"#).unwrap();
        let why = decode(shapeless).err().unwrap();
        assert!(
            why.starts_with("It does not have the shape this Dashboard reads ("),
            "{why}"
        );
        let fine: Value = serde_json::from_str(r#"{"schema":1,"pool":{"size":1}}"#).unwrap();
        assert!(decode(fine).is_ok());
    }

    #[test]
    fn a_pool_without_size_or_a_slot_without_slot_still_shows_the_file_raw() {
        let (_, why) = raw("no-size", r#"{"schema":1,"pool":{}}"#);
        assert!(why.contains("missing field `size`"), "{why}");
        let (_, why) = raw(
            "no-slot",
            r#"{"schema":1,"pool":{"size":1,"slots":[{"state":"free"}]}}"#,
        );
        assert!(why.contains("missing field `slot`"), "{why}");
        let (_, why) = raw(
            "no-older-child",
            r#"{"schema":1,"pool":{"size":1},"projects":[{"name":"a","olderBuildChildren":[{}]}]}"#,
        );
        assert!(why.contains("missing field `child`"), "{why}");
        let (_, why) = raw("null-size", r#"{"schema":1,"pool":{"size":null}}"#);
        assert!(why.contains("invalid type"), "{why}");
    }

    #[test]
    fn invalid_json_shows_the_file_raw_with_the_parse_error() {
        let (shown, why) = raw("invalid", "{not json");
        assert_eq!(shown, "{not json");
        assert!(why.starts_with("It is not valid JSON ("), "{why}");
        assert!(why.ends_with(")."), "{why}");
    }

    #[test]
    fn a_missing_required_field_shows_the_file_raw_with_the_shape_why() {
        let (_, why) = raw("no-pool", r#"{"schema":1}"#);
        assert!(
            why.starts_with("It does not have the shape this Dashboard reads ("),
            "{why}"
        );
        assert!(why.contains("pool"), "{why}");
        let (_, why) = raw(
            "no-name",
            r#"{"schema":1,"pool":{"size":1},"projects":[{}]}"#,
        );
        assert!(why.contains("name"), "{why}");
    }

    fn held(json: &str) -> Vec<HoldCause> {
        let project: Project =
            serde_json::from_str(&format!(r#"{{"name":"a","held":[{json}]}}"#)).unwrap();
        project.held
    }

    /// Every writer cause, serialized as the writer does, reads back as its own variant with
    /// each field intact: a wire name the writer renames falls to a default here.
    #[test]
    fn every_cause_the_writer_serializes_reads_back_with_its_fields() {
        use crate::events::{
            ClaimedIssue as WrittenIssue, CredentialFile as WrittenFile, HeldCause,
        };
        let read = |cause: &HeldCause| {
            let json = serde_json::to_string(cause).unwrap();
            let mut entries = held(&json);
            assert_eq!(entries.len(), 1, "{json}");
            entries.remove(0)
        };

        assert_eq!(
            read(&HeldCause::Credentials {
                need: vec![vec!["A".into(), "B".into()], vec!["C".into()]],
                files: vec![WrittenFile {
                    path: "/etc/key".into(),
                    problem: "malformed".into(),
                    line: Some(4),
                }],
            }),
            HoldCause::Credentials {
                need: vec![vec!["A".into(), "B".into()], vec!["C".into()]],
                files: vec![CredentialFile {
                    path: "/etc/key".into(),
                    problem: "malformed".into(),
                    line: Some(4),
                }],
            }
        );
        assert_eq!(
            read(&HeldCause::ForeignClaim {
                issues: vec![WrittenIssue {
                    kind: "github".into(),
                    issue: "42".into(),
                }],
                history: "not-katabatic".into(),
                stamped_at: Some("2026-01-02T03:04:05Z".into()),
            }),
            HoldCause::ForeignClaim {
                issues: vec![ClaimedIssue {
                    kind: "github".into(),
                    issue: "42".into(),
                }],
                history: Some("not-katabatic".into()),
                stamped_at: Some("2026-01-02T03:04:05Z".into()),
            }
        );
        assert_eq!(read(&HeldCause::Box), HoldCause::Box);
        assert_eq!(
            read(&HeldCause::Runtime {
                reason: "docker is not running".into()
            }),
            HoldCause::Runtime {
                reason: Some("docker is not running".into())
            }
        );
        assert_eq!(read(&HeldCause::ModelAccount), HoldCause::ModelAccount);
    }

    #[test]
    fn credentials_read_with_their_need_and_files() {
        let [HoldCause::Credentials { need, files }] = &held(
            r#"{"cause":"credentials","need":[["a","b"],["c"]],
                "files":[{"path":"/p","problem":"is empty"},
                         {"path":"/q","problem":"bad","line":3}],"later":1}"#,
        )[..] else {
            panic!("one Credentials cause")
        };
        assert_eq!(need, &[vec!["a", "b"], vec!["c"]]);
        let files: Vec<_> = files
            .iter()
            .map(|f| (f.path.as_str(), f.problem.as_str(), f.line))
            .collect();
        assert_eq!(files, [("/p", "is empty", None), ("/q", "bad", Some(3))]);
    }

    #[test]
    fn box_reads_as_box() {
        assert_eq!(held(r#"{"cause":"box"}"#), [HoldCause::Box]);
    }

    #[test]
    fn runtime_reads_with_its_reason_or_none() {
        assert_eq!(
            held(r#"{"cause":"runtime","reason":"no docker."}"#),
            [HoldCause::Runtime {
                reason: Some("no docker.".into())
            }]
        );
        assert_eq!(
            held(r#"{"cause":"runtime"}"#),
            [HoldCause::Runtime { reason: None }]
        );
    }

    #[test]
    fn foreign_claim_reads_with_its_issues_history_and_stamp() {
        let [
            HoldCause::ForeignClaim {
                issues,
                history,
                stamped_at,
            },
        ] = &held(
            r#"{"cause":"foreign-claim","issues":[{"kind":"issue","issue":"7","x":1},{"kind":"pr","issue":"8"}],
                "history":"edited","stampedAt":"2026-01-02T03:04:05Z"}"#,
        )[..]
        else {
            panic!("one ForeignClaim cause")
        };
        let issues: Vec<_> = issues
            .iter()
            .map(|c| (c.kind.as_str(), c.issue.as_str()))
            .collect();
        assert_eq!(issues, [("issue", "7"), ("pr", "8")]);
        assert_eq!(history.as_deref(), Some("edited"));
        assert_eq!(stamped_at.as_deref(), Some("2026-01-02T03:04:05Z"));
    }

    #[test]
    fn a_known_cause_missing_its_fields_reads_with_defaults() {
        assert_eq!(
            held(r#"{"cause":"credentials"}"#),
            [HoldCause::Credentials {
                need: vec![],
                files: vec![]
            }]
        );
        assert_eq!(
            held(r#"{"cause":"credentials","files":[{}],"need":[7]}"#),
            [HoldCause::Credentials {
                need: vec![vec![]],
                files: vec![CredentialFile::default()]
            }]
        );
        assert_eq!(
            held(r#"{"cause":"foreign-claim","issues":[{}]}"#),
            [HoldCause::ForeignClaim {
                issues: vec![ClaimedIssue::default()],
                history: None,
                stamped_at: None
            }]
        );
    }

    fn unknown(name: Option<&str>, fields: Value) -> HoldCause {
        HoldCause::Unknown {
            name: name.map(str::to_string),
            fields: fields.as_object().unwrap().clone(),
        }
    }

    fn security_sources(json: &str) -> Vec<SecuritySource> {
        let project: Project = serde_json::from_str(&format!(r#"{{"name":"a"{json}}}"#)).unwrap();
        project.security_sources
    }

    #[test]
    fn the_security_sources_are_read_in_order_with_their_until_and_reason() {
        let sources = security_sources(
            r#","securitySources":[
                {"name":"a","state":"due"},
                {"name":"b","state":"not-due","until":"2026-01-02T03:04:05Z"},
                {"name":"c","state":"not-due-until-tip-move"},
                {"name":"d","state":"unreadable","reason":"no lockfile"},
                {"name":"e","state":"unreadable"},
                {"name":"f","state":"not-known"}]"#,
        );
        let source = |name: &str, state| SecuritySource {
            name: name.to_string(),
            state,
        };
        assert_eq!(
            sources,
            [
                source("a", SecuritySourceState::Due),
                source(
                    "b",
                    SecuritySourceState::NotDue {
                        until: "2026-01-02T03:04:05Z".to_string()
                    }
                ),
                source("c", SecuritySourceState::NotDueUntilTipMove),
                source(
                    "d",
                    SecuritySourceState::Unreadable {
                        reason: Some("no lockfile".to_string())
                    }
                ),
                source("e", SecuritySourceState::Unreadable { reason: None }),
                source("f", SecuritySourceState::NotKnown),
            ]
        );
    }

    #[test]
    fn a_project_without_security_sources_reads_them_as_empty() {
        assert!(security_sources("").is_empty());
        assert!(security_sources(r#","securitySources":[]"#).is_empty());
    }

    #[test]
    fn an_unrecognised_or_unfitting_security_state_is_unknown_not_an_error() {
        let unknown = |state: Option<&str>| SecuritySourceState::Unknown {
            state: state.map(str::to_string),
        };
        let states: Vec<_> = security_sources(
            r#","securitySources":[
                {"name":"a","state":"sulking"},
                {"name":"b","state":"not-due"},
                {"name":"c","state":7},
                {"name":"d"}]"#,
        )
        .into_iter()
        .map(|source| source.state)
        .collect();
        assert_eq!(
            states,
            [
                unknown(Some("sulking")),
                unknown(Some("not-due")),
                unknown(None),
                unknown(None)
            ]
        );
    }

    #[test]
    fn the_tolerant_reading_keeps_security_sources_and_drops_a_misshapen_list() {
        let status = tolerantly(
            r#"{"projects":[
                {"name":"a","securitySources":[{"name":"x","state":"due"},7]},
                {"name":"b","securitySources":"x"}]}"#,
        );
        let names: Vec<_> = status.projects[0]
            .security_sources
            .iter()
            .map(|source| source.name.as_str())
            .collect();
        assert_eq!(names, ["x"]);
        assert!(status.projects[1].security_sources.is_empty());
    }

    #[test]
    fn a_security_source_entry_that_is_not_an_object_is_dropped_tolerantly_and_fails_strictly() {
        let status = tolerantly(
            r#"{"projects":[{"name":"a","securitySources":[
                {"name":"x","state":"due"},7,{"name":"y","state":"not-known"}]}]}"#,
        );
        let names: Vec<_> = status.projects[0]
            .security_sources
            .iter()
            .map(|source| source.name.as_str())
            .collect();
        assert_eq!(names, ["x", "y"]);
        assert!(serde_json::from_str::<Project>(r#"{"name":"a","securitySources":[7]}"#).is_err());
    }

    #[test]
    fn an_unknown_cause_keeps_every_other_field_of_its_entry() {
        assert_eq!(
            held(r#"{"cause":"blocker","issue":"9","nested":{"a":[1]}}"#),
            [unknown(
                Some("blocker"),
                json!({"issue": "9", "nested": {"a": [1]}})
            )]
        );
        assert_eq!(
            held(r#"{"cause":7,"issue":"9"}"#),
            [unknown(None, json!({"issue": "9"}))]
        );
    }

    #[test]
    fn an_unknown_string_cause_keeps_its_name() {
        assert_eq!(
            held(r#"{"cause":"sleeping-on-it","why":1}"#),
            [unknown(Some("sleeping-on-it"), json!({"why": 1}))]
        );
    }

    #[test]
    fn an_entry_without_a_string_cause_is_unknown_without_a_name() {
        for entry in [
            "{}",
            r#"{"cause":7}"#,
            r#"{"cause":null}"#,
            "null",
            "7",
            r#""box""#,
            "[]",
        ] {
            assert_eq!(held(entry), [unknown(None, json!({}))], "{entry}");
        }
    }

    #[test]
    fn a_malformed_held_entry_does_not_make_the_file_raw() {
        let status = decoded(
            "malformed-held",
            r#"{"schema":1,"pool":{"size":1},"projects":[{"name":"a",
                "held":[7,{"cause":"credentials","need":"x","files":3},{"cause":"box"}]}]}"#,
        );
        assert_eq!(
            status.projects[0].held,
            [
                unknown(None, json!({})),
                HoldCause::Credentials {
                    need: vec![],
                    files: vec![]
                },
                HoldCause::Box
            ]
        );
    }

    fn tolerantly(json: &str) -> Status {
        tolerant(&serde_json::from_str(json).unwrap())
    }

    #[test]
    fn the_tolerant_reading_accepts_another_marker() {
        let status = tolerantly(r#"{"schema":2,"at":"x","pool":{"size":4}}"#);
        assert_eq!(status.at.as_deref(), Some("x"));
        assert_eq!(status.pool.size, Some(4));
    }

    #[test]
    fn the_tolerant_reading_of_the_writers_fixture_equals_the_strict_one() {
        let strict = decoded("fixture-strict", FIXTURE);
        let tolerant = tolerantly(FIXTURE);
        assert_eq!(format!("{tolerant:#?}"), format!("{strict:#?}"));
    }

    #[test]
    fn the_tolerant_reading_without_a_pool_has_no_size_and_no_slots() {
        let status = tolerantly(r#"{"schema":1,"at":"x"}"#);
        assert_eq!(status.pool.size, None);
        assert!(status.pool.slots.is_empty() && status.pool.starting_turn.is_none());
    }

    #[test]
    fn the_tolerant_reading_keeps_a_slot_without_a_slot_number() {
        let status =
            tolerantly(r#"{"pool":{"slots":[{"state":"busy"},7,{"slot":1,"state":"free"}]}}"#);
        let slots: Vec<_> = status
            .pool
            .slots
            .iter()
            .map(|s| (s.slot, s.state.as_str()))
            .collect();
        assert_eq!(slots, [(None, "busy"), (None, ""), (Some(1), "free")]);
    }

    #[test]
    fn the_tolerant_reading_names_a_project_without_a_name_question_mark() {
        let status = tolerantly(r#"{"projects":[{},{"name":3},{"name":"a"}]}"#);
        let names: Vec<_> = status.projects.iter().map(|p| p.name.as_str()).collect();
        assert_eq!(names, ["?", "?", "a"]);
    }

    #[test]
    fn the_tolerant_reading_takes_a_null_asleep_as_awake() {
        let status = tolerantly(r#"{"projects":[{"name":"a","asleep":null,"enabled":"yes"}]}"#);
        assert!(!status.projects[0].asleep);
        assert_eq!(status.projects[0].enabled, None);
    }

    #[test]
    fn the_tolerant_reading_survives_a_misshapen_backing_off_and_keeps_the_rest() {
        let status = tolerantly(
            r#"{"projects":[{"name":"a","backingOff":{"failures":"x"},"running":2,"tracker":5}]}"#,
        );
        let project = &status.projects[0];
        assert!(project.backing_off.is_none() && project.tracker.is_none());
        assert_eq!(project.running, Some(2));
    }

    #[test]
    fn the_tolerant_reading_keeps_a_demand_kind_whose_count_is_not_a_number() {
        let status = tolerantly(
            r#"{"projects":[{"name":"a","demand":{"work":{"count":"x"},"recover":3,"research":{"count":2}}}]}"#,
        );
        let demand: Vec<_> = status.projects[0]
            .demand
            .iter()
            .map(|(k, d)| (k.as_str(), d.count))
            .collect();
        assert_eq!(
            demand,
            [("recover", None), ("research", Some(2)), ("work", None)]
        );
    }

    #[test]
    fn the_tolerant_reading_of_a_document_that_is_not_an_object_is_all_absent() {
        for document in [
            json!(null),
            json!(7),
            json!([1]),
            json!("x"),
            json!({"pool":3,"projects":{}}),
        ] {
            let status = tolerant(&document);
            assert!(
                status.at.is_none() && status.pool.size.is_none(),
                "{document}"
            );
            assert!(
                status.pool.slots.is_empty() && status.children.is_empty(),
                "{document}"
            );
            assert!(
                status.leftovers.is_empty() && status.projects.is_empty(),
                "{document}"
            );
            assert!(status.katabatic.build.is_none() && status.katabatic.applied.is_none());
        }
    }

    #[test]
    fn the_tolerant_reading_takes_a_starting_turn_that_is_not_an_object_as_one_with_no_child() {
        let status = tolerantly(r#"{"pool":{"startingTurn":7}}"#);
        let turn = status.pool.starting_turn.unwrap();
        assert_eq!((turn.child, turn.since), (None, None));
        assert!(
            tolerantly(r#"{"pool":{"startingTurn":null}}"#)
                .pool
                .starting_turn
                .is_none()
        );
    }

    #[test]
    fn the_tolerant_reading_of_the_katabatic_section_reads_what_apply_waits_on() {
        let status = tolerantly(
            r#"{"katabatic":{"build":"/b","applied":{"build":"/n","at":"t"},
                "replacement":{"state":"failed","why":3}},"pool":{"startingTurn":{"child":4}}}"#,
        );
        let katabatic = status.katabatic;
        assert_eq!(katabatic.build.as_deref(), Some("/b"));
        let applied = katabatic.applied.unwrap();
        assert_eq!(
            (applied.build.as_deref(), applied.at.as_deref()),
            (Some("/n"), Some("t"))
        );
        let replacement = katabatic.replacement.unwrap();
        assert_eq!(
            (replacement.state.as_str(), replacement.why),
            ("failed", None)
        );
        assert_eq!(status.pool.starting_turn.unwrap().child, Some(4));
        assert!(
            tolerantly(r#"{"katabatic":{"applied":"x","replacement":[]}}"#)
                .katabatic
                .applied
                .is_none()
        );
    }

    #[test]
    fn a_leftover_without_a_slot_is_left_out_and_a_held_entry_never_fails() {
        let status = tolerantly(
            r#"{"leftovers":[{"child":1},{"slot":2,"child":3}],
                "projects":[{"name":"a","held":[7,{"cause":"box"}]}]}"#,
        );
        assert_eq!(status.leftovers.len(), 1);
        assert_eq!(status.projects[0].held.len(), 2);
    }

    #[test]
    fn a_security_leftovers_source_decodes_through_both_readers() {
        let json = r#"{"schema":1,"pool":{"size":1},
                       "leftovers":[{"slot":0,"child":3,"source":"dependabot"},{"slot":1}]}"#;
        for status in [decoded("leftover-source", json), tolerantly(json)] {
            assert_eq!(status.leftovers[0].source.as_deref(), Some("dependabot"));
            assert_eq!(status.leftovers[1].source, None);
        }
    }

    #[test]
    fn the_wrong_type_of_a_field_only_the_commands_read_does_not_make_the_file_raw() {
        let status = decoded(
            "odd-added-fields",
            r#"{"schema":1,"pool":{"size":1,"startingTurn":"x","slots":[{"slot":0,"child":"y"}]},
                "katabatic":{"spindriftVersion":3,"build":[],"applied":{"build":1,"at":{}},
                             "replacement":{"state":4,"why":5}},
                "projects":[{"name":"a","pause":{"made":1,"origin":"o","ends":"z"},
                             "olderBuildChildren":[{"child":1,"slot":"s"}]}]}"#,
        );
        assert!(status.pool.starting_turn.is_none());
        assert_eq!(status.pool.slots[0].child, None);
        assert!(status.katabatic.spindrift_version.is_none() && status.katabatic.build.is_none());
        assert!(status.katabatic.applied.unwrap().build.is_none());
        assert_eq!(status.katabatic.replacement.unwrap().state, "");
        let pause = status.projects[0].pause.as_ref().unwrap();
        assert!(pause.made.is_none() && pause.origin.is_none());
        assert_eq!(status.projects[0].older_build_children[0].slot, None);
    }

    #[test]
    fn the_tolerant_read_of_a_file_is_none_unless_it_is_json() {
        let root = std::env::temp_dir().join(format!("katabatic-tolerant-{}", std::process::id()));
        fs::create_dir_all(&root).unwrap();
        assert!(read_tolerant(&root).is_none());
        fs::write(root.join(crate::status::FILE), "{not json").unwrap();
        assert!(read_tolerant(&root).is_none());
        fs::write(
            root.join(crate::status::FILE),
            r#"{"schema":2,"pool":{"size":2}}"#,
        )
        .unwrap();
        assert_eq!(read_tolerant(&root).unwrap().pool.size, Some(2));
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn the_tolerant_read_says_why_a_file_is_not_read() {
        let root = std::env::temp_dir().join(format!("katabatic-unread-{}", std::process::id()));
        fs::create_dir_all(&root).unwrap();
        let why = |root: &Path| read_tolerant_or_why(root).err();
        assert_eq!(why(&root), Some(Unread::Absent));
        fs::write(root.join(crate::status::FILE), "{not json").unwrap();
        assert_eq!(why(&root), Some(Unread::NotJson));
        fs::remove_file(root.join(crate::status::FILE)).unwrap();
        // A directory where the file belongs is found but cannot be read.
        fs::create_dir(root.join(crate::status::FILE)).unwrap();
        assert_eq!(why(&root), Some(Unread::Unreadable));
        fs::remove_dir(root.join(crate::status::FILE)).unwrap();
        fs::write(root.join(crate::status::FILE), r#"{"pool":{"size":2}}"#).unwrap();
        assert_eq!(read_tolerant_or_why(&root).unwrap().pool.size, Some(2));
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn an_absent_file_is_absent() {
        let root = std::env::temp_dir().join(format!(
            "katabatic-status-reader-absent-{}",
            std::process::id()
        ));
        fs::create_dir_all(&root).unwrap();
        assert!(matches!(read(&root), Reading::Absent));
        fs::remove_dir_all(&root).unwrap();
    }
}
