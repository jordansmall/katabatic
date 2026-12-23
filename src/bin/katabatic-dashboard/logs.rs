//! The log files the Dashboard serves: only those an event names, at the path it gives.

use std::fs::OpenOptions;
use std::io::Read;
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

/// The log `request` names, or `None` when it is not under `/log` or no event names it.
///
/// The request is compared as received against the encoded form of each named path. It is
/// never decoded, joined or normalised: any such step could turn a request into a path no
/// event named.
pub fn serve(state_root: &Path, request: &str) -> Option<Response> {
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
    if !file.metadata().ok()?.is_file() {
        return None;
    }
    let mut body = Vec::new();
    (&file).read_to_end(&mut body).ok()?;
    Some(Response {
        status: 200,
        content_type: "text/plain; charset=utf-8",
        body,
        extra: String::new(),
    })
}
