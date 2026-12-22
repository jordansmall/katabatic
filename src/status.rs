//! The status file: one JSON document at `<state root>/status.json` describing the program as it
//! is now, replaced whole whenever it changes.

use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use serde::Serialize;

use crate::events::{BlockedIssue, HeldCause, rfc3339};

pub const SCHEMA: u64 = 1;

pub const FILE: &str = "status.json";

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Status {
    pub katabatic: Katabatic,
    pub pool: Pool,
    pub children: Vec<ChildStatus>,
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
    /// RFC 3339.
    pub started: String,
    /// RFC 3339; `None` until the Child has claimed its issue.
    pub claimed: Option<String>,
    pub pin: String,
    pub spindrift_version: String,
    pub configuration_revision: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProjectStatus {
    pub name: String,
    pub enabled: bool,
    pub held: Vec<HeldCause>,
    pub probe_failed: bool,
    /// The latest late-merge sweep failed. The Project is not Held for it.
    pub sweep_failing: bool,
    pub running: u64,
    /// Keyed by kind name: `recover`, `research` or `work`.
    pub demand: BTreeMap<String, DemandReading>,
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
    let temporary = state_root.join(format!("{FILE}.tmp"));
    fs::write(&temporary, text)
        .and_then(|()| fs::rename(&temporary, &target))
        .inspect_err(|_| {
            let _ = fs::remove_file(&temporary);
        })
}
