//! Secrets files: `NAME=value` lines read as data, never run as shell.

use std::collections::BTreeMap;
use std::fmt;
use std::fs::OpenOptions;
use std::io::{self, Read};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::Path;

/// Why a Secrets file cannot be used. Carries no value and no line text,
/// only a line number, so it is safe to log or report.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FileProblem {
    Absent,
    /// Could not be opened or read, or is not a regular file.
    Unreadable,
    /// Its mode has the "other" read bit set.
    ReadableByOther,
    /// A line has no `=`, a bad name, a NUL or invalid UTF-8 (1-based).
    Malformed {
        line: usize,
    },
}

impl fmt::Display for FileProblem {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            FileProblem::Absent => write!(f, "secrets file is absent"),
            FileProblem::Unreadable => write!(f, "secrets file is unreadable"),
            FileProblem::ReadableByOther => write!(f, "secrets file is readable by other"),
            FileProblem::Malformed { line } => {
                write!(f, "secrets file is malformed at line {line}")
            }
        }
    }
}

impl std::error::Error for FileProblem {}

/// The parsed contents of one Secrets file.
#[derive(Default)]
pub struct Secrets(BTreeMap<String, String>);

impl Secrets {
    pub fn get(&self, name: &str) -> Option<&str> {
        self.0.get(name).map(String::as_str)
    }
}

/// Prints names only, so a stray `{:?}` cannot leak a value.
impl fmt::Debug for Secrets {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_list().entries(self.0.keys()).finish()
    }
}

/// Reads and parses the file afresh; nothing is cached between calls.
pub fn read(path: &Path) -> Result<Secrets, FileProblem> {
    // NONBLOCK: opening a FIFO at the path must not hang waiting for a writer.
    let mut file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK | libc::O_CLOEXEC)
        .open(path)
        .map_err(|e| match e.kind() {
            io::ErrorKind::NotFound => FileProblem::Absent,
            _ => FileProblem::Unreadable,
        })?;
    // Checked on the opened file, not the path, so it cannot be swapped in between.
    let meta = file.metadata().map_err(|_| FileProblem::Unreadable)?;
    if !meta.is_file() {
        return Err(FileProblem::Unreadable);
    }
    if meta.mode() & 0o004 != 0 {
        return Err(FileProblem::ReadableByOther);
    }
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes)
        .map_err(|_| FileProblem::Unreadable)?;
    parse(&bytes)
}

fn parse(bytes: &[u8]) -> Result<Secrets, FileProblem> {
    let mut map = BTreeMap::new();
    for (index, raw) in bytes.split(|&b| b == b'\n').enumerate() {
        let malformed = FileProblem::Malformed { line: index + 1 };
        let line = std::str::from_utf8(raw).map_err(|_| malformed)?;
        if line.contains('\0') {
            return Err(malformed);
        }
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let (name, value) = line.split_once('=').ok_or(malformed)?;
        if !is_name(name) {
            return Err(malformed);
        }
        map.insert(name.to_string(), value.to_string());
    }
    Ok(Secrets(map))
}

pub(crate) fn is_name(name: &str) -> bool {
    let mut chars = name.chars();
    chars
        .next()
        .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}
