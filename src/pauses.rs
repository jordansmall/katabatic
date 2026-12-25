//! Pauses: a file in a Project's state directory, written and removed by the commands directly and
//! read by whatever needs to know whether the Project is Paused. Not a Request: nothing takes it up.
//! The format is internal; this module is the contract.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use serde::{Deserialize, Serialize};

use crate::events::{parse_rfc3339, rfc3339};
use crate::launch::ensure_state_dir;
use crate::requests::Origin;

const SCHEMA: u32 = 1;

const FILE: &str = "pause.json";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pause {
    pub made: SystemTime,
    pub origin: Origin,
    pub ends: SystemTime,
}

/// A pause file as found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Found {
    Known(Pause),
    /// A file this build cannot read whole, but whose end time it can: honoured until then.
    Partial {
        ends: SystemTime,
    },
}

impl Found {
    pub fn ends(&self) -> SystemTime {
        match self {
            Found::Known(pause) => pause.ends,
            Found::Partial { ends } => *ends,
        }
    }
}

#[derive(Serialize, Deserialize)]
struct Document {
    schema: u32,
    made: String,
    origin: Origin,
    ends: String,
}

/// Where the Project's pause file is; nothing is created.
pub fn path(state_root: &Path, name: &str) -> PathBuf {
    state_root.join("projects").join(name).join(FILE)
}

/// Write `pause` as the Project's pause, replacing any there. The state directory is made through
/// the stamping helper, so a pause written before the Project first starts does not leave a bare
/// directory that a later start would read as lost history. The file is renamed into place, so a
/// reader sees all of a pause or none of it.
pub fn write(state_root: &Path, name: &str, pause: &Pause) -> io::Result<PathBuf> {
    let time = |time: SystemTime| {
        rfc3339(time).ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                "pause time is before the epoch",
            )
        })
    };
    let document = Document {
        schema: SCHEMA,
        made: time(pause.made)?,
        origin: pause.origin.clone(),
        ends: time(pause.ends)?,
    };
    let mut text = serde_json::to_string_pretty(&document).map_err(io::Error::other)?;
    text.push('\n');

    let (directory, _) = ensure_state_dir(state_root, name)?;
    let target = directory.join(FILE);
    let temporary = directory.join(format!(".{FILE}.tmp"));
    fs::write(&temporary, text)
        .and_then(|()| fs::rename(&temporary, &target))
        .inspect_err(|_| {
            let _ = fs::remove_file(&temporary);
        })?;
    Ok(target)
}

/// Remove the Project's pause at once. Whether there was one to remove; a missing file is not an
/// error.
pub fn remove(state_root: &Path, name: &str) -> io::Result<bool> {
    match fs::remove_file(path(state_root, name)) {
        Ok(()) => Ok(true),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(err) => Err(err),
    }
}

/// The Project's pause, if it has one this build can honour. A file that is missing, or has no end
/// time that can be read, is none: an unreadable pause never idles a Project for good. A file of a
/// schema this build does not know is still honoured to its end time.
pub fn read(state_root: &Path, name: &str) -> Option<Found> {
    let text = fs::read_to_string(path(state_root, name)).ok()?;
    let value: serde_json::Value = serde_json::from_str(&text).ok()?;
    if value.get("schema").and_then(|s| s.as_u64()) == Some(u64::from(SCHEMA))
        && let Some(pause) = known(value.clone())
    {
        return Some(Found::Known(pause));
    }
    let ends = parse_rfc3339(value.get("ends")?.as_str()?)?;
    Some(Found::Partial { ends })
}

fn known(value: serde_json::Value) -> Option<Pause> {
    let document: Document = serde_json::from_value(value).ok()?;
    Some(Pause {
        made: parse_rfc3339(&document.made)?,
        origin: document.origin,
        ends: parse_rfc3339(&document.ends)?,
    })
}

/// Removes the pause of every Project under `projects/` that `declared` does not name, so a
/// Project removed by an Apply does not come back Paused if it is ever declared again. Each
/// failure to remove one comes back with the Project's name.
pub fn remove_undeclared(state_root: &Path, declared: &[String]) -> Vec<(String, io::Error)> {
    let Ok(entries) = fs::read_dir(state_root.join("projects")) else {
        return Vec::new();
    };
    let mut failed = Vec::new();
    for entry in entries.flatten() {
        let Ok(name) = entry.file_name().into_string() else {
            continue;
        };
        if declared.contains(&name) {
            continue;
        }
        if let Err(e) = remove(state_root, &name) {
            failed.push((name, e));
        }
    }
    failed
}
