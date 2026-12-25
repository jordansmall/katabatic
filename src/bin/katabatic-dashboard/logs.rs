//! The log files the Dashboard serves: only those the Events database names, at the path it gives.

use std::fs::{File, OpenOptions};
use std::io::{Read, Seek, SeekFrom};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

use crate::http::Response;
use crate::read_model::{self, Unavailable};
use crate::readable;

const PREFIX: &str = "/log";

/// The request path that serves the log an event names as `named`.
pub fn url(named: &str) -> String {
    let mut out = String::from(PREFIX);
    for byte in named.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~' | b'/') {
            out.push(byte as char);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

/// The regular file at `path`, opened for reading, and its length.
pub(crate) fn open_regular(path: &Path) -> Option<(File, u64)> {
    // O_NONBLOCK: opening a FIFO swapped in for the log would otherwise block forever.
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK | libc::O_CLOEXEC)
        .open(path)
        .ok()?;
    let metadata = file.metadata().ok()?;
    metadata.is_file().then_some((file, metadata.len()))
}

/// A parsed `Range` header value; a form not understood is `None` and the whole log is served.
enum ByteRange {
    /// `bytes=N-`
    From(u64),
    /// `bytes=-N`, with N above zero: a zero-length suffix is never satisfiable, so it is not
    /// understood and the whole log is served.
    Suffix(u64),
}

fn parse_range(value: &str) -> Option<ByteRange> {
    let value = value.trim();
    let (unit, spec) = value.split_once('=')?;
    if !unit.eq_ignore_ascii_case("bytes") {
        return None;
    }
    let (start, end) = spec.split_once('-')?;
    let digits = |s: &str| s.bytes().all(|b| b.is_ascii_digit());
    match (start, end) {
        // An all-digit start too large for u64 is still a start, past any log's length.
        (start, "") if !start.is_empty() && digits(start) => {
            Some(ByteRange::From(start.parse().unwrap_or(u64::MAX)))
        }
        ("", end) if digits(end) => match end.parse().ok()? {
            0 => None,
            n => Some(ByteRange::Suffix(n)),
        },
        _ => None,
    }
}

/// The log `request` names: `Ok(None)` when it is not under `/log` or the database names no such
/// log, and `Err` when there is no database to ask, so nothing is served.
///
/// The request is compared as received against the encoded form of each named path. It is
/// never decoded, joined or normalised: any such step could turn a request into a path the
/// database never named.
///
/// `readable` asks for the rows of a satisfiable range instead of its bytes; it changes nothing
/// without a range this understands, and never which log is served.
pub fn serve(
    state_root: &Path,
    request: &str,
    range: Option<&str>,
    readable: bool,
) -> Result<Option<Response>, Unavailable> {
    if !request
        .strip_prefix(PREFIX)
        .is_some_and(|rest| rest.starts_with('/'))
    {
        return Ok(None);
    }
    let named = read_model::open(state_root)?
        .named_logs()?
        .into_iter()
        .find(|named| url(named) == request);
    Ok(named.and_then(|named| read(&named, range, readable)))
}

/// The named log at `named`, whole or in the range asked for; `None` when it is not a regular
/// file that can be read.
fn read(named: &str, range: Option<&str>, readable: bool) -> Option<Response> {
    let path = PathBuf::from(named);
    let (file, length) = open_regular(&path)?;
    let content_type = "text/plain; charset=utf-8";
    let Some(range) = range.and_then(parse_range) else {
        let mut body = Vec::new();
        (&file).read_to_end(&mut body).ok()?;
        return Some(Response {
            status: 200,
            content_type,
            content_range: None,
            headers: Vec::new(),
            body,
        });
    };
    let (mut start, suffix) = match range {
        ByteRange::From(start) => (start, false),
        ByteRange::Suffix(n) => (length.saturating_sub(n), true),
    };
    let unsatisfiable = || {
        Some(Response {
            status: 416,
            content_type,
            content_range: Some(format!("bytes */{length}")),
            headers: Vec::new(),
            body: Vec::new(),
        })
    };
    if start >= length {
        return unsatisfiable();
    }
    let mut body = Vec::new();
    let mut file = &file;
    file.seek(SeekFrom::Start(start)).ok()?;
    // Bounded by the length the Content-Range reports, in case the log grows meanwhile.
    file.take(length - start).read_to_end(&mut body).ok()?;
    if readable {
        if suffix && start > 0 {
            // A suffix cut mid-file starts inside a line, as the server's own tail does.
            let Some(first) = body.iter().position(|&byte| byte == b'\n') else {
                return unsatisfiable();
            };
            body.drain(..=first);
            start += first as u64 + 1;
        }
        // The rows end at the last whole line, so the next request starts on a line boundary.
        // No whole line yet is a deliberate 416: an empty 206 could state no Content-Range.
        let Some(last) = body.iter().rposition(|&byte| byte == b'\n') else {
            return unsatisfiable();
        };
        let end = start + last as u64;
        let text = String::from_utf8_lossy(&body[..=last]);
        return Some(Response {
            status: 206,
            content_type: "text/html; charset=utf-8",
            content_range: Some(format!("bytes {start}-{end}/{length}")),
            headers: Vec::new(),
            body: readable::items(&readable::all_rows(&text)).into_bytes(),
        });
    }
    Some(Response {
        status: 206,
        content_type,
        content_range: Some(format!("bytes {start}-{}/{length}", length - 1)),
        headers: Vec::new(),
        body,
    })
}
