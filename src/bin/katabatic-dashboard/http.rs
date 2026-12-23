use std::io::{Read, Write};
use std::net::{Shutdown, TcpListener, TcpStream};
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use crate::pages;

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
    pub body: Vec<u8>,
    /// PROTOTYPE: extra header lines, each ending in CRLF.
    pub extra: String,
}

impl Response {
    pub fn html(status: u16, body: String) -> Response {
        Response {
            status,
            content_type: "text/html; charset=utf-8",
            body: body.into_bytes(),
            extra: String::new(),
        }
    }
}

pub fn serve(listener: TcpListener, state_root: Arc<Path>) {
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
        let spawned = thread::Builder::new().spawn(move || {
            let _slot = slot;
            handle(stream, &state_root);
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

fn handle(mut stream: TcpStream, state_root: &Path) {
    let _ = stream.set_write_timeout(Some(WRITE_TIMEOUT));
    let Some(line) = request_line(&mut stream) else {
        return;
    };
    let mut parts = line.split_whitespace();
    let (method, target) = (parts.next().unwrap_or(""), parts.next().unwrap_or(""));
    let head_only = method == "HEAD";
    let response = if method == "GET" || head_only {
        let path = target.split(['?', '#']).next().unwrap_or("");
        let query = target.split('#').next().unwrap_or("").split_once('?').map_or("", |(_, q)| q);
        crate::prototype_dashboard::route(state_root, path, query)
            .unwrap_or_else(|| pages::route(state_root, path))
    } else {
        pages::method_not_allowed()
    };
    let reason = match response.status {
        200 => "OK",
        404 => "Not Found",
        405 => "Method Not Allowed",
        // An empty reason phrase is valid HTTP, so a status added later still gets a reply.
        _ => "",
    };
    let allow = if response.status == 405 {
        "Allow: GET, HEAD\r\n"
    } else {
        ""
    };
    let mut out = format!(
        "HTTP/1.1 {} {reason}\r\n{allow}{}Content-Type: {}\r\nX-Content-Type-Options: nosniff\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        response.status,
        response.extra,
        response.content_type,
        response.body.len()
    )
    .into_bytes();
    if !head_only {
        out.extend_from_slice(&response.body);
    }
    let _ = stream.write_all(&out);
}

/// The request line, once the whole head has arrived; `None` for a head that is too large,
/// never finishes, or is not text.
fn request_line(stream: &mut TcpStream) -> Option<String> {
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
    String::from_utf8(head[..end].to_vec()).ok()
}

fn head_complete(head: &[u8]) -> bool {
    head.windows(4).any(|window| window == b"\r\n\r\n")
        || head.windows(2).any(|window| window == b"\n\n")
}
