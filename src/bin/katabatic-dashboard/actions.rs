//! What the Dashboard writes: a POST that asks Katabatic to abort a Child or to act on a Project.

use std::path::Path;
use std::time::SystemTime;

use katabatic::identity::Generator;
use katabatic::pauses;
use katabatic::requests;

use crate::http::{Actions, Head, Response};

/// The kind of Request a POST to `path` makes, if it makes one.
pub fn kind_posted_to(path: &str) -> Option<requests::Kind> {
    match path {
        "/abort" => Some(requests::Kind::Abort),
        "/check-now" => Some(requests::Kind::CheckNow),
        "/try-again" => Some(requests::Kind::TryAgain),
        _ => None,
    }
}

/// Answers a POST that makes a Request of `kind`; `read_body` is called only once the request is
/// known to come from the Dashboard's own page, so a refused POST costs nothing to read.
pub fn request(
    kind: requests::Kind,
    state_root: &Path,
    actions: &Actions,
    head: &Head,
    read_body: impl FnOnce() -> Result<Vec<u8>, Response>,
) -> Response {
    // An abort names a Child by its durable identity; the rest name a Project.
    let (field, noun, shown) = match kind {
        requests::Kind::Abort => ("child", "Child", "abort"),
        requests::Kind::CheckNow => ("project", "Project", "check-now"),
        requests::Kind::TryAgain => ("project", "Project", "try-again"),
    };
    let form = match guarded(actions, head, read_body) {
        Ok(form) => form,
        Err(refusal) => return refusal,
    };
    let Some(target) = form.get(field).filter(|target| !target.is_empty()) else {
        return Response::text(400, format!("The form names no {noun}."));
    };
    match katabatic::lock::holder(state_root) {
        Ok(Some(_)) => {}
        Ok(None) => {
            return Response::text(
                409,
                format!(
                    "Katabatic is not running with the State root {}",
                    state_root.display()
                ),
            );
        }
        Err(e) => {
            return Response::text(
                500,
                format!("cannot tell whether Katabatic is running: {e}"),
            );
        }
    }
    let request =
        match requests::from_dashboard(&mut Generator::new(), SystemTime::now(), kind, target) {
            Ok(request) => request,
            Err(e) => return Response::text(500, format!("cannot make the Request: {e}")),
        };
    if let Err(e) = requests::write(state_root, &request) {
        return Response::text(
            500,
            format!(
                "cannot write the Request under {}: {e}",
                state_root.display()
            ),
        );
    }
    let mut response = Response::text(303, format!("Request {} made.\n", request.id));
    response.headers = vec![
        (
            "Location",
            format!(
                "{}?request={}&{shown}={}",
                back_to(&form),
                encode(&request.id),
                encode(target)
            ),
        ),
        ("X-Katabatic-Request", request.id),
    ];
    response
}

/// Whether a POST to `path` pauses or resumes a Project, which it does with a file, not a Request.
pub fn is_pause_or_resume(path: &str) -> bool {
    matches!(path, "/pause" | "/resume")
}

/// Answers a POST to `/pause` or `/resume`: the same library calls the commands make, on the
/// Applied build's description, so the two refuse alike. Nothing here needs Katabatic running.
pub fn pause_or_resume(
    path: &str,
    state_root: &Path,
    actions: &Actions,
    head: &Head,
    read_body: impl FnOnce() -> Result<Vec<u8>, Response>,
) -> Response {
    let form = match guarded(actions, head, read_body) {
        Ok(form) => form,
        Err(refusal) => return refusal,
    };
    let Some(project) = form.get("project").filter(|project| !project.is_empty()) else {
        return Response::text(400, "The form names no Project.".into());
    };
    let length = match form.get("length").filter(|length| !length.is_empty()) {
        Some(text) if path == "/pause" => match pauses::parse_length(text.trim()) {
            Some(length) => Some(length),
            None => return Response::text(400, pauses::not_a_length(&text)),
        },
        _ => None,
    };
    let description = match pauses::applied_description(state_root) {
        Ok(description) => description,
        Err(why) => return Response::text(409, why),
    };
    let done = if path == "/pause" {
        pauses::pause(
            state_root,
            &description,
            project,
            length,
            requests::Origin::Dashboard,
            SystemTime::now(),
        )
        .map(drop)
    } else {
        pauses::resume(state_root, &description, project).map(drop)
    };
    match done {
        Ok(()) => {
            let mut response = Response::text(303, "Done.\n".into());
            response.headers = vec![("Location", back_to(&form).to_string())];
            response
        }
        Err(
            refused @ (pauses::Refused::CannotWrite { .. } | pauses::Refused::CannotRemove { .. }),
        ) => Response::text(500, refused.to_string()),
        Err(refused) => Response::text(400, refused.to_string()),
    }
}

/// Where a POST sends the operator back to: the Projects page when its form says so, else the
/// Ledger. Only these two are ever named, whatever the form carries, so no POST redirects off-site.
fn back_to(form: &Form) -> &'static str {
    match form.get("page") {
        Some("projects") => "/projects",
        _ => "/",
    }
}

/// The form of a POST that comes from the Dashboard's own page and carries its token. Every POST
/// goes through this before anything is written, whether or not Katabatic must be running.
fn guarded(
    actions: &Actions,
    head: &Head,
    read_body: impl FnOnce() -> Result<Vec<u8>, Response>,
) -> Result<Form, Response> {
    if let Err(refusal) = same_origin(actions, head) {
        return Err(Response::text(403, refusal.into()));
    }
    let body = read_body()?;
    let form = Form::parse(&body);
    let sent = form.get("token").unwrap_or("");
    let expected = actions.token.as_deref().unwrap_or("");
    if expected.is_empty() || !same_bytes(sent.as_bytes(), expected.as_bytes()) {
        return Err(Response::text(
            403,
            "The request carries no valid token.".into(),
        ));
    }
    Ok(form)
}

/// An `application/x-www-form-urlencoded` body.
struct Form(Vec<(String, String)>);

impl Form {
    /// A field that is not valid percent-encoding or UTF-8 is left out.
    fn parse(body: &[u8]) -> Form {
        let text = String::from_utf8_lossy(body);
        Form(
            text.split('&')
                .filter_map(|field| {
                    let (name, value) = field.split_once('=')?;
                    Some((decode(name)?, decode(value)?))
                })
                .collect(),
        )
    }

    /// The first field of that name.
    fn get(&self, name: &str) -> Option<&str> {
        self.0
            .iter()
            .find(|(field, _)| field == name)
            .map(|(_, value)| value.as_str())
    }
}

fn decode(text: &str) -> Option<String> {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'+' => out.push(b' '),
            b'%' => {
                let pair = text.get(i + 1..i + 3)?;
                out.push(u8::from_str_radix(pair, 16).ok()?);
                i += 2;
            }
            byte => out.push(byte),
        }
        i += 1;
    }
    String::from_utf8(out).ok()
}

/// Percent-encodes everything but the unreserved characters, for a query value.
fn encode(text: &str) -> String {
    text.bytes()
        .map(|byte| match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => {
                (byte as char).to_string()
            }
            _ => format!("%{byte:02X}"),
        })
        .collect()
}

/// Whether the POST names, in `Origin` or else `Referer`, the host and port the browser
/// addressed the Dashboard by; the sentence says why not.
fn same_origin(actions: &Actions, head: &Head) -> Result<(), &'static str> {
    let source = head
        .origin
        .as_deref()
        .or(head.referer.as_deref())
        .ok_or("The request names no Origin or Referer.")?;
    let host = head.host.as_deref().unwrap_or("");
    let (scheme, rest) = source
        .split_once("://")
        .ok_or("The request comes from another origin.")?;
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    let default_port = match scheme {
        "http" => 80,
        "https" => 443,
        _ => return Err("The request comes from another origin."),
    };
    match (
        authority_of(authority, default_port),
        authority_of(host, default_port),
    ) {
        (Some(from), Some(own)) if from == own && (actions.behind_proxy || is_loopback(&own.0)) => {
            Ok(())
        }
        _ => Err("The request comes from another origin."),
    }
}

/// A lowercase host and port from `host[:port]` or `[v6][:port]`; `None` when it is not one.
fn authority_of(authority: &str, default_port: u16) -> Option<(String, u16)> {
    let (host, port) = match authority.strip_prefix('[') {
        Some(bracketed) => {
            let (address, after) = bracketed.split_once(']')?;
            (format!("[{address}]"), after.strip_prefix(':'))
        }
        None => match authority.split_once(':') {
            Some((host, port)) => (host.to_string(), Some(port)),
            None => (authority.to_string(), None),
        },
    };
    if host.is_empty() || host.contains(['@', ' ']) {
        return None;
    }
    let port = match port {
        Some(port) => port.parse().ok()?,
        None => default_port,
    };
    Some((host.to_ascii_lowercase(), port))
}

/// Names a loopback host. Without this a foreign page, whose domain was rebound to this address,
/// would be same-origin with a `Host` naming that domain and could POST freely.
fn is_loopback(host: &str) -> bool {
    host == "localhost"
        || host
            .parse::<std::net::Ipv4Addr>()
            .is_ok_and(|address| address.is_loopback())
        || host
            .strip_prefix('[')
            .and_then(|rest| rest.strip_suffix(']'))
            .and_then(|address| address.parse::<std::net::Ipv6Addr>().ok())
            .is_some_and(|address| address.is_loopback())
}

/// Compares without stopping at the first difference, so timing does not reveal the token.
fn same_bytes(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0, |all, (x, y)| all | (x ^ y)) == 0
}
