//! The Dashboard's own reading of the status file. It names only the fields it shows and
//! ignores the rest, so a writer that adds a field does not break it; it does not use the
//! writer's types, so the file stays the only contract between them.

use std::collections::BTreeMap;
use std::fs;
use std::io::ErrorKind;
use std::path::Path;

use serde::Deserialize;

/// The status file marker this Dashboard was built for.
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

#[derive(Deserialize)]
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

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct Katabatic {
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

#[derive(Deserialize)]
pub struct LogRemoval {
    pub days: u64,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Pool {
    pub size: u64,
    #[serde(default)]
    pub slots: Vec<Slot>,
}

#[derive(Deserialize)]
pub struct Slot {
    pub slot: u64,
    #[serde(default)]
    pub state: String,
    #[serde(default)]
    pub project: Option<String>,
}

/// A Child left by a dead Katabatic; it holds its Slot until its process is gone.
#[derive(Deserialize)]
pub struct Leftover {
    pub slot: u64,
    #[serde(default)]
    pub child: Option<u64>,
    #[serde(default)]
    pub project: Option<String>,
    #[serde(default)]
    pub issue: Option<String>,
}

#[derive(Deserialize)]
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
    #[serde(default)]
    pub waiting: Option<Waiting>,
}

/// Present while the Child waits out a usage limit.
#[derive(Deserialize)]
pub struct Waiting {
    /// `None` when the limit reported no reset.
    #[serde(default)]
    pub reset: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Project {
    pub name: String,
    #[serde(default)]
    pub enabled: Option<bool>,
    #[serde(default)]
    pub asleep: bool,
    /// Kept as written: a cause added later is shown by its name, not refused.
    #[serde(default)]
    pub held: Vec<serde_json::Value>,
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
    #[serde(default)]
    pub running: u64,
    #[serde(default)]
    pub older_build_children: Vec<OlderBuildChild>,
    #[serde(default)]
    pub demand: BTreeMap<String, Demand>,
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

/// One span of a Project's Awake window, as the Configuration flake wrote it.
#[derive(Deserialize)]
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
#[derive(Deserialize)]
pub struct Tracker {
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub scope: String,
}

#[derive(Deserialize)]
pub struct LastSweep {
    #[serde(default)]
    pub ended: String,
    #[serde(default)]
    pub succeeded: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BackingOff {
    #[serde(default)]
    pub failures: u64,
    #[serde(default)]
    pub next_trial: Option<String>,
}

/// Only when the pause ends is shown; `made` and `origin` are left unread.
#[derive(Deserialize)]
pub struct Pause {
    #[serde(default)]
    pub ends: String,
}

#[derive(Deserialize)]
pub struct OlderBuildChild {
    pub child: u64,
    #[serde(default)]
    pub build: String,
}

#[derive(Deserialize)]
pub struct Demand {
    #[serde(default)]
    pub count: Option<u64>,
    #[serde(default)]
    pub asked: String,
    #[serde(default)]
    pub failed: bool,
}

#[derive(Deserialize)]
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

pub fn read(state_root: &Path) -> Reading {
    let text = match fs::read_to_string(state_root.join(katabatic::status::FILE)) {
        Ok(text) => text,
        Err(error) if error.kind() == ErrorKind::NotFound => return Reading::Absent,
        Err(error) => return Reading::Unreadable(error.to_string()),
    };
    let raw = |why: String| Reading::Raw {
        text: text.clone(),
        why,
    };
    let document: serde_json::Value = match serde_json::from_str(&text) {
        Ok(document) => document,
        Err(error) => return raw(format!("It is not valid JSON ({error}).")),
    };
    if document.get("schema").and_then(serde_json::Value::as_u64) != Some(SCHEMA) {
        return raw(NOT_BUILT_FOR.into());
    }
    match serde_json::from_value(document) {
        Ok(status) => Reading::Decoded(Box::new(status)),
        Err(error) => raw(format!(
            "It does not have the shape this Dashboard reads ({error})."
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::Project;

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
}
