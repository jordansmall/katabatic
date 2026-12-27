//! Secrets files: `NAME=value` lines read as data, never run as shell, and
//! `NAME_CMD=command` lines naming a command that supplies `NAME` (run by the
//! caller, never here).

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
    /// A line has no `=`, a bad name, a NUL or invalid UTF-8, or gives a name both a value and a
    /// `_CMD` command in one file (1-based).
    Malformed {
        line: usize,
    },
    /// The command on this line (1-based) exited non-zero or could not be started.
    CommandFailed {
        line: usize,
    },
    /// The command on this line printed nothing.
    CommandEmpty {
        line: usize,
    },
    /// The command on this line did not finish in time.
    CommandTimedOut {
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
            FileProblem::CommandFailed { line } => {
                write!(f, "secret command at line {line} failed")
            }
            FileProblem::CommandEmpty { line } => {
                write!(f, "secret command at line {line} printed nothing")
            }
            FileProblem::CommandTimedOut { line } => {
                write!(f, "secret command at line {line} ran out of time")
            }
        }
    }
}

impl std::error::Error for FileProblem {}

/// The parsed contents of one Secrets file.
#[derive(Default)]
pub struct Secrets(BTreeMap<String, Entry>);

enum Entry {
    Value(String),
    Command { command: String, line: usize },
}

/// Where a credential's value comes from.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Source<'a> {
    Value(&'a str),
    /// A `NAME_CMD=` line: the command and its 1-based line.
    Command {
        command: &'a str,
        line: usize,
    },
}

/// Redacts a value, so a stray `{:?}` cannot leak it. A command is not a secret.
impl fmt::Debug for Source<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Source::Value(_) => f.write_str("Value(<redacted>)"),
            Source::Command { command, line } => f
                .debug_struct("Command")
                .field("command", command)
                .field("line", line)
                .finish(),
        }
    }
}

impl Secrets {
    pub fn get(&self, name: &str) -> Option<Source<'_>> {
        self.0.get(name).map(|entry| match entry {
            Entry::Value(value) => Source::Value(value),
            Entry::Command { command, line } => Source::Command {
                command,
                line: *line,
            },
        })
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
        let line = index + 1;
        let (name, entry) = match name.strip_suffix("_CMD").filter(|stem| is_name(stem)) {
            Some(stem) => (
                stem,
                Entry::Command {
                    command: value.to_string(),
                    line,
                },
            ),
            None => (name, Entry::Value(value.to_string())),
        };
        // One name, one form per file: which of the two wins would otherwise be a guess.
        let other_form = matches!(
            (map.get(name), &entry),
            (Some(Entry::Value(_)), Entry::Command { .. })
                | (Some(Entry::Command { .. }), Entry::Value(_))
        );
        if other_form {
            return Err(malformed);
        }
        map.insert(name.to_string(), entry);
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
