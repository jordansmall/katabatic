//! `katabatic status`: reads the status file and reports it, taking no lock and writing nothing.

use std::fmt;
use std::fs;
use std::io;
use std::path::Path;
use std::time::SystemTime;

use serde::Serialize;
use serde_json::Value;

use crate::events::parse_rfc3339;
use crate::status;

/// The machine-readable form's own format marker, independent of the status file's.
pub const SCHEMA: u64 = 1;

#[derive(Debug)]
pub enum Error {
    /// There is no status file at this path.
    Missing(String),
    Read(String, io::Error),
    /// The State root lock could not be probed.
    Probe(io::Error),
    /// The file is not a status document this command understands.
    Malformed(String),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Missing(path) => write!(f, "no status file at {path}"),
            Error::Read(path, e) => write!(f, "cannot read the status file {path}: {e}"),
            Error::Probe(e) => write!(f, "cannot tell whether a Katabatic is running: {e}"),
            Error::Malformed(why) => write!(f, "{why}"),
        }
    }
}

impl std::error::Error for Error {}

/// The status file of `state_root`, parsed.
pub fn read(state_root: &Path) -> Result<Value, Error> {
    let path = status::path(state_root);
    let shown = path.display().to_string();
    let text = fs::read_to_string(&path).map_err(|e| match e.kind() {
        io::ErrorKind::NotFound => Error::Missing(shown.clone()),
        _ => Error::Read(shown.clone(), e),
    })?;
    serde_json::from_str(&text)
        .map_err(|e| Error::Malformed(format!("the status file {shown} is not JSON: {e}")))
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Machine<'a> {
    schema: u64,
    running: bool,
    age_seconds: u64,
    status: &'a Value,
}

/// The machine-readable form: the status file's document unchanged, plus whether a Katabatic
/// holds the State root lock and how long before `now` the document was written.
pub fn machine(document: &Value, now: SystemTime, running: bool) -> Result<String, Error> {
    if document.get("schema").and_then(Value::as_u64).is_none() {
        return Err(Error::Malformed(
            "the status file has no integer \"schema\"".to_string(),
        ));
    }
    let at = document
        .get("at")
        .and_then(Value::as_str)
        .and_then(parse_rfc3339)
        .ok_or_else(|| {
            Error::Malformed("the status file has no \"at\" time in RFC 3339 form".to_string())
        })?;
    // A status written in the future (a clock set back) is as fresh as one can be.
    let age_seconds = now.duration_since(at).map_or(0, |age| age.as_secs());
    let mut text = serde_json::to_string_pretty(&Machine {
        schema: SCHEMA,
        running,
        age_seconds,
        status: document,
    })
    .map_err(|e| Error::Malformed(e.to_string()))?;
    text.push('\n');
    Ok(text)
}
