//! The Dashboard's own reading of the status file. It names only the fields it shows and
//! ignores the rest, so a writer that adds a field does not break it; it does not use the
//! writer's types, so the file stays the only contract between them.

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
    #[serde(default)]
    pub at: String,
    #[serde(default)]
    pub katabatic: Katabatic,
    pub pool: Pool,
    #[serde(default)]
    pub children: Vec<Child>,
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct Katabatic {
    #[serde(default)]
    pub spindrift_version: String,
    #[serde(default)]
    pub build: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Pool {
    pub size: u64,
    #[serde(default)]
    pub slots: Vec<Slot>,
    #[serde(default)]
    pub starting_turn: Option<StartingTurn>,
}

#[derive(Deserialize)]
pub struct Slot {
    pub slot: u64,
    #[serde(default)]
    pub state: String,
    #[serde(default)]
    pub project: Option<String>,
    #[serde(default)]
    pub child: Option<u64>,
}

#[derive(Deserialize)]
pub struct StartingTurn {
    pub child: u64,
    #[serde(default)]
    pub since: String,
}

#[derive(Deserialize)]
pub struct Child {
    pub child: u64,
    #[serde(default)]
    pub kind: String,
    #[serde(default)]
    pub issue: Option<String>,
}

pub fn read(state_root: &Path) -> Reading {
    let text = match fs::read_to_string(state_root.join("status.json")) {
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
