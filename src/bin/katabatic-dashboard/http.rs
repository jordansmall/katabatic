use std::io::{Read, Write};
use std::net::{Shutdown, TcpListener, TcpStream};
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::thread;
use std::time::{Duration, Instant, SystemTime};

use crate::actions;
use crate::api;
use crate::assets;
use crate::pages;
use crate::query::Look;

/// What the Dashboard may do beyond reading, from the description's `dashboard.actions`.
#[derive(Clone)]
pub struct Actions {
    /// Present exactly when actions are on: made once at start, so a page carries it only to
    /// whoever could already read the page, and a request without it is not from one.
    pub token: Option<Arc<str>>,
    /// `dashboard.actions.behindAuthenticatingProxy`: the Dashboard is addressed by whatever
    /// host the proxy forwards, so a POST need not name a loopback host.
    pub behind_proxy: bool,
}

impl Actions {
    pub fn off() -> Actions {
        Actions {
            token: None,
            behind_proxy: false,
        }
    }

    /// Actions on, with a fresh random token; the error says why none could be made.
    pub fn on(behind_proxy: bool) -> Result<Actions, String> {
        let mut bytes = [0u8; 32];
        std::fs::File::open("/dev/urandom")
            .and_then(|mut random| random.read_exact(&mut bytes))
            .map_err(|e| format!("cannot read a random token from /dev/urandom: {e}"))?;
        let token: String = bytes.iter().map(|byte| format!("{byte:02x}")).collect();
        Ok(Actions {
            token: Some(token.into()),
            behind_proxy,
        })
    }
}

/// A request head larger than this is dropped.
const MAX_HEAD: usize = 8 * 1024;
/// The one form the Dashboard accepts is a Child's id and a token; anything larger is not it.
const MAX_BODY: usize = 4096;
/// Bounds the whole head, not each read: a per-read timeout lets a client sending one byte
/// every few seconds hold its thread indefinitely.
const HEAD_DEADLINE: Duration = Duration::from_secs(5);
/// How long a kept connection may wait for its next request to begin. Longer than the front
/// end's polling interval, so a polling page keeps one connection; once the first byte
/// arrives `HEAD_DEADLINE` bounds the rest of the head.
const IDLE_TIMEOUT: Duration = Duration::from_secs(10);
/// Bounds the whole drain of a refused POST body, not each read, for the same reason as
/// `HEAD_DEADLINE`.
const DRAIN_DEADLINE: Duration = Duration::from_millis(500);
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
    /// Further whole headers as name and value, such as `Location`.
    pub headers: Vec<(&'static str, String)>,
    pub body: Vec<u8>,
}

impl Response {
    pub fn html(status: u16, body: String) -> Response {
        Response {
            status,
            content_type: "text/html; charset=utf-8",
            content_range: None,
            headers: Vec::new(),
            body: body.into_bytes(),
        }
    }

    /// The answer to a conditional request whose validator still holds. It has no body, so
    /// `answer` sends neither a type nor a length for it.
    pub fn not_modified() -> Response {
        Response::html(304, String::new())
    }

    pub fn json(status: u16, body: &impl serde::Serialize) -> Response {
        Response {
            content_type: "application/json",
            body: serde_json::to_vec(body).expect("a JSON answer serializes"),
            ..Response::html(status, String::new())
        }
    }

    /// A body that is already JSON text, sent as it is.
    pub fn json_text(status: u16, body: &'static str) -> Response {
        Response {
            content_type: "application/json",
            body: body.as_bytes().to_vec(),
            ..Response::html(status, String::new())
        }
    }

    pub fn text(status: u16, body: String) -> Response {
        Response {
            content_type: "text/plain; charset=utf-8",
            ..Response::html(status, body)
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
    // Bytes read past one request's head: the start of the next, pipelined behind it.
    let mut carry = Vec::new();
    let mut idle = None;
    loop {
        let Some(head) = request_head(&mut stream, &mut carry, idle) else {
            return;
        };
        // The first request gets only `HEAD_DEADLINE`: a client that never speaks is not idle.
        idle = Some(IDLE_TIMEOUT);
        carry.clone_from(&head.early_body);
        if !answer(&mut stream, head, state_root, default_look, actions) {
            return;
        }
    }
}

/// Answers one request; whether the connection stays open for another.
fn answer(
    stream: &mut TcpStream,
    head: Head,
    state_root: &Path,
    default_look: Look,
    actions: &Actions,
) -> bool {
    let keep = head.keep_alive;
    let mut parts = head.line.split_whitespace();
    let (method, target) = (parts.next().unwrap_or(""), parts.next().unwrap_or(""));
    let head_only = method == "HEAD";
    let target = target.split('#').next().unwrap_or("");
    let (path, query) = target.split_once('?').unwrap_or((target, ""));
    // The one read of the clock for this request, so its page or Request agrees on now. It is
    // taken when the head arrives, before any body is read.
    let now = SystemTime::now();
    let reading = method == "GET" || head_only;
    // Ahead of the page routes so `route`'s arguments need not grow for a file that is no page.
    let asset = reading
        .then(|| assets::serve(path, head.accept_encoding.as_deref()))
        .flatten();
    let response = if let Some(asset) = asset {
        asset
    } else if reading {
        pages::route(
            state_root,
            default_look,
            path,
            query,
            head.range.as_deref(),
            head.readable,
            head.if_none_match.as_deref(),
            actions,
            now,
        )
    } else if method == "POST" && actions::is_api_action(path) {
        actions::api_action(path, state_root, actions, &head, now, || {
            read_body(stream, &head)
        })
    } else if let Some(kind) =
        actions::kind_posted_to(path).filter(|_| method == "POST" && actions.token.is_some())
    {
        actions::request(kind, state_root, actions, &head, now, || {
            read_body(stream, &head)
        })
    } else if method == "POST" && actions.token.is_some() && actions::is_pause_or_resume(path) {
        actions::pause_or_resume(path, state_root, actions, &head, now, || {
            read_body(stream, &head)
        })
    } else if api::is_api_path(path) {
        api::method_not_allowed()
    } else {
        pages::method_not_allowed(state_root, default_look, path, query, now)
    };
    let reason = match response.status {
        200 => "OK",
        202 => "Accepted",
        206 => "Partial Content",
        303 => "See Other",
        304 => "Not Modified",
        400 => "Bad Request",
        403 => "Forbidden",
        404 => "Not Found",
        405 => "Method Not Allowed",
        409 => "Conflict",
        413 => "Content Too Large",
        415 => "Unsupported Media Type",
        416 => "Range Not Satisfiable",
        500 => "Internal Server Error",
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
    let extra: String = response
        .headers
        .iter()
        .map(|(name, value)| format!("{name}: {value}\r\n"))
        .collect();
    // A 304 has no body, so a type or a length would describe one that is not there.
    let body_headers = if response.status == 304 {
        String::new()
    } else {
        format!(
            "Content-Type: {}\r\nContent-Length: {}\r\n",
            response.content_type,
            response.body.len()
        )
    };
    let mut out = format!(
        "HTTP/1.1 {} {reason}\r\n{allow}{content_range}{extra}{body_headers}X-Content-Type-Options: nosniff\r\nConnection: {}\r\n\r\n",
        response.status,
        if keep { "keep-alive" } else { "close" }
    )
    .into_bytes();
    if !head_only {
        out.extend_from_slice(&response.body);
    }
    let written = stream.write_all(&out).is_ok();
    if keep {
        return written;
    }
    if method == "POST" {
        // Closing with a refused body unread would reset the connection and could discard the
        // answer before the client reads it.
        let _ = stream.shutdown(Shutdown::Write);
        let deadline = Instant::now() + DRAIN_DEADLINE;
        let mut drained = 0;
        while drained < 4 * MAX_BODY {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                break;
            }
            let _ = stream.set_read_timeout(Some(remaining.min(Duration::from_millis(50))));
            match stream.read(&mut [0u8; 1024]) {
                Ok(n) if n > 0 => drained += n,
                _ => break,
            }
        }
    }
    false
}

/// What `handle` needs of a request head.
pub struct Head {
    pub line: String,
    pub range: Option<String>,
    /// The `Accept-Encoding` header's value.
    pub accept_encoding: Option<String>,
    /// The `If-None-Match` header's value.
    pub if_none_match: Option<String>,
    /// Whether a `Log-View: readable` header came.
    pub readable: bool,
    pub host: Option<String>,
    pub origin: Option<String>,
    pub referer: Option<String>,
    /// The `Content-Type` header's value.
    pub content_type: Option<String>,
    /// The `X-Katabatic-Token` header's value: how the API's actions carry the token.
    pub token: Option<String>,
    pub content_length: Option<usize>,
    /// Whether the connection stays open after the answer. Only a GET or HEAD without a body
    /// does: any other request's unread body would be parsed as the next request.
    keep_alive: bool,
    /// Body bytes the last read of the head carried past the blank line.
    early_body: Vec<u8>,
}

/// The head, once it has all arrived, starting from the bytes `carry` holds; `None` for a head
/// that is too large, never finishes, or has a request line that is not text. With `idle`, an
/// empty `carry` may wait that long for the head's first byte before `HEAD_DEADLINE` starts.
fn request_head(
    stream: &mut TcpStream,
    carry: &mut Vec<u8>,
    idle: Option<Duration>,
) -> Option<Head> {
    let mut head = std::mem::take(carry);
    let waiting = idle.filter(|_| head.is_empty());
    let mut deadline = Instant::now() + waiting.unwrap_or(HEAD_DEADLINE);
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
            Ok(n) => {
                if waiting.is_some() && head.is_empty() {
                    deadline = Instant::now() + HEAD_DEADLINE;
                }
                head.extend_from_slice(&chunk[..n]);
            }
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
    let terminator = if head[blank..].starts_with(b"\r\n\r\n") {
        4
    } else {
        2
    };
    let length = content_length(headers);
    let bodiless = header_value(headers, "transfer-encoding").is_none()
        && matches!(length, Length::Absent | Length::Agreed(0));
    let mut words = line.split_whitespace();
    let method = words.next();
    let persistent = if words.nth(1) == Some("HTTP/1.1") {
        !connection_has(headers, "close")
    } else {
        // Before HTTP/1.1 a connection persists only by the client's explicit say-so.
        connection_has(headers, "keep-alive") && !connection_has(headers, "close")
    };
    let keep_alive = matches!(method, Some("GET" | "HEAD")) && bodiless && persistent;
    Some(Head {
        line,
        keep_alive,
        range: header_value(headers, "range"),
        accept_encoding: header_value(headers, "accept-encoding"),
        if_none_match: header_value(headers, "if-none-match"),
        readable: log_view_readable(headers),
        host: header_value(headers, "host"),
        origin: header_value(headers, "origin"),
        referer: header_value(headers, "referer"),
        content_type: header_value(headers, "content-type"),
        token: header_value(headers, "x-katabatic-token"),
        content_length: match length {
            Length::Agreed(n) => Some(n),
            Length::Absent | Length::Invalid => None,
        },
        early_body: head.get(blank + terminator..).unwrap_or_default().to_vec(),
    })
}

/// The request body, exactly `Content-Length` bytes of it; the refusal to give when there is no
/// usable length (absent, malformed or conflicting), it is over `MAX_BODY`, or the body does not
/// arrive in time.
fn read_body(stream: &mut TcpStream, head: &Head) -> Result<Vec<u8>, Response> {
    let Some(length) = head.content_length else {
        return Err(Response::text(
            400,
            "The request has no valid Content-Length.".into(),
        ));
    };
    if length > MAX_BODY {
        return Err(Response::text(413, "The request body is too large.".into()));
    }
    let incomplete = || Response::text(400, "The request body did not arrive.".into());
    let mut body = head.early_body.clone();
    body.truncate(length);
    let deadline = Instant::now() + HEAD_DEADLINE;
    while body.len() < length {
        let remaining = deadline
            .checked_duration_since(Instant::now())
            .ok_or_else(incomplete)?;
        stream
            .set_read_timeout(Some(remaining))
            .map_err(|_| incomplete())?;
        let mut chunk = vec![0u8; length - body.len()];
        match stream.read(&mut chunk) {
            Ok(0) | Err(_) => return Err(incomplete()),
            Ok(n) => body.extend_from_slice(&chunk[..n]),
        }
    }
    Ok(body)
}

/// The value of the first header of that name; headers may hold any bytes, so they are read
/// lossily rather than failing the request.
fn header_value(headers: &[u8], wanted: &str) -> Option<String> {
    let text = String::from_utf8_lossy(headers);
    text.split('\n').find_map(|line| {
        let (name, value) = line.split_once(':')?;
        name.trim()
            .eq_ignore_ascii_case(wanted)
            .then(|| value.trim().to_string())
    })
}

/// What the `Content-Length` headers of a request say.
enum Length {
    Absent,
    /// One valid length, possibly repeated identically.
    Agreed(usize),
    /// A non-numeric value or values that disagree: the request's extent is unknowable.
    Invalid,
}

/// Every `Content-Length` header is read, not just the first: a later, differing one would
/// otherwise let a body pass as the next request on a kept-alive connection.
fn content_length(headers: &[u8]) -> Length {
    let text = String::from_utf8_lossy(headers);
    let mut agreed = None;
    for line in text.split('\n') {
        let Some((name, value)) = line.split_once(':') else {
            continue;
        };
        if !name.trim().eq_ignore_ascii_case("content-length") {
            continue;
        }
        let value = value.trim();
        // `usize::parse` takes a leading `+`, which a length never has.
        let parsed = (!value.is_empty() && value.bytes().all(|byte| byte.is_ascii_digit()))
            .then(|| value.parse::<usize>().ok())
            .flatten();
        match (parsed, agreed) {
            (None, _) => return Length::Invalid,
            (Some(n), Some(previous)) if n != previous => return Length::Invalid,
            (Some(n), _) => agreed = Some(n),
        }
    }
    agreed.map_or(Length::Absent, Length::Agreed)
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

/// Whether any `Connection` header lists the token; the value is a comma-separated list,
/// compared without regard to case.
fn connection_has(headers: &[u8], token: &str) -> bool {
    String::from_utf8_lossy(headers).split('\n').any(|line| {
        line.split_once(':').is_some_and(|(name, value)| {
            name.trim().eq_ignore_ascii_case("connection")
                && value
                    .split(',')
                    .any(|listed| listed.trim().eq_ignore_ascii_case(token))
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::assets::APP;

    /// The bytes of the one answer `handle` gives to `request`, split into head and body.
    fn exchange(request: &str) -> (String, Vec<u8>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let mut client = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        let (server, _) = listener.accept().unwrap();
        let state_root = std::env::temp_dir();
        let serving = thread::spawn(move || {
            handle(server, &state_root, Look::Ledger, &Actions::off());
        });
        client.write_all(request.as_bytes()).unwrap();
        let mut answer = Vec::new();
        client.read_to_end(&mut answer).unwrap();
        serving.join().unwrap();
        let blank = answer.windows(4).position(|w| w == b"\r\n\r\n").unwrap() + 4;
        (
            String::from_utf8(answer[..blank].to_vec()).unwrap(),
            answer[blank..].to_vec(),
        )
    }

    fn get(method: &str, path: &str, headers: &str) -> (String, Vec<u8>) {
        exchange(&format!(
            "{method} {path} HTTP/1.1\r\nHost: x\r\n{headers}Connection: close\r\n\r\n"
        ))
    }

    #[test]
    fn the_bundle_is_answered_gzipped_to_a_client_that_accepts_it() {
        let (head, body) = get("GET", APP.path, "Accept-Encoding: br, GZIP;q=0.8\r\n");
        assert!(head.starts_with("HTTP/1.1 200 OK\r\n"), "{head}");
        assert!(head.contains("\r\nContent-Encoding: gzip\r\n"), "{head}");
        assert!(head.contains("\r\nVary: Accept-Encoding\r\n"), "{head}");
        assert!(head.contains("\r\nContent-Type: text/javascript"), "{head}");
        assert_eq!(body, APP.gzip);
    }

    #[test]
    fn the_bundle_is_answered_raw_without_a_gzip_the_client_accepts() {
        for headers in ["", "Accept-Encoding: gzip;q=0, *\r\n"] {
            let (head, body) = get("GET", APP.path, headers);
            assert!(!head.contains("Content-Encoding"), "{head}");
            assert!(head.contains("\r\nVary: Accept-Encoding\r\n"), "{head}");
            assert_eq!(body, APP.raw);
        }
    }

    #[test]
    fn head_names_the_encoded_length_and_sends_no_body() {
        let (head, body) = get("HEAD", APP.path, "Accept-Encoding: gzip\r\n");
        assert!(head.starts_with("HTTP/1.1 200 OK\r\n"), "{head}");
        assert!(
            head.contains(&format!("\r\nContent-Length: {}\r\n", APP.gzip.len())),
            "{head}"
        );
        assert!(body.is_empty());
    }

    #[test]
    fn a_range_is_ignored_and_the_whole_asset_sent() {
        let (head, body) = get("GET", APP.path, "Range: bytes=0-9\r\n");
        assert!(head.starts_with("HTTP/1.1 200 OK\r\n"), "{head}");
        assert!(!head.contains("Content-Range"), "{head}");
        assert_eq!(body, APP.raw);
    }

    #[test]
    fn a_name_from_another_build_is_not_found_and_not_cached() {
        let (head, _) = get("GET", "/assets/app-0123456789abcdef.js", "");
        assert!(head.starts_with("HTTP/1.1 404 Not Found\r\n"), "{head}");
        assert!(!head.contains("Cache-Control"), "{head}");
    }
}
