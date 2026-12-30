//! What the Dashboard writes: a POST that asks Katabatic to abort a Child or to act on a Project.

use std::path::Path;
use std::time::{Duration, SystemTime};

use katabatic::identity::Generator;
use katabatic::pauses;
use katabatic::requests;

use crate::api;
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
    now: SystemTime,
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
    let request = match make_request(kind, state_root, target, now) {
        Ok(request) => request,
        Err(failure) => return Response::text(failure.status, failure.message),
    };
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

/// Why a Request was not made: the status to answer with, the word the API names it by, and the
/// sentence the form's page shows.
struct NotMade {
    status: u16,
    word: &'static str,
    message: String,
}

/// Makes a Request of `kind` for `target` and writes it, once Katabatic is running to take it up.
fn make_request(
    kind: requests::Kind,
    state_root: &Path,
    target: &str,
    now: SystemTime,
) -> Result<requests::Request, NotMade> {
    let running = katabatic::lock::running(state_root);
    match running {
        katabatic::lock::Running::Process(_) | katabatic::lock::Running::OutsideNamespace => {}
        katabatic::lock::Running::Not => {
            return Err(NotMade {
                status: 409,
                word: "not-running",
                message: running.message(state_root),
            });
        }
        katabatic::lock::Running::CannotTell(_) => {
            return Err(NotMade {
                status: 500,
                word: "cannot-tell",
                message: running.message(state_root),
            });
        }
    }
    let cannot_write = |message| NotMade {
        status: 500,
        word: "cannot-write",
        message,
    };
    let request = requests::from_dashboard(&mut Generator::new(), now, kind, target)
        .map_err(|e| cannot_write(format!("cannot make the Request: {e}")))?;
    requests::write(state_root, &request).map_err(|e| {
        cannot_write(format!(
            "cannot write the Request under {}: {e}",
            state_root.display()
        ))
    })?;
    Ok(request)
}

/// Whether `path` names one of the API's five actions, which only a POST takes.
pub fn is_api_action(path: &str) -> bool {
    matches!(
        path,
        "/api/v0/abort"
            | "/api/v0/check-now"
            | "/api/v0/try-again"
            | "/api/v0/pause"
            | "/api/v0/resume"
    )
}

/// What an API action does: write a Request, or pause or resume with a file.
#[derive(PartialEq)]
enum Action {
    Request(requests::Kind),
    Pause,
    Resume,
}

/// Answers a POST of JSON to an API action. Unlike the form, which reads its body to find the
/// token, this refuses on the headers alone before reading any body, so nothing is read from a
/// client that may not act; every answer, refused or not, names the build.
pub fn api_action(
    path: &str,
    state_root: &Path,
    actions: &Actions,
    head: &Head,
    now: SystemTime,
    read_body: impl FnOnce() -> Result<Vec<u8>, Response>,
) -> Response {
    let refused = |status, word: &str| {
        api::named_by_build(Response::json(
            status,
            &serde_json::json!({ "error": word }),
        ))
    };
    let Some(expected) = actions.token.as_deref() else {
        return refused(403, "actions-off");
    };
    if same_origin(actions, head).is_err() {
        return refused(403, "other-origin");
    }
    let is_json = head.content_type.as_deref().is_some_and(|value| {
        value
            .split(';')
            .next()
            .is_some_and(|media| media.trim().eq_ignore_ascii_case("application/json"))
    });
    if !is_json {
        return refused(415, "not-json");
    }
    match head.token.as_deref() {
        None => return refused(403, "no-token"),
        Some(sent) if !same_bytes(sent.as_bytes(), expected.as_bytes()) => {
            return refused(403, "stale-page");
        }
        Some(_) => {}
    }
    let body = match read_body() {
        Ok(body) => body,
        Err(failure) => {
            // The body that did not arrive in time is the one 400 `read_body` gives with a length.
            return match (failure.status, head.content_length) {
                (413, _) => refused(413, "too-large"),
                (_, None) => refused(400, "no-length"),
                _ => refused(400, "bad-body"),
            };
        }
    };
    let (action, field) = match path {
        "/api/v0/abort" => (Action::Request(requests::Kind::Abort), "child"),
        "/api/v0/check-now" => (Action::Request(requests::Kind::CheckNow), "project"),
        "/api/v0/try-again" => (Action::Request(requests::Kind::TryAgain), "project"),
        "/api/v0/pause" => (Action::Pause, "project"),
        _ => (Action::Resume, "project"),
    };
    let body = serde_json::from_slice::<serde_json::Value>(&body).ok();
    let target = body.as_ref().and_then(|body| {
        body.get(field)?
            .as_str()
            .filter(|target| !target.is_empty())
            .map(str::to_string)
    });
    let Some(target) = target else {
        return refused(400, "bad-body");
    };
    // Only a pause has a length; absent or null is the longest pause, as for the form.
    let length = match (&action, body.as_ref().and_then(|body| body.get("length"))) {
        (Action::Pause, Some(length)) if !length.is_null() => {
            let Some(text) = length.as_str() else {
                return refused(400, "bad-body");
            };
            match pauses::parse_length(text) {
                Some(length) => Some(length),
                None => {
                    return api::named_by_build(Response::json(
                        400,
                        &serde_json::json!({ "error": "refused", "refused": "not-a-length" }),
                    ));
                }
            }
        }
        _ => None,
    };
    let Action::Request(kind) = action else {
        return match change_pause(action == Action::Pause, state_root, &target, length, now) {
            Ok(()) => api::paused(&target, pauses::read(state_root, &target).as_ref()),
            Err(Unchanged::Refused(why)) => match refusal_word(&why) {
                Some(word) => api::named_by_build(Response::json(
                    400,
                    &serde_json::json!({ "error": "refused", "refused": word }),
                )),
                None => refused(500, "cannot-write"),
            },
            Err(Unchanged::NoDescription(_)) => refused(409, "no-description"),
        };
    };
    match make_request(kind, state_root, &target, now) {
        Ok(request) => api::named_by_build(Response::json(
            202,
            &serde_json::json!({ "id": request.id, "maxAge": max_age(state_root) }),
        )),
        Err(failure) => refused(failure.status, failure.word),
    }
}

/// `requests.maxAge` when no description can be read to say.
const DEFAULT_MAX_AGE: u64 = 30;

/// The whole seconds the Applied build gives a Request to be answered. The Request is already
/// written, so an Applied description that cannot be read gives the default rather than an error.
fn max_age(state_root: &Path) -> u64 {
    katabatic::state_root::applied_description(state_root).map_or(DEFAULT_MAX_AGE, |description| {
        whole_seconds(description.host_settings.requests_max_age)
    })
}

/// `period` in whole seconds, rounded up and never 0: the API promises at least 1.
fn whole_seconds(period: Duration) -> u64 {
    (period.as_secs() + u64::from(period.subsec_nanos() > 0)).max(1)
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
    now: SystemTime,
    read_body: impl FnOnce() -> Result<Vec<u8>, Response>,
) -> Response {
    let form = match guarded(actions, head, read_body) {
        Ok(form) => form,
        Err(refusal) => return refusal,
    };
    let Some(project) = form.get("project").filter(|project| !project.is_empty()) else {
        return Response::text(400, "The form names no Project.".into());
    };
    match change_pause(path == "/pause", state_root, project, None, now) {
        Ok(_) => {
            let mut response = Response::text(303, "Done.\n".into());
            response.headers = vec![("Location", back_to(&form).to_string())];
            response
        }
        Err(Unchanged::NoDescription(why)) => Response::text(409, why),
        Err(Unchanged::Refused(
            refused @ (pauses::Refused::CannotWrite { .. } | pauses::Refused::CannotRemove { .. }),
        )) => Response::text(500, refused.to_string()),
        Err(Unchanged::Refused(refused)) => Response::text(400, refused.to_string()),
    }
}

/// Why a pause or resume changed nothing.
enum Unchanged {
    /// Nothing is Applied; the words say so.
    NoDescription(String),
    Refused(pauses::Refused),
}

/// The fact the API gives of a refusal, which the app words itself; none for a failure of the disk.
fn refusal_word(refused: &pauses::Refused) -> Option<&'static str> {
    match refused {
        pauses::Refused::Undeclared { .. } => Some("undeclared"),
        pauses::Refused::Disabled { .. } => Some("disabled"),
        pauses::Refused::TooLong { .. } => Some("too-long"),
        pauses::Refused::EndsTooFar { .. } => Some("ends-too-far"),
        pauses::Refused::CannotWrite { .. } | pauses::Refused::CannotRemove { .. } => None,
    }
}

/// Pauses a Project for `length` (the longest pause when none), or resumes it: the same library
/// calls the commands make, on the Applied build's description, so the form, the API and the
/// commands refuse alike.
fn change_pause(
    pause: bool,
    state_root: &Path,
    project: &str,
    length: Option<std::time::Duration>,
    now: SystemTime,
) -> Result<(), Unchanged> {
    let description =
        katabatic::state_root::applied_description(state_root).map_err(Unchanged::NoDescription)?;
    if pause {
        pauses::pause(
            state_root,
            &description,
            project,
            length,
            requests::Origin::Dashboard,
            now,
        )
        .map(drop)
    } else {
        pauses::resume(state_root, &description, project).map(drop)
    }
    .map_err(Unchanged::Refused)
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

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::whole_seconds;

    #[test]
    fn a_max_age_is_rounded_up_to_whole_seconds_and_is_never_below_one() {
        assert_eq!(whole_seconds(Duration::from_secs(30)), 30);
        assert_eq!(whole_seconds(Duration::from_millis(1500)), 2);
        assert_eq!(whole_seconds(Duration::from_millis(1)), 1);
        assert_eq!(whole_seconds(Duration::ZERO), 1);
    }
}
