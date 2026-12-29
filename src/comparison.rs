//! `katabatic compare`: what changes for each Project between two builds, read from their
//! descriptions alone. Fetches and evaluates nothing, takes no lock and writes nothing.

use std::collections::{BTreeMap, BTreeSet};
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
    ("optionalCredentials", &["optionalCredentials"]),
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
pub struct Pair {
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

/// A Consumer setting Katabatic ignores, as the build records it.
#[derive(Debug, Serialize)]
pub struct IgnoredSetting {
    pub setting: String,
    #[serde(rename = "notRun")]
    pub not_run: bool,
}

#[derive(Debug, Serialize)]
pub struct Project {
    pub name: String,
    pub change: &'static str,
    pub enabled: Pair,
    pub pin: Pair,
    #[serde(rename = "consumerSpindriftVersion")]
    pub consumer_spindrift_version: Pair,
    pub host: Vec<Difference>,
    #[serde(rename = "box")]
    pub box_: Vec<Difference>,
    /// Only on a Project that is newly enabled.
    #[serde(rename = "ignoredSettings", skip_serializing_if = "Option::is_none")]
    pub ignored_settings: Option<Vec<IgnoredSetting>>,
}

#[derive(Debug, Serialize)]
pub struct Katabatic {
    #[serde(rename = "spindriftVersion")]
    pub spindrift_version: Pair,
    pub revision: Pair,
}

#[derive(Debug, Serialize)]
pub struct Comparison {
    pub schema: u64,
    #[serde(rename = "earlierBuild")]
    pub earlier_build: bool,
    pub katabatic: Katabatic,
    pub host: Vec<Difference>,
    pub projects: Vec<Project>,
}

/// Compares the builds at `old` and `new`, each a directory holding `description.json`. With no
/// `old` there is no earlier build: it reads as an empty description, so everything in `new` is new.
pub fn compare(old: Option<&Path>, new: &Path) -> Result<Comparison, Error> {
    let earlier_build = old.is_some();
    let old = match old {
        Some(build) => load("old", build)?,
        None => Value::Null,
    };
    let new = load("new", new)?;
    let mut projects = Vec::new();
    let names: BTreeSet<&String> = names(&old).chain(names(&new)).collect();
    for name in names {
        projects.push(project(
            name,
            old["projects"].get(name),
            new["projects"].get(name),
        ));
    }
    Ok(Comparison {
        schema: SCHEMA,
        earlier_build,
        katabatic: Katabatic {
            spindrift_version: pair(&old["spindriftVersion"], &new["spindriftVersion"]),
            revision: pair(&old["revision"], &new["revision"]),
        },
        host: host(&old["host"], &new["host"], !earlier_build),
        projects,
    })
}

/// Host settings the description leaves out when they are `null`; they still count as settings,
/// so a missing one reads as `null` rather than as nothing to list.
const OMITTED_WHEN_NULL: [&str; 1] = ["secretsFile"];

/// The host settings that differ between two descriptions' `host` objects, or every one when `all`.
fn host(old: &Value, new: &Value, all: bool) -> Vec<Difference> {
    let (before, after) = (leaves(old), leaves(new));
    let omitted = OMITTED_WHEN_NULL.map(String::from);
    let paths: BTreeSet<&String> = before.keys().chain(after.keys()).chain(&omitted).collect();
    let mut found = Vec::new();
    let absent = Value::Null;
    for path in paths {
        let (old, new) = (before.get(path).copied(), after.get(path).copied());
        differ(
            &mut found,
            path,
            old.unwrap_or(&absent),
            new.unwrap_or(&absent),
            all,
        );
    }
    found
}

/// Each leaf of a `host` object by dotted path. Arrays and scalars are leaves, and so is
/// `programLocations`, whose keys are store paths rather than option names.
fn leaves(host: &Value) -> BTreeMap<String, &Value> {
    fn walk<'a>(prefix: &str, value: &'a Value, into: &mut BTreeMap<String, &'a Value>) {
        match value {
            Value::Object(members) if prefix != "programLocations" => {
                for (key, member) in members {
                    let path = if prefix.is_empty() {
                        key.clone()
                    } else {
                        format!("{prefix}.{key}")
                    };
                    walk(&path, member, into);
                }
            }
            Value::Null if prefix.is_empty() => {}
            _ => {
                into.insert(prefix.to_string(), value);
            }
        }
    }
    let mut into = BTreeMap::new();
    walk("", host, &mut into);
    into
}

fn load(which: &'static str, build: &Path) -> Result<Value, Error> {
    let path = build.join("description.json");
    let fail = |cause: String| Error::Build { which, cause };
    let bytes = fs::read(&path).map_err(|e| fail(format!("{}: {e}", path.display())))?;
    // Validated first, so a malformed build is an error rather than a guess.
    description::parse(&path, &bytes).map_err(|e| fail(e.to_string()))?;
    serde_json::from_slice(&bytes).map_err(|e| fail(format!("{}: {e}", path.display())))
}

fn names(description: &Value) -> impl Iterator<Item = &String> {
    description["projects"]
        .as_object()
        .into_iter()
        .flat_map(|projects| projects.keys())
}

fn is_enabled(project: &Value) -> bool {
    project["enabled"] == Value::Bool(true)
}

fn project(name: &str, old: Option<&Value>, new: Option<&Value>) -> Project {
    let (old_on, new_on) = (old.filter(|p| is_enabled(p)), new.filter(|p| is_enabled(p)));
    let absent = Value::Null;
    let (old_entry, new_entry) = (old.unwrap_or(&absent), new.unwrap_or(&absent));
    let (mut host, box_) = match new_on {
        // Nothing of a Project that is gone or disabled will run.
        None => (Vec::new(), Vec::new()),
        // Newly enabled: every setting is listed, even one whose value is null.
        Some(after) => differences(old_on.unwrap_or(&absent), after, old_on.is_none()),
    };
    host.sort_by(|a, b| a.setting.cmp(&b.setting));
    let pin = pair(&old_entry["pin"], &new_entry["pin"]);
    let change = if old_on.is_some() && new_on.is_some() {
        if pin.old != pin.new || !host.is_empty() || !box_.is_empty() {
            "changed"
        } else {
            "unchanged"
        }
    } else if old.is_none() {
        "added"
    } else if new.is_none() {
        "removed"
    } else if new_on.is_some() {
        "enabled"
    } else if old_on.is_some() {
        "disabled"
    } else {
        "unchanged"
    };
    let ignored_settings = (new_on.is_some() && old_on.is_none()).then(|| ignored(new_entry));
    Project {
        name: name.to_string(),
        change,
        enabled: pair(&old_entry["enabled"], &new_entry["enabled"]),
        pin,
        consumer_spindrift_version: pair(
            &old_entry["consumerSpindriftVersion"],
            &new_entry["consumerSpindriftVersion"],
        ),
        host,
        box_,
        ignored_settings,
    }
}

/// The host and Box differences between two enabled Projects, or every setting when `all`.
fn differences(old: &Value, new: &Value, all: bool) -> (Vec<Difference>, Vec<Difference>) {
    let mut host = Vec::new();
    let mut box_ = Vec::new();
    for (surface, path) in FACTS {
        differ(&mut host, surface, fact(old, path), fact(new, path), all);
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
            all,
        );
    }
    (host, box_)
}

fn ignored(project: &Value) -> Vec<IgnoredSetting> {
    let mut found: Vec<IgnoredSetting> = project["ignoredSettings"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|entry| IgnoredSetting {
            setting: entry["setting"].as_str().unwrap_or_default().to_string(),
            not_run: entry["notRun"] == Value::Bool(true),
        })
        .collect();
    found.sort_by(|a, b| a.setting.cmp(&b.setting));
    found
}

fn pair(old: &Value, new: &Value) -> Pair {
    Pair {
        old: old.clone(),
        new: new.clone(),
    }
}

fn fact<'a>(project: &'a Value, path: &[&str]) -> &'a Value {
    path.iter().fold(project, |value, key| &value[*key])
}

fn settings(project: &Value) -> Map<String, Value> {
    project["settings"].as_object().cloned().unwrap_or_default()
}

fn differ(group: &mut Vec<Difference>, setting: &str, old: &Value, new: &Value, all: bool) {
    if all || old != new {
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

/// The human form: a header for the build as a whole, then one block per Project.
pub fn human(comparison: &Comparison) -> String {
    let mut text = format!(
        "earlier build: {}\n",
        if comparison.earlier_build {
            "yes"
        } else {
            "none"
        }
    );
    for (title, pair) in [
        (
            "katabatic spindrift version",
            &comparison.katabatic.spindrift_version,
        ),
        ("katabatic revision", &comparison.katabatic.revision),
    ] {
        text.push_str(&format!(
            "{title}: {} -> {}\n",
            plain(&pair.old),
            plain(&pair.new)
        ));
    }
    text.push_str("host:\n");
    push_differences(&mut text, "  ", &comparison.host);
    for project in &comparison.projects {
        text.push_str(&format!("{}: {}\n", project.name, project.change));
        for (title, pair) in [
            ("enabled", &project.enabled),
            ("pin", &project.pin),
            (
                "consumer spindrift version",
                &project.consumer_spindrift_version,
            ),
        ] {
            text.push_str(&format!(
                "  {title}: {} -> {}\n",
                bare(&pair.old),
                bare(&pair.new)
            ));
        }
        for (title, group) in [("host", &project.host), ("box", &project.box_)] {
            text.push_str(&format!("  {title}:\n"));
            push_differences(&mut text, "    ", group);
        }
        if let Some(ignored) = &project.ignored_settings {
            text.push_str("  ignored settings:\n");
            for setting in ignored {
                text.push_str(&format!(
                    "    {}{}\n",
                    setting.setting,
                    if setting.not_run { " (not run)" } else { "" }
                ));
            }
        }
    }
    if comparison.projects.is_empty() {
        text.push_str("no Project in either build\n");
    }
    text
}

fn push_differences(text: &mut String, indent: &str, group: &[Difference]) {
    for difference in group {
        text.push_str(&format!(
            "{indent}{}: {} -> {}\n",
            difference.setting,
            shown(&difference.old),
            shown(&difference.new)
        ));
    }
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

/// Like `shown`, but a string without its quotes.
fn bare(value: &Value) -> String {
    value.as_str().map_or_else(|| shown(value), str::to_string)
}
