//! Removing the old files Katabatic leaves in the State root: Child and kept-output logs of its
//! Projects, and Events files. Takes the time from the caller so it is a function of the files.

use std::ffi::OsString;
use std::io;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use crate::child_record;
use crate::description::Description;

/// What to remove: an age past which each kind goes, `None` leaving that kind alone.
pub struct Removal {
    pub logs: Option<Duration>,
    pub events: Option<Duration>,
    /// Children that ended longer ago are removed from the Events database, by the events Writer
    /// when a UTC day turns over.
    pub children: Option<Duration>,
    /// The Projects whose directories under `projects/` may be cleared of logs.
    pub projects: Vec<String>,
}

impl Removal {
    /// The Projects are every one in the description, disabled or not: a disabled Project's old
    /// logs are still in its directory.
    pub fn of(description: &Description) -> Self {
        let settings = &description.host_settings;
        Removal {
            logs: settings.log_removal_age,
            events: settings.events_removal_age,
            children: settings.children_removal_age,
            projects: description
                .projects
                .iter()
                .map(|p| p.name.clone())
                .chain(description.disabled.iter().cloned())
                .collect(),
        }
    }
}

/// The name prefixes of the logs Katabatic writes into a Project's state directory.
const LOG_PREFIXES: [&str; 5] = [
    "katabatic-child-",
    "katabatic-demand-",
    "katabatic-late-merge-sweep-",
    "katabatic-box-build-",
    "katabatic-runtime-check-",
];

/// Removes, as of `now`, what `removal` enables. Returns each file that could not be removed with
/// its error, for the caller to report.
pub fn run(state_root: &Path, now: SystemTime, removal: &Removal) -> Vec<(PathBuf, io::Error)> {
    let mut failed = Vec::new();
    // A running Child still writes its log, however long ago it was last written to. A record that
    // cannot be read may be a running Child's, so then no log can be known old and none is removed.
    if let Some(age) = removal.logs
        && child_record::check(state_root).is_empty()
    {
        let live: Vec<(String, OsString)> = child_record::read_all(state_root)
            .into_iter()
            .filter_map(|(_, record)| Some((record.project, record.log.file_name()?.to_owned())))
            .collect();
        for project in &removal.projects {
            let dir = state_root.join("projects").join(project);
            remove_old(&dir, now, age, &mut failed, |name| {
                name.ends_with(".log")
                    && LOG_PREFIXES.iter().any(|p| name.starts_with(p))
                    && !live.iter().any(|(p, log)| p == project && log == name)
            });
        }
    }
    if let Some(age) = removal.events {
        remove_old(
            &state_root.join("events"),
            now,
            age,
            &mut failed,
            is_day_file,
        );
    }
    failed
}

/// An Events file's name, `YYYY-MM-DD.jsonl`, as the Writer makes it.
fn is_day_file(name: &str) -> bool {
    name.strip_suffix(".jsonl").is_some_and(|date| {
        date.len() == 10
            && date.bytes().enumerate().all(|(i, b)| match i {
                4 | 7 => b == b'-',
                _ => b.is_ascii_digit(),
            })
    })
}

/// Removes the regular files of `dir` that `wanted` accepts by name and that were last modified
/// more than `age` before `now`. A file modified in the future is not old. Symlinks are not
/// followed, so a link is never removed nor read through.
fn remove_old(
    dir: &Path,
    now: SystemTime,
    age: Duration,
    failed: &mut Vec<(PathBuf, io::Error)>,
    wanted: impl Fn(&str) -> bool,
) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if !entry.file_name().to_str().is_some_and(&wanted) {
            continue;
        }
        let Ok(meta) = std::fs::symlink_metadata(&path) else {
            continue;
        };
        let old = meta
            .modified()
            .ok()
            .and_then(|modified| now.duration_since(modified).ok())
            .is_some_and(|elapsed| elapsed > age);
        if meta.is_file()
            && old
            && let Err(e) = std::fs::remove_file(&path)
            && e.kind() != io::ErrorKind::NotFound
        {
            failed.push((path, e));
        }
    }
}
