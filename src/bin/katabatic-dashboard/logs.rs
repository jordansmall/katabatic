//! The log files the Dashboard serves: only those an event names, at the path it gives.

use std::fs::OpenOptions;
use std::io::{Read, Seek, SeekFrom};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

use crate::events;
use crate::http::Response;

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

/// A parsed `Range` header value; a form not understood is `None` and the whole log is served.
enum ByteRange {
    /// `bytes=N-`
    From(u64),
}

fn parse_range(value: &str) -> Option<ByteRange> {
    let spec = value.trim().strip_prefix("bytes=")?;
    let (start, end) = spec.split_once('-')?;
    if !end.is_empty() || !start.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    start.parse().ok().map(ByteRange::From)
}

/// The log `request` names, or `None` when it is not under `/log` or no event names it.
///
/// The request is compared as received against the encoded form of each named path. It is
/// never decoded, joined or normalised: any such step could turn a request into a path no
/// event named.
pub fn serve(state_root: &Path, request: &str, range: Option<&str>) -> Option<Response> {
    if !request.starts_with(PREFIX) {
        return None;
    }
    let named = events::named_logs(state_root)
        .into_iter()
        .find(|named| url(named) == request)?;
    let path = PathBuf::from(named);
    // O_NONBLOCK: opening a FIFO swapped in for the log would otherwise block forever.
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK | libc::O_CLOEXEC)
        .open(&path)
        .ok()?;
    let metadata = file.metadata().ok()?;
    if !metadata.is_file() {
        return None;
    }
    let length = metadata.len();
    let content_type = "text/plain; charset=utf-8";
    let Some(ByteRange::From(start)) = range.and_then(parse_range) else {
        let mut body = Vec::new();
        (&file).read_to_end(&mut body).ok()?;
        return Some(Response {
            status: 200,
            content_type,
            content_range: None,
            body,
        });
    };
    if start >= length {
        return Some(Response {
            status: 416,
            content_type,
            content_range: Some(format!("bytes */{length}")),
            body: Vec::new(),
        });
    }
    let mut body = Vec::new();
    let mut file = &file;
    file.seek(SeekFrom::Start(start)).ok()?;
    // Bounded by the length the Content-Range reports, in case the log grows meanwhile.
    file.take(length - start).read_to_end(&mut body).ok()?;
    Some(Response {
        status: 206,
        content_type,
        content_range: Some(format!("bytes {start}-{}/{length}", length - 1)),
        body,
    })
}
