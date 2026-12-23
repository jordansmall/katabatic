use std::path::Path;

use crate::events;
use crate::http::Response;
use crate::logs;
use crate::status::{self, Project, Reading, Status};

pub fn route(state_root: &Path, path: &str, range: Option<&str>) -> Response {
    match path {
        "/" => Response::html(
            200,
            page("Katabatic", &from_status(state_root, render_status)),
        ),
        "/projects" => Response::html(
            200,
            page("Projects", &from_status(state_root, render_projects)),
        ),
        "/events" => Response::html(200, page("Events", &events::render(state_root))),
        _ => child_page(state_root, path)
            .or_else(|| logs::serve(state_root, path, range))
            .unwrap_or_else(|| {
                Response::html(
                    404,
                    page(
                        "Not found",
                        &format!("<p>No such page: {}</p>", escape(path)),
                    ),
                )
            }),
    }
}

/// `/child/<project>/<child id>/<at of its child-started event>`.
fn child_page(state_root: &Path, path: &str) -> Option<Response> {
    let mut parts = path.strip_prefix("/child/")?.split('/');
    let (project, child, started) = (parts.next()?, parts.next()?, parts.next()?);
    if parts.next().is_some() {
        return None;
    }
    let body = events::render_child(state_root, project, child, started)?;
    Some(Response::html(200, page("Child", &body)))
}

/// A page body for the status file: `render` when it decodes, else why it cannot be shown.
fn from_status(state_root: &Path, render: fn(&Status) -> String) -> String {
    match status::read(state_root) {
        Reading::Absent => {
            "<p>No status file in this State root; Katabatic may not have run yet.</p>".into()
        }
        Reading::Unreadable(why) => {
            format!("<p>The status file cannot be read: {}</p>", escape(&why))
        }
        Reading::Raw { text, why } => format!(
            "<p>The status file is shown raw, not interpreted. {}</p>\n<pre>{}</pre>",
            escape(&why),
            escape(&text)
        ),
        Reading::Decoded(status) => render(&status),
    }
}

fn render_status(status: &Status) -> String {
    let mut out = format!(
        "<p>Status written at {}. Katabatic build {}, Spindrift {}.</p>\n<p>Pool size: {}</p>\n",
        escape(&status.at),
        escape(&status.katabatic.build),
        escape(&status.katabatic.spindrift_version),
        status.pool.size
    );
    if let Some(turn) = &status.pool.starting_turn {
        out.push_str(&format!(
            "<p>Starting a turn: Child {} since {}</p>\n",
            turn.child,
            escape(&turn.since)
        ));
    }
    out.push_str(
        "<table>\n<tr><th>Slot</th><th>State</th><th>Project</th><th>Child</th>\
         <th>Kind</th><th>Issue</th></tr>\n",
    );
    for slot in &status.pool.slots {
        let child = slot
            .child
            .and_then(|id| status.children.iter().find(|child| child.child == id));
        out.push_str(&format!(
            "<tr><td>{}</td><td>{}</td><td>{}</td><td>{}</td><td>{}</td><td>{}</td></tr>\n",
            slot.slot,
            escape(&slot.state),
            escape(slot.project.as_deref().unwrap_or("")),
            slot.child.map(|id| id.to_string()).unwrap_or_default(),
            escape(child.map_or("", |child| child.kind.as_str())),
            escape(child.and_then(|child| child.issue.as_deref()).unwrap_or("")),
        ));
    }
    out.push_str("</table>");
    out
}

pub fn method_not_allowed() -> Response {
    Response::html(
        405,
        page("Method not allowed", "<p>This view only answers GET.</p>"),
    )
}

fn page(title: &str, body: &str) -> String {
    format!(
        "<!doctype html>\n<html><head><meta charset=\"utf-8\"><title>{title}</title></head>\n\
         <body>\n<nav><a href=\"/\">Katabatic</a> <a href=\"/projects\">Projects</a> \
         <a href=\"/events\">Events</a></nav>\n{body}\n</body></html>\n"
    )
}

/// Everything that reaches a page from a file or a request goes through here.
pub fn escape(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&#39;")
}

fn render_projects(status: &Status) -> String {
    let mut out = String::from(
        "<table>\n<tr><th>Project</th><th>State</th><th>Held</th><th>Probe</th><th>Sweep</th>\
         <th>Backing off</th><th>Running</th><th>Older builds</th><th>Demand</th>\
         <th>External blockers</th><th>Held on route</th><th>Pin</th><th>Spindrift</th></tr>\n",
    );
    for project in &status.projects {
        out.push_str(&project_row(project));
    }
    out.push_str("</table>");
    out
}

fn project_row(project: &Project) -> String {
    let cells = [
        escape(&project.name),
        match (project.enabled, project.asleep) {
            (Some(true), true) => "enabled, asleep".into(),
            (Some(true), false) => "enabled".into(),
            (Some(false), _) => "disabled".into(),
            (None, _) => String::new(),
        },
        list(project.held.iter().map(held_cause)),
        probe(project),
        sweep(project),
        project
            .backing_off
            .as_ref()
            .map_or(String::new(), |backing| {
                let next = backing.next_trial.as_deref().map_or_else(
                    || "a Trial Child is running".to_string(),
                    |at| format!("next trial {}", escape(at)),
                );
                format!("{} failures; {next}", backing.failures)
            }),
        project.running.to_string(),
        list(
            project
                .older_build_children
                .iter()
                .map(|child| format!("Child {}: {}", child.child, escape(&child.build))),
        ),
        list(project.demand.iter().map(|(kind, demand)| {
            let count = match (demand.failed, demand.count) {
                (true, _) => "failed".to_string(),
                (false, Some(count)) => count.to_string(),
                (false, None) => "unknown".to_string(),
            };
            format!("{}: {count}, asked {}", escape(kind), escape(&demand.asked))
        })),
        list(project.external_blockers.iter().map(|blocker| {
            let mut text = format!("{} -> {}", escape(&blocker.issue), escape(&blocker.blocker));
            if let Some(owner) = &blocker.project {
                text.push_str(&format!(" ({})", escape(owner)));
            }
            text.push_str(&format!(", {}", escape(&blocker.state)));
            if let Some(error) = &blocker.error {
                text.push_str(&format!(": {}", escape(error)));
            }
            text
        })),
        project.held_on_route.to_string(),
        escape(project.pin.as_deref().unwrap_or("")),
        escape(project.spindrift_version.as_deref().unwrap_or("")),
    ];
    let mut row = String::from("<tr class=\"project\">");
    for cell in cells {
        row.push_str(&format!("<td>{cell}</td>"));
    }
    row.push_str("</tr>\n");
    row
}

fn list(items: impl Iterator<Item = String>) -> String {
    items.collect::<Vec<_>>().join("<br>")
}

fn probe(project: &Project) -> String {
    let interval = project
        .probe_interval_seconds
        .map_or(String::new(), |seconds| format!(", every {seconds}s"));
    let state = if project.probe_failed {
        "failing"
    } else {
        "ok"
    };
    format!("{state}{interval}")
}

fn sweep(project: &Project) -> String {
    let state = if project.sweep_failing {
        "failing"
    } else {
        "ok"
    };
    match &project.last_sweep {
        Some(last) => format!(
            "{state}; last ended {}, {}",
            escape(&last.ended),
            if last.succeeded {
                "succeeded"
            } else {
                "failed"
            }
        ),
        None => format!("{state}; none yet"),
    }
}

/// One Held cause, named by its `cause` key. Only the fields of the causes this Dashboard knows
/// are spelled out, so a cause added later still shows by name.
fn held_cause(cause: &serde_json::Value) -> String {
    let name = cause
        .get("cause")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("unknown cause");
    let mut text = escape(name);
    let strings = |value: &serde_json::Value| -> Vec<String> {
        value
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|item| item.as_str().map(escape))
            .collect()
    };
    match name {
        "credentials" => {
            let need: Vec<String> = cause
                .get("need")
                .and_then(serde_json::Value::as_array)
                .into_iter()
                .flatten()
                .map(|alternative| strings(alternative).join(" + "))
                .collect();
            text.push_str(&format!(": needs {}", need.join(" or ")));
            for file in cause
                .get("files")
                .and_then(serde_json::Value::as_array)
                .into_iter()
                .flatten()
            {
                let field = |key: &str| file.get(key).and_then(serde_json::Value::as_str);
                text.push_str(&format!(
                    "; {} {}",
                    escape(field("path").unwrap_or("")),
                    escape(field("problem").unwrap_or(""))
                ));
                if let Some(line) = file.get("line").and_then(serde_json::Value::as_u64) {
                    text.push_str(&format!(" at line {line}"));
                }
            }
        }
        "foreign-claim" => {
            let issues: Vec<String> = cause
                .get("issues")
                .and_then(serde_json::Value::as_array)
                .into_iter()
                .flatten()
                .map(|claimed| {
                    let field = |key: &str| claimed.get(key).and_then(serde_json::Value::as_str);
                    format!(
                        "{} {}",
                        escape(field("kind").unwrap_or("")),
                        escape(field("issue").unwrap_or(""))
                    )
                })
                .collect();
            text.push_str(&format!(": {}", issues.join(", ")));
            if let Some(history) = cause.get("history").and_then(serde_json::Value::as_str) {
                text.push_str(&format!(" ({})", escape(history)));
            }
            if let Some(at) = cause.get("stampedAt").and_then(serde_json::Value::as_str) {
                text.push_str(&format!(", stamped {}", escape(at)));
            }
        }
        _ => {}
    }
    text
}
