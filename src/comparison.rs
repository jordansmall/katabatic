//! `katabatic compare`: what changes for each Project between two builds, read from their
//! descriptions alone. Fetches and evaluates nothing, takes no lock and writes nothing.

use std::collections::BTreeSet;
use std::fmt;
use std::fs;
use std::path::Path;

use serde::Serialize;
use serde_json::{Map, Value};

use crate::description;

/// The machine-readable form's own format marker.
pub const SCHEMA: u64 = 1;

/// Settings that only change what runs inside a Box. Every other key counts as host, so a key a
/// newer spindrift adds can never slip through as Box-only.
// The prompt and skills directories are only mounted into the Box, where the Agent reads them.
const BOX_ONLY: &[&str] = &[
    "AUTO_FORMAT",
    "AUTO_LINT",
    "DRIVER_BASH_TIMEOUT_MS",
    "SPINDRIFT_PROMPT_DIR",
    "SPINDRIFT_SKILLS_DIR",
    "DEV_SHELL_NAME",
    "DEV_SHELL_PROBE_TIMEOUT",
];

/// Katabatic's own facts about a Project: the surface name, then the path in the description.
/// Written out so a rename inside the description cannot reach the surface.
const FACTS: &[(&str, &[&str])] = &[
    ("driver", &["driver"]),
    ("runtime", &["runtime"]),
    ("runtimeProgram", &["runtimeProgram"]),
    ("helperPrograms", &["helperPrograms"]),
    ("issueTracker.name", &["issueTracker", "name"]),
    ("issueTracker.scope", &["issueTracker", "scope"]),
    ("issueTracker.route", &["issueTracker", "route"]),
    ("credentials", &["credentials"]),
    ("secretsFile", &["secretsFile"]),
    ("weight", &["weight"]),
    ("cap", &["cap"]),
    ("modelAccount", &["modelAccount"]),
    ("probeIdleCeiling", &["probeIdleCeiling"]),
    ("awakeWindow", &["awakeWindow"]),
];

#[derive(Debug)]
pub enum Error {
    /// The `which` build (`old` or `new`) has no description this command can read.
    Build { which: &'static str, cause: String },
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Build { which, cause } => write!(f, "the {which} build: {cause}"),
        }
    }
}

impl std::error::Error for Error {}

#[derive(Debug, Serialize)]
pub struct Pin {
    pub old: Value,
    pub new: Value,
}

/// One setting that differs; `Null` stands for a side that does not have it.
#[derive(Debug, Serialize)]
pub struct Difference {
    pub setting: String,
    pub old: Value,
    pub new: Value,
}

#[derive(Debug, Serialize)]
pub struct Project {
    pub name: String,
    pub change: &'static str,
    pub pin: Pin,
    pub host: Vec<Difference>,
    #[serde(rename = "box")]
    pub box_: Vec<Difference>,
}

#[derive(Debug, Serialize)]
pub struct Comparison {
    pub schema: u64,
    pub projects: Vec<Project>,
}

/// Compares the builds at `old` and `new`, each a directory holding `description.json`.
pub fn compare(old: &Path, new: &Path) -> Result<Comparison, Error> {
    let old = load("old", old)?;
    let new = load("new", new)?;
    let mut projects = Vec::new();
    // The descriptions' projects are keyed by name, so this walks them sorted.
    for (name, before) in enabled(&old) {
        let Some(after) = new["projects"].get(name).filter(|p| is_enabled(p)) else {
            continue;
        };
        projects.push(project(name, before, after));
    }
    Ok(Comparison {
        schema: SCHEMA,
        projects,
    })
}

fn load(which: &'static str, build: &Path) -> Result<Value, Error> {
    let path = build.join("description.json");
    let fail = |cause: String| Error::Build { which, cause };
    let bytes = fs::read(&path).map_err(|e| fail(format!("{}: {e}", path.display())))?;
    // Validated first, so a malformed build is an error rather than a guess.
    description::parse(&path, &bytes).map_err(|e| fail(e.to_string()))?;
    serde_json::from_slice(&bytes).map_err(|e| fail(format!("{}: {e}", path.display())))
}

fn enabled(description: &Value) -> impl Iterator<Item = (&String, &Value)> {
    description["projects"]
        .as_object()
        .into_iter()
        .flatten()
        .filter(|(_, project)| is_enabled(project))
}

fn is_enabled(project: &Value) -> bool {
    project["enabled"] == Value::Bool(true)
}

fn project(name: &str, old: &Value, new: &Value) -> Project {
    let mut host = Vec::new();
    let mut box_ = Vec::new();
    for (surface, path) in FACTS {
        differ(&mut host, surface, fact(old, path), fact(new, path));
    }
    let (before, after) = (settings(old), settings(new));
    let keys: BTreeSet<&String> = before.keys().chain(after.keys()).collect();
    for key in keys {
        let group = if BOX_ONLY.contains(&key.as_str()) {
            &mut box_
        } else {
            &mut host
        };
        differ(
            group,
            key,
            before.get(key).unwrap_or(&Value::Null),
            after.get(key).unwrap_or(&Value::Null),
        );
    }
    host.sort_by(|a, b| a.setting.cmp(&b.setting));
    let pin = Pin {
        old: old["pin"].clone(),
        new: new["pin"].clone(),
    };
    let change = if pin.old != pin.new || !host.is_empty() || !box_.is_empty() {
        "changed"
    } else {
        "unchanged"
    };
    Project {
        name: name.to_string(),
        change,
        pin,
        host,
        box_,
    }
}

fn fact<'a>(project: &'a Value, path: &[&str]) -> &'a Value {
    path.iter().fold(project, |value, key| &value[*key])
}

fn settings(project: &Value) -> Map<String, Value> {
    project["settings"].as_object().cloned().unwrap_or_default()
}

fn differ(group: &mut Vec<Difference>, setting: &str, old: &Value, new: &Value) {
    if old != new {
        group.push(Difference {
            setting: setting.to_string(),
            old: old.clone(),
            new: new.clone(),
        });
    }
}

/// The machine-readable form: pretty-printed with a trailing newline.
pub fn machine(comparison: &Comparison) -> String {
    let mut text = serde_json::to_string_pretty(comparison)
        .expect("a JSON value and plain strings always serialize");
    text.push('\n');
    text
}

/// The human form: one block per Project.
pub fn human(comparison: &Comparison) -> String {
    let mut text = String::new();
    for project in &comparison.projects {
        text.push_str(&format!("{}: {}\n", project.name, project.change));
        text.push_str(&format!(
            "  pin: {} -> {}\n",
            plain(&project.pin.old),
            plain(&project.pin.new)
        ));
        for (title, group) in [("host", &project.host), ("box", &project.box_)] {
            text.push_str(&format!("  {title}:\n"));
            for difference in group {
                text.push_str(&format!(
                    "    {}: {} -> {}\n",
                    difference.setting,
                    shown(&difference.old),
                    shown(&difference.new)
                ));
            }
        }
    }
    if text.is_empty() {
        text.push_str("no Project is enabled in both builds\n");
    }
    text
}

fn plain(value: &Value) -> &str {
    value.as_str().unwrap_or("(absent)")
}

fn shown(value: &Value) -> String {
    match value {
        Value::Null => "(absent)".to_string(),
        other => other.to_string(),
    }
}
