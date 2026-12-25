use std::io::{Read, Write};
use std::net::{Shutdown, TcpListener, TcpStream};
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use crate::pages;
use crate::query::Look;

/// What the Dashboard may do beyond reading, from the description's `dashboard.actions`.
#[derive(Clone)]
pub struct Actions {
    /// Present exactly when actions are on: made once at start, so a page carries it only to
    /// whoever could already read the page, and a request without it is not from one.
    pub token: Option<Arc<str>>,
}

impl Actions {
    pub fn off() -> Actions {
        Actions { token: None }
    }

    /// Actions on, with a fresh random token; the error says why none could be made.
    pub fn on() -> Result<Actions, String> {
        let mut bytes = [0u8; 32];
        std::fs::File::open("/dev/urandom")
            .and_then(|mut random| random.read_exact(&mut bytes))
            .map_err(|e| format!("cannot read a random token from /dev/urandom: {e}"))?;
        let token: String = bytes.iter().map(|byte| format!("{byte:02x}")).collect();
        Ok(Actions {
            token: Some(token.into()),
        })
    }
}

/// A request head larger than this is dropped; the Dashboard reads no request bodies.
const MAX_HEAD: usize = 8 * 1024;
/// Bounds the whole head, not each read: a per-read timeout lets a client sending one byte
/// every few seconds hold its thread indefinitely.
const HEAD_DEADLINE: Duration = Duration::from_secs(5);
const WRITE_TIMEOUT: Duration = Duration::from_secs(5);
/// Connections beyond this are answered 503 without a thread, so a flood of idle clients
/// cannot exhaust the operator user's thread limit that Katabatic's Children share.
const MAX_CONNECTIONS: usize = 32;
const ACCEPT_ERROR_PAUSE: Duration = Duration::from_millis(100);

pub struct Response {
    pub status: u16,
    pub content_type: &'static str,
    /// The whole value of a `Content-Range` header, for 206 and 416.
    pub content_range: Option<String>,
    pub body: Vec<u8>,
}

impl Response {
    pub fn html(status: u16, body: String) -> Response {
        Response {
            status,
            content_type: "text/html; charset=utf-8",
            content_range: None,
            body: body.into_bytes(),
        }
    }
}

pub fn serve(listener: TcpListener, state_root: Arc<Path>, default_look: Look, actions: Actions) {
    let active = Arc::new(AtomicUsize::new(0));
    for stream in listener.incoming() {
        let stream = match stream {
            Ok(stream) => stream,
            Err(_) => {
                // EMFILE and friends persist; retrying immediately would spin at full CPU.
                thread::sleep(ACCEPT_ERROR_PAUSE);
                continue;
            }
        };
        let Some(slot) = Slot::take(&active) else {
            refuse(stream);
            continue;
        };
        let state_root = Arc::clone(&state_root);
        let actions = actions.clone();
        let spawned = thread::Builder::new().spawn(move || {
            let _slot = slot;
            handle(stream, &state_root, default_look, &actions);
        });
        // On failure the closure, and with it the stream and slot, is already dropped.
        if spawned.is_err() {
            thread::sleep(ACCEPT_ERROR_PAUSE);
        }
    }
}

/// One of the `MAX_CONNECTIONS` places; released on drop.
struct Slot(Arc<AtomicUsize>);

impl Slot {
    fn take(active: &Arc<AtomicUsize>) -> Option<Slot> {
        if active.fetch_add(1, Ordering::AcqRel) >= MAX_CONNECTIONS {
            active.fetch_sub(1, Ordering::AcqRel);
            return None;
        }
        Some(Slot(Arc::clone(active)))
    }
}

impl Drop for Slot {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::AcqRel);
    }
}

/// Runs on the accept thread, so it must stay short: the reply fits in the socket buffer and
/// the timeouts bound the rest.
fn refuse(mut stream: TcpStream) {
    let _ = stream.set_write_timeout(Some(Duration::from_millis(20)));
    let _ = stream.write_all(
        b"HTTP/1.1 503 Service Unavailable\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
    );
    // Closing with the request unread would reset the connection and could discard the 503
    // before the client reads it.
    let _ = stream.shutdown(Shutdown::Write);
    let _ = stream.set_read_timeout(Some(Duration::from_millis(20)));
    let _ = stream.read(&mut [0u8; 1024]);
}

fn handle(mut stream: TcpStream, state_root: &Path, default_look: Look, actions: &Actions) {
    let _ = stream.set_write_timeout(Some(WRITE_TIMEOUT));
    let Some((line, range, readable)) = request_head(&mut stream) else {
        return;
    };
    let mut parts = line.split_whitespace();
    let (method, target) = (parts.next().unwrap_or(""), parts.next().unwrap_or(""));
    let head_only = method == "HEAD";
    let target = target.split('#').next().unwrap_or("");
    let (path, query) = target.split_once('?').unwrap_or((target, ""));
    let response = if method == "GET" || head_only {
        pages::route(
            state_root,
            default_look,
            path,
            query,
            range.as_deref(),
            readable,
            actions,
        )
    } else {
        pages::method_not_allowed(state_root, default_look, path, query)
    };
    let reason = match response.status {
        200 => "OK",
        206 => "Partial Content",
        404 => "Not Found",
        405 => "Method Not Allowed",
        416 => "Range Not Satisfiable",
        503 => "Service Unavailable",
        // An empty reason phrase is valid HTTP, so a status added later still gets a reply.
        _ => "",
    };
    let allow = if response.status == 405 {
        "Allow: GET, HEAD\r\n"
    } else {
        ""
    };
    let content_range = match &response.content_range {
        // The same URL and Range answer rows or bytes by `Log-View`, so a cache must key on it.
        Some(value) => format!("Content-Range: {value}\r\nVary: Log-View\r\n"),
        None => String::new(),
    };
    let mut out = format!(
        "HTTP/1.1 {} {reason}\r\n{allow}{content_range}Content-Type: {}\r\nX-Content-Type-Options: nosniff\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        response.status,
        response.content_type,
        response.body.len()
    )
    .into_bytes();
    if !head_only {
        out.extend_from_slice(&response.body);
    }
    let _ = stream.write_all(&out);
}

/// The request line, the value of any `Range` header and whether a `Log-View: readable` header
/// came, once the whole head has arrived; `None` for a head that is too large, never finishes,
/// or has a request line that is not text.
fn request_head(stream: &mut TcpStream) -> Option<(String, Option<String>, bool)> {
    let deadline = Instant::now() + HEAD_DEADLINE;
    let mut head = Vec::new();
    let mut chunk = [0u8; 1024];
    while !head_complete(&head) {
        if head.len() > MAX_HEAD {
            return None;
        }
        let remaining = deadline.checked_duration_since(Instant::now())?;
        // Exactly at the deadline `remaining` is zero, not `None`; `set_read_timeout` refuses
        // zero, so the `.ok()?` ends that case.
        stream.set_read_timeout(Some(remaining)).ok()?;
        match stream.read(&mut chunk) {
            Ok(0) | Err(_) => return None,
            Ok(n) => head.extend_from_slice(&chunk[..n]),
        }
    }
    let end = head
        .iter()
        .position(|&byte| byte == b'\r' || byte == b'\n')?;
    let line = String::from_utf8(head[..end].to_vec()).ok()?;
    // The last read may carry bytes past the blank line; those are not headers.
    let blank = (end..head.len())
        .find(|&i| head[i..].starts_with(b"\r\n\r\n") || head[i..].starts_with(b"\n\n"))
        .unwrap_or(head.len());
    let headers = &head[end..blank];
    Some((line, range_header(headers), log_view_readable(headers)))
}

/// The value of the first `Range` header; other headers may hold any bytes, so they are read
/// lossily rather than failing the request.
fn range_header(headers: &[u8]) -> Option<String> {
    let text = String::from_utf8_lossy(headers);
    text.split('\n').find_map(|line| {
        let (name, value) = line.split_once(':')?;
        name.trim()
            .eq_ignore_ascii_case("range")
            .then(|| value.trim().to_string())
    })
}

/// Whether any `Log-View` header asks for the readable form.
fn log_view_readable(headers: &[u8]) -> bool {
    let text = String::from_utf8_lossy(headers);
    text.split('\n').any(|line| {
        line.split_once(':').is_some_and(|(name, value)| {
            name.trim().eq_ignore_ascii_case("log-view") && value.trim() == "readable"
        })
    })
}

fn head_complete(head: &[u8]) -> bool {
    head.windows(4).any(|window| window == b"\r\n\r\n")
        || head.windows(2).any(|window| window == b"\n\n")
}
