//! The log files the Dashboard serves: only those the Events database names, at the path it gives.

use std::fs::{self, File, OpenOptions};
use std::io::{ErrorKind, Read, Seek, SeekFrom};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use katabatic::read_model::{Child, unix_seconds};

use crate::http::Response;
use crate::markup::{escape, is_plain};
use crate::parts;
use crate::query::Query;
use crate::read_model::{self, Unavailable};
use crate::readable;

const PREFIX: &str = "/log";

/// How much of a log's end is read to see whether it reads as rows.
pub(crate) const READABLE_WINDOW: u64 = 64 * 1024;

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

/// The last `window` bytes of the file at `path`, as text, from the first whole line in them.
/// A cut window with no line break holds only part of one line: `keep_unbroken` keeps it, else
/// the text is empty.
pub(crate) fn tail(path: &str, window: u64, keep_unbroken: bool) -> Option<String> {
    let (mut file, length) = open_regular(Path::new(path))?;
    let start = length.saturating_sub(window);
    file.seek(SeekFrom::Start(start)).ok()?;
    let mut bytes = Vec::new();
    file.take(window).read_to_end(&mut bytes).ok()?;
    if start > 0 {
        // A window cut mid-file starts inside a line.
        match bytes.iter().position(|&b| b == b'\n') {
            Some(i) => {
                bytes.drain(..=i);
            }
            None if !keep_unbroken => bytes.clear(),
            None => {}
        }
    }
    Some(String::from_utf8_lossy(&bytes).into_owned())
}

/// The escaped link that opens `child`, when it has a plain identity to name it by. The id is
/// raw, as `open` is compared as received. A newly opened Child starts on its Child log, so
/// `tab` is dropped.
pub(crate) fn open_href(child: &Child, query: &Query) -> Option<String> {
    let id = child.id.as_deref().filter(|id| is_plain(id))?;
    let href = format!("/{}", query.without("tab").with("open", Some(id)));
    Some(escape(&href))
}

/// The escaped link back to the page with no Child open: `open` and `tab` dropped, everything
/// else kept.
pub(crate) fn close_href(query: &Query) -> String {
    let href = format!("/{}", query.without("tab").with("open", None));
    escape(&href)
}

/// Whether `open` is the identity of `child`, compared as received.
pub(crate) fn is_open(child: &Child, query: &Query) -> bool {
    query
        .get("open")
        .is_some_and(|open| child.id.as_deref() == Some(open))
}

/// The open Child's logs: a tab for its Child log and one per Pass log, then the selected log.
/// The tabs and view toggle link to `page` (a path, as received) with the query kept; `close`
/// adds a link that closes the Child, which only the Ledger's and History's open Child have.
pub(crate) fn open_logs(
    found: &Child,
    query: &Query,
    removal_days: Option<u64>,
    now: SystemTime,
    page: &str,
    close: bool,
) -> String {
    let child_log = if found.child_log.is_some() {
        "Child log"
    } else {
        "Child log (none)"
    };
    // A tab that is not plain digits, or names no tab of this Child, is the Child log.
    let selected = query
        .get("tab")
        .filter(|tab| tab.bytes().all(|b| b.is_ascii_digit()))
        .and_then(|tab| tab.parse::<usize>().ok())
        .filter(|&tab| tab <= found.pass_logs.len())
        .unwrap_or(0);
    let labels = std::iter::once(child_log.to_string())
        .chain((1..=found.pass_logs.len()).map(|n| format!("Pass log {n}")));
    let tabs: String = labels
        .enumerate()
        .map(|(n, label)| {
            let href = format!("{page}{}", query.with("tab", Some(&n.to_string())));
            let current = if n == selected {
                " aria-current=\"page\""
            } else {
                ""
            };
            format!(
                "<li><a href=\"{}\"{current}>{label}</a></li>\n",
                escape(&href)
            )
        })
        .collect();
    let (path, removable_at) = match selected {
        0 => (found.child_log.as_deref(), found.child_log_at.as_deref()),
        n => (Some(found.pass_logs[n - 1].as_str()), None),
    };
    let raw = query.get("log") == Some("raw");
    // Offered when any shown line is a JSON object, even if every such line is dropped.
    let mut toggle = String::new();
    let body = match path {
        None => "<p>none</p>".to_string(),
        Some(path) => match log_state(path, removable_at, removal_days, now) {
            LogState::Pruned => "<p><span class=\"pruned\">pruned</span></p>".into(),
            LogState::Missing => "<p><span class=\"missing\">missing</span></p>".into(),
            LogState::Present => tail(path, READABLE_WINDOW, true)
                .map(|text| {
                    // The Child log is never read as rows: it is not stream-json.
                    let rows = readable::read(&text).filter(|_| selected > 0);
                    if rows.is_some() {
                        let (label, href) = if raw {
                            ("readable", query.with("log", None))
                        } else {
                            ("as written", query.with("log", Some("raw")))
                        };
                        toggle = format!(
                            "<a href=\"{}\" class=\"view\">{label}</a>\n",
                            escape(&format!("{page}{href}"))
                        );
                    }
                    match rows.filter(|_| !raw) {
                        Some(rows) => {
                            let items = readable::items(&rows);
                            format!(
                                "<ol aria-label=\"Readable log\" data-readable=\"{}\" tabindex=\"0\">\n{items}</ol>",
                                escape(&url(path))
                            )
                        }
                        None => format!(
                            "<pre data-log=\"{}\" aria-label=\"Raw log\" tabindex=\"0\">{}</pre>",
                            escape(&url(path)),
                            escape(&text)
                        ),
                    }
                })
                .unwrap_or_else(|| "<p><span class=\"unreadable\">unreadable</span></p>".into()),
        },
    };
    let close = if close {
        format!(
            "<a href=\"{}\" class=\"close\">Close</a>\n",
            close_href(query)
        )
    } else {
        String::new()
    };
    format!(
        "<section aria-label=\"Open Child\" data-part=\"{part}\">\n<div class=\"tabs\">\n<ul aria-label=\"Logs\">\n{tabs}</ul>\n{toggle}{close}</div>\n{body}</section>\n",
        part = parts::OPEN_CHILD.name()
    )
}

/// How many days the status file says a log is kept; `None` when it says no removal, and when it
/// cannot be read at all.
pub(crate) fn removal_days(state_root: &Path) -> Option<u64> {
    let status = katabatic::status_reader::read_tolerant_or_why(state_root).ok()?;
    status.katabatic.removal_days()
}

/// Whether a log an event names is still on disk.
#[derive(Clone, Copy)]
pub(crate) enum LogState {
    Present,
    Pruned,
    Missing,
}

/// A log absent from disk is `Pruned` when removal is on and `removable_at`, the time of the
/// newest event that names it, is older than the removal days; otherwise `Missing`. Only a
/// path that is not there at all counts as absent: one that cannot be read is `Present`.
pub(crate) fn log_state(
    path: &str,
    removable_at: Option<&str>,
    removal_days: Option<u64>,
    now: SystemTime,
) -> LogState {
    if !matches!(fs::metadata(path), Err(error) if error.kind() == ErrorKind::NotFound) {
        return LogState::Present;
    }
    let pruned = removal_days
        .zip(removable_at)
        .is_some_and(|(days, at)| older_than(at, days, now));
    if pruned {
        LogState::Pruned
    } else {
        LogState::Missing
    }
}

/// Whether `at`, in the writer's `YYYY-MM-DDTHH:MM:SSZ` form, is more than `days` days before
/// `now`. A time that does not parse, or lies in the future, is not old.
fn older_than(at: &str, days: u64, now: SystemTime) -> bool {
    let Some(then) = unix_seconds(at) else {
        return false;
    };
    let Ok(now) = now.duration_since(UNIX_EPOCH) else {
        return false;
    };
    let age = i128::from(now.as_secs()) - i128::from(then);
    age > i128::from(days) * 86_400
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_no_page_module() {
        crate::markup::assert_names_no_page("logs.rs", include_str!("logs.rs"));
    }

    #[test]
    fn a_child_with_no_logs_opens_on_a_none_tab_under_the_open_child_part() {
        let child = Child::default();
        let html = open_logs(
            &child,
            &Query::parse(""),
            None,
            SystemTime::now(),
            "/",
            false,
        );
        assert!(html.contains("data-part=\"open-child\""), "{html}");
        assert!(html.contains(">Child log (none)</a>"), "{html}");
        assert!(html.contains("<p>none</p>"), "{html}");
    }
}
