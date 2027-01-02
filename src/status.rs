//! The status file: one JSON document at `<state root>/status.json` describing the program as it
//! is now, replaced whole whenever it changes.

use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use serde::Serialize;

use crate::description::{Span, TimeOfDay, Weekday};
use crate::events::{BlockedIssue, HeldCause, rfc3339};
use crate::requests::Origin;

pub const SCHEMA: u64 = 1;

pub const FILE: &str = "status.json";

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Status {
    pub katabatic: Katabatic,
    pub pool: Pool,
    pub children: Vec<ChildStatus>,
    pub leftovers: Vec<LeftoverStatus>,
    pub projects: Vec<ProjectStatus>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Katabatic {
    pub spindrift_version: String,
    pub configuration_revision: Option<String>,
    /// The build this program runs from.
    pub build: String,
    pub applied: Applied,
    pub replacement: Option<Replacement>,
    /// `None` while log removal is disabled.
    pub log_removal: Option<LogRemoval>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct LogRemoval {
    pub days: u64,
}

/// What the Applied-build link names, as the program last read it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Applied {
    pub build: String,
    /// RFC 3339: the link's own modification time when the program first saw it name `build`.
    pub at: String,
}

/// Present while the program waits to replace itself with the Applied build, or after that build
/// could not be started.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "state", rename_all = "kebab-case")]
pub enum Replacement {
    Waiting,
    WaitingForTurn,
    Failed { why: String },
}

/// One enabled Security source, in the launcher's order.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SecuritySourceStatus {
    pub name: String,
    #[serde(flatten)]
    pub state: SecuritySourceState,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "state", rename_all = "kebab-case")]
pub enum SecuritySourceState {
    Due,
    /// `until` is RFC 3339.
    NotDue {
        until: String,
    },
    NotDueUntilTipMove,
    /// `reason` is spindrift's, word for word, when it gave one.
    Unreadable {
        #[serde(skip_serializing_if = "Option::is_none")]
        reason: Option<String>,
    },
    /// The latest probe yielded no reading, so what the last one said is not shown as current.
    NotKnown,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Pool {
    pub size: u64,
    pub slots: Vec<Slot>,
    pub starting_turn: Option<StartingTurn>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Slot {
    pub slot: u64,
    pub state: SlotState,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub project: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub child: Option<u64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum SlotState {
    Idle,
    Busy,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct StartingTurn {
    pub child: u64,
    /// RFC 3339.
    pub since: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ChildStatus {
    pub child: u64,
    pub project: String,
    pub slot: u64,
    pub kind: String,
    /// `None` until the Child has claimed its issue.
    pub issue: Option<String>,
    /// The Security source a `security` Child claimed, in place of an issue; left out for any
    /// other Child, so the document of a Project with no sources is unchanged.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
    /// RFC 3339.
    pub started: String,
    /// RFC 3339; `None` until the Child has claimed its issue.
    pub claimed: Option<String>,
    pub pin: String,
    pub spindrift_version: String,
    pub configuration_revision: Option<String>,
    /// `None` unless the Child is Waiting out a limit of its Model account.
    pub waiting: Option<WaitingStatus>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WaitingStatus {
    /// The reset time the Child reported, as it reported it and for display only; `None` when it
    /// reported none.
    pub reset: Option<String>,
}

/// A Child left by a dead Katabatic that was still alive after the abort wait at start. It holds
/// its Slot until its process is gone.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LeftoverStatus {
    /// The id the dead Katabatic's record gave it. Record ids restart at 1 in every Katabatic, so
    /// it may equal a live Child's id.
    pub child: u64,
    pub project: String,
    /// The Slot it holds now.
    pub slot: u64,
    /// `None` if it had not claimed an issue.
    pub issue: Option<String>,
    /// The Security source a `security` Child claimed, in place of an issue.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
    pub state: LeftoverState,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum LeftoverState {
    /// Katabatic has sent it both stop requests and waits for its process to be gone.
    AskedToStop,
}

/// A Child of the Project, live or leftover, whose record names a build other than the Applied build.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct OlderBuildChild {
    pub child: u64,
    pub slot: u64,
    /// The build as the Child's record names it.
    pub build: String,
}

/// How a Project's latest late-merge sweep ended.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LastSweep {
    /// When the program heard the result.
    pub ended: String,
    pub succeeded: bool,
    /// The unreadable Pass logs the sweep warned it skipped, in the order it wrote them.
    pub skipped_logs: Vec<String>,
}

/// A Project that starts only Trial Children until a Child completes its issue.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BackingOffStatus {
    /// Children that failed in a row.
    pub failures: u32,
    /// When the Trial Child may start; `None` while it runs.
    pub next_trial: Option<String>,
}

/// A Project's pause, as its pause file names it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PauseStatus {
    /// Absent, with `origin`, for a pause file this build could not fully read.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub made: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub origin: Option<Origin>,
    pub ends: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProjectStatus {
    pub name: String,
    pub enabled: bool,
    /// The Project's issue tracker; `None` for a disabled Project, whose Consumer was never read.
    pub tracker: Option<TrackerStatus>,
    /// Outside its Awake window or the host's: starts nothing new, and is not Held for it.
    pub asleep: bool,
    /// The Project's own Awake window, not the host's; empty when it declares none, `None` for a
    /// disabled Project, which the configuration says nothing more of.
    pub awake_window: Option<Vec<AwakeSpan>>,
    /// The Weight the scheduling rules divide by; `None` while the core holds no state for the
    /// Project, as when it is disabled.
    pub weight: Option<u64>,
    /// The most Children it may run at once; `None` when it has no Cap or is disabled.
    pub cap: Option<u64>,
    pub held: Vec<HeldCause>,
    pub probe_failed: bool,
    /// The probe interval in force, in whole seconds; `None` while the core holds no state for
    /// the Project, as when it is disabled.
    pub probe_interval_seconds: Option<u64>,
    /// The latest late-merge sweep failed. The Project is not Held for it.
    pub sweep_failing: bool,
    /// `None` until the Project's first sweep ends.
    pub last_sweep: Option<LastSweep>,
    /// `None` unless the Project is Backing off.
    pub backing_off: Option<BackingOffStatus>,
    /// `None` unless the Project is Paused.
    pub pause: Option<PauseStatus>,
    pub running: u64,
    /// Running Children of this Project, live or leftover, whose record names a build other than
    /// the Applied build. Empty once Apply has fully taken effect for the Project.
    pub older_build_children: Vec<OlderBuildChild>,
    /// Keyed by kind name: `recover`, `research` and `work`, plus `security` when a source is due.
    pub demand: BTreeMap<String, DemandReading>,
    /// Each enabled Security source in the launcher's order; left out when the Project has none.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub security_sources: Vec<SecuritySourceStatus>,
    /// The External blocker list as it now stands, in the shape the event writes it.
    pub external_blockers: Vec<BlockedIssue>,
    /// Issues held by a blocker on the Project's own route; counted, not listed.
    pub held_on_route: u64,
    /// `None` for a disabled Project, which the configuration says nothing more of.
    pub pin: Option<String>,
    pub spindrift_version: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TrackerStatus {
    pub name: String,
    pub scope: String,
}

/// One span of an Awake window, in the host's time zone, in the description's spelling.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AwakeSpan {
    /// `HH:MM`.
    pub start: String,
    /// `HH:MM`; earlier than `start` means the span crosses midnight.
    pub end: String,
    /// The days the span starts on, as `mon` to `sun`; `None` means every day.
    pub days: Option<Vec<String>>,
}

impl From<&Span> for AwakeSpan {
    fn from(span: &Span) -> Self {
        let time = |t: TimeOfDay| format!("{:02}:{:02}", t.hour, t.minute);
        let day = |d: &Weekday| match d {
            Weekday::Mon => "mon",
            Weekday::Tue => "tue",
            Weekday::Wed => "wed",
            Weekday::Thu => "thu",
            Weekday::Fri => "fri",
            Weekday::Sat => "sat",
            Weekday::Sun => "sun",
        };
        AwakeSpan {
            start: time(span.start),
            end: time(span.end),
            days: span
                .days
                .as_ref()
                .map(|days| days.iter().map(|d| day(d).to_owned()).collect()),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DemandReading {
    /// The last successful count; `None` if no ask has succeeded yet.
    pub count: Option<u64>,
    /// RFC 3339: when the latest ask began.
    pub asked: String,
    /// Whether that latest ask failed.
    pub failed: bool,
}

pub fn path(state_root: &Path) -> PathBuf {
    state_root.join(FILE)
}

#[derive(Serialize)]
struct Document<'a> {
    schema: u64,
    at: String,
    #[serde(flatten)]
    status: &'a Status,
}

/// Replace `<state root>/status.json` with `status` as of `at`. The document is written beside it
/// and renamed into place, so a reader sees the old document or the new one, never a part.
pub fn write(state_root: &Path, at: SystemTime, status: &Status) -> io::Result<()> {
    let at = rfc3339(at).ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "status time is before the epoch",
        )
    })?;
    let document = Document {
        schema: SCHEMA,
        at,
        status,
    };
    let mut text = serde_json::to_string_pretty(&document).map_err(io::Error::other)?;
    text.push('\n');

    fs::create_dir_all(state_root)?;
    let target = path(state_root);
    crate::whole_file::replace(&target, text.as_bytes())
}
