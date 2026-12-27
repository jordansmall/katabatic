//! `katabatic disk`: what a State root takes up on disk, taking no lock and writing nothing.

use std::fmt;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use serde::Serialize;

use crate::description::Description;
use crate::events_database;
use crate::state_root;
use crate::status_command::escape_controls;

/// The machine-readable form's own format marker.
pub const SCHEMA: u64 = 2;

/// The prefix of the names Katabatic gives its own files in a Project's state directory;
/// everything else there is spindrift's.
const KATABATIC_PREFIX: &str = "katabatic-";

#[derive(Debug)]
pub enum Error {
    /// There is no State root at this path.
    Missing(PathBuf),
    Read(PathBuf, io::Error),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Missing(path) => write!(f, "no State root at {}", path.display()),
            Error::Read(path, e) => write!(f, "cannot measure {}: {e}", path.display()),
        }
    }
}

impl std::error::Error for Error {}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Report {
    schema: u64,
    projects: Vec<ProjectUse>,
    #[serde(skip_serializing_if = "Option::is_none")]
    events_database_bytes: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    events_bytes: Option<u64>,
    leftovers: Vec<Leftover>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ProjectUse {
    name: String,
    katabatic_bytes: u64,
    spindrift_bytes: u64,
}

#[derive(Serialize)]
struct Leftover {
    name: String,
    bytes: u64,
}

/// Measures `state_root` against the Projects of `description`, enabled or disabled. Sizes are
/// apparent bytes of regular files; symlinks are never followed.
fn measure(description: &Description, state_root: &Path) -> Result<Report, Error> {
    match fs::metadata(state_root) {
        Ok(meta) if meta.is_dir() => {}
        Ok(_) => return Err(Error::Missing(state_root.to_path_buf())),
        Err(e)
            if matches!(
                e.kind(),
                io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
            ) =>
        {
            return Err(Error::Missing(state_root.to_path_buf()));
        }
        Err(e) => return Err(Error::Read(state_root.to_path_buf(), e)),
    }
    let mut names: Vec<&str> = description
        .projects
        .iter()
        .map(|p| p.name.as_str())
        .chain(description.disabled.iter().map(String::as_str))
        .collect();
    names.sort_unstable();

    let projects_dir = state_root::projects(state_root);
    let mut projects = Vec::new();
    for name in &names {
        let (katabatic_bytes, spindrift_bytes) = split(&projects_dir.join(name))?;
        projects.push(ProjectUse {
            name: (*name).to_string(),
            katabatic_bytes,
            spindrift_bytes,
        });
    }

    let mut leftovers = Vec::new();
    for entry in entries(&projects_dir)? {
        let name = entry.file_name().to_string_lossy().into_owned();
        let is_dir = entry.file_type().is_ok_and(|t| t.is_dir());
        if is_dir && !names.contains(&name.as_str()) {
            let bytes = size(&entry.path())?;
            leftovers.push(Leftover { name, bytes });
        }
    }
    leftovers.sort_by(|a, b| a.name.cmp(&b.name));

    Ok(Report {
        schema: SCHEMA,
        projects,
        events_database_bytes: database_size(state_root)?,
        events_bytes: present_size(&state_root.join("events"))?,
        leftovers,
    })
}

/// The machine-readable report.
pub fn machine(description: &Description, state_root: &Path) -> Result<String, Error> {
    let mut text = serde_json::to_string_pretty(&measure(description, state_root)?)
        .expect("names and integers always serialize");
    text.push('\n');
    Ok(text)
}

/// The same measurement for an operator. Names are data from disk, so every line is escaped.
pub fn human(description: &Description, state_root: &Path) -> Result<String, Error> {
    let report = measure(description, state_root)?;
    let mut lines = vec!["Projects".to_string()];
    for p in &report.projects {
        lines.push(format!(
            "  {}: Katabatic {}, spindrift {}",
            p.name,
            readable(p.katabatic_bytes),
            readable(p.spindrift_bytes)
        ));
    }
    if let Some(bytes) = report.events_database_bytes {
        lines.push(format!("Events database: {}", readable(bytes)));
    }
    if let Some(bytes) = report.events_bytes {
        lines.push(format!("Events files: {}", readable(bytes)));
    }
    if !report.leftovers.is_empty() {
        lines.push("Leftovers".to_string());
        for l in &report.leftovers {
            lines.push(format!(
                "  {} (matches no Project): {}",
                l.name,
                readable(l.bytes)
            ));
        }
    }
    let lines: Vec<String> = lines.iter().map(|l| escape_controls(l)).collect();
    Ok(lines.join("\n") + "\n")
}

/// Whole bytes below 1 KiB, else one decimal in the largest unit that keeps the number under 1024.
fn readable(bytes: u64) -> String {
    const UNITS: [&str; 4] = ["KiB", "MiB", "GiB", "TiB"];
    if bytes < 1024 {
        return format!("{bytes} B");
    }
    let mut value = bytes as f64 / 1024.0;
    let mut unit = 0;
    // At or above 1023.95, `{:.1}` would print "1024.0", so move up a unit instead.
    while value >= 1023.95 && unit + 1 < UNITS.len() {
        value /= 1024.0;
        unit += 1;
    }
    format!("{value:.1} {}", UNITS[unit])
}

/// Katabatic's and everything else's bytes in a Project's state directory.
fn split(dir: &Path) -> Result<(u64, u64), Error> {
    let (mut katabatic, mut other) = (0, 0);
    for entry in entries(dir)? {
        let bytes = size(&entry.path())?;
        if entry
            .file_name()
            .to_string_lossy()
            .starts_with(KATABATIC_PREFIX)
        {
            katabatic += bytes;
        } else {
            other += bytes;
        }
    }
    Ok((katabatic, other))
}

/// The entries of a directory; none when it is missing or not a directory.
fn entries(dir: &Path) -> Result<Vec<fs::DirEntry>, Error> {
    match fs::read_dir(dir) {
        Ok(read) => read
            .collect::<Result<_, _>>()
            .map_err(|e| Error::Read(dir.to_path_buf(), e)),
        Err(e)
            if matches!(
                e.kind(),
                io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
            ) =>
        {
            Ok(Vec::new())
        }
        Err(e) => Err(Error::Read(dir.to_path_buf(), e)),
    }
}

/// The Events database plus the files SQLite keeps beside it. The write-ahead log holds
/// committed rows the main file does not yet, so it belongs in the size. Only regular files count,
/// so a directory or symlink under one of these names is no database; `None` when none exists.
fn database_size(state_root: &Path) -> Result<Option<u64>, Error> {
    let mut found = false;
    let mut total = 0;
    for suffix in ["", "-wal", "-shm", "-journal"] {
        let path = state_root.join(format!("{}{suffix}", events_database::FILE_NAME));
        match fs::symlink_metadata(&path) {
            Ok(metadata) if metadata.is_file() => {
                found = true;
                total += metadata.len();
            }
            Ok(_) => {}
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(Error::Read(path, e)),
        }
    }
    Ok(found.then_some(total))
}

/// `size` of whatever exists at `path`, even a non-directory; `None` when nothing does.
fn present_size(path: &Path) -> Result<Option<u64>, Error> {
    match fs::symlink_metadata(path) {
        Ok(_) => size(path).map(Some),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(Error::Read(path.to_path_buf(), e)),
    }
}

/// The apparent bytes of the regular files at or under `path`. A symlink counts for nothing and
/// is not followed; what vanishes mid-walk counts for nothing either.
fn size(path: &Path) -> Result<u64, Error> {
    let metadata = match fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(0),
        Err(e) => return Err(Error::Read(path.to_path_buf(), e)),
    };
    if metadata.is_file() {
        return Ok(metadata.len());
    }
    if !metadata.is_dir() {
        return Ok(0);
    }
    let mut total = 0;
    for entry in entries(path)? {
        total += size(&entry.path())?;
    }
    Ok(total)
}
