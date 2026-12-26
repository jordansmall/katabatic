//! Pauses: a file in a Project's state directory, written and removed by the commands directly and
//! read by whatever needs to know whether the Project is Paused. Not a Request: nothing takes it up.
//! The format is internal; this module is the contract.

use std::fmt;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime};

use serde::{Deserialize, Serialize};

use crate::description::Description;
use crate::events::{parse_rfc3339, rfc3339};
use crate::launch::ensure_state_dir;
use crate::requests::Origin;

const SCHEMA: u32 = 1;

const FILE: &str = "pause.json";

static TEMPORARY: AtomicU64 = AtomicU64::new(0);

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
    // Unique per writer, so two writers of one Project (the command, the Dashboard) never share a file.
    let temporary = directory.join(format!(
        ".{FILE}.{}.{}.tmp",
        std::process::id(),
        TEMPORARY.fetch_add(1, Ordering::Relaxed)
    ));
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

/// Why a pause or a resume was not carried out.
#[derive(Debug)]
pub enum Refused {
    Undeclared { name: String },
    Disabled { name: String },
    TooLong { length: Duration, longest: Duration },
    EndsTooFar { length: Duration },
    CannotWrite { name: String, error: io::Error },
    CannotRemove { name: String, error: io::Error },
}

impl fmt::Display for Refused {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Undeclared { name } => write!(f, "there is no Project named {name}"),
            Self::Disabled { name } => write!(f, "{name} is disabled"),
            Self::TooLong { length, longest } => write!(
                f,
                "a pause of {} seconds is longer than the longest, {} seconds",
                length.as_secs(),
                longest.as_secs()
            ),
            Self::EndsTooFar { length } => write!(
                f,
                "a pause of {} seconds ends too far ahead to be written",
                length.as_secs()
            ),
            Self::CannotWrite { name, error } => {
                write!(f, "cannot write the pause of {name}: {error}")
            }
            Self::CannotRemove { name, error } => {
                write!(f, "cannot remove the pause of {name}: {error}")
            }
        }
    }
}

impl std::error::Error for Refused {}

/// Pauses `name` from `now` for `length`, or for the longest pause the description allows. A
/// disabled Project is refused, as is one the description does not declare, and a pause longer
/// than the longest. Any pause already there is replaced. The commands and the Dashboard both
/// come through here, so they refuse alike.
pub fn pause(
    state_root: &Path,
    description: &Description,
    name: &str,
    length: Option<Duration>,
    origin: Origin,
    now: SystemTime,
) -> Result<Pause, Refused> {
    if description.disabled.iter().any(|disabled| disabled == name) {
        return Err(Refused::Disabled { name: name.into() });
    }
    if !description.projects.iter().any(|p| p.name == name) {
        return Err(Refused::Undeclared { name: name.into() });
    }
    let longest = description.host_settings.pause_longest;
    if let Some(length) = length
        && length > longest
    {
        return Err(Refused::TooLong { length, longest });
    }
    // The file holds whole seconds, so the end returned is the end written.
    let since_epoch = now
        .duration_since(SystemTime::UNIX_EPOCH)
        .unwrap_or_default();
    let made = SystemTime::UNIX_EPOCH + Duration::from_secs(since_epoch.as_secs());
    let length = length.unwrap_or(longest);
    let ends = made
        .checked_add(length)
        .ok_or(Refused::EndsTooFar { length })?;
    let pause = Pause { made, origin, ends };
    write(state_root, name, &pause).map_err(|error| Refused::CannotWrite {
        name: name.into(),
        error,
    })?;
    Ok(pause)
}

/// Removes `name`'s pause at once; whether there was one. A disabled Project is refused, as is one
/// the description does not declare, before the name reaches a path.
pub fn resume(state_root: &Path, description: &Description, name: &str) -> Result<bool, Refused> {
    if description.disabled.iter().any(|disabled| disabled == name) {
        return Err(Refused::Disabled { name: name.into() });
    }
    if !description.projects.iter().any(|p| p.name == name) {
        return Err(Refused::Undeclared { name: name.into() });
    }
    remove(state_root, name).map_err(|error| Refused::CannotRemove {
        name: name.into(),
        error,
    })
}

/// A length of time as `<n>s`, `<n>m`, `<n>h` or `<n>d`, or a bare number of seconds. Nothing in
/// the codebase parses durations from text, and a pause is hours to days, so the suffix form
/// keeps `pause demo 2h` readable. Zero is no length at all.
pub fn parse_length(text: &str) -> Option<Duration> {
    let (digits, unit) = match text.char_indices().last()? {
        (at, 's') => (&text[..at], 1),
        (at, 'm') => (&text[..at], 60),
        (at, 'h') => (&text[..at], 3_600),
        (at, 'd') => (&text[..at], 86_400),
        _ => (text, 1),
    };
    if !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let seconds = digits.parse::<u64>().ok()?.checked_mul(unit)?;
    (seconds > 0).then(|| Duration::from_secs(seconds))
}

/// What to say of text `parse_length` could not read; `text` is shown as its `Debug` form.
pub fn not_a_length(text: &dyn fmt::Debug) -> String {
    format!("{text:?} is not a length: give a whole number of s, m, h or d, like 90m")
}

/// The Applied build's description, which a pause takes its longest from whether or not Katabatic
/// is running.
pub fn applied_description(state_root: &Path) -> Result<Description, String> {
    let build = state_root
        .join(crate::state_root::APPLIED)
        .canonicalize()
        .map_err(|e| {
            format!(
                "nothing is Applied at {}: a build must be Applied first ({e})",
                state_root.display()
            )
        })?;
    crate::description::read(&build.join("description.json")).map_err(|e| e.to_string())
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
