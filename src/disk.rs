//! `katabatic disk`: what a State root takes up on disk, taking no lock and writing nothing.

use std::fmt;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use serde::Serialize;

use crate::description::Description;

/// The machine-readable form's own format marker.
pub const SCHEMA: u64 = 1;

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
    events_bytes: u64,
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

/// The machine-readable report of `state_root` against the Projects of `description`, enabled or
/// disabled. Sizes are apparent bytes of regular files; symlinks are never followed.
pub fn machine(description: &Description, state_root: &Path) -> Result<String, Error> {
    match fs::metadata(state_root) {
        Ok(meta) if meta.is_dir() => {}
        Ok(_) => return Err(Error::Missing(state_root.to_path_buf())),
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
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

    let projects_dir = state_root.join("projects");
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

    let mut text = serde_json::to_string_pretty(&Report {
        schema: SCHEMA,
        projects,
        events_bytes: size(&state_root.join("events"))?,
        leftovers,
    })
    .expect("names and integers always serialize");
    text.push('\n');
    Ok(text)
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
