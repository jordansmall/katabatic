use std::path::Path;

use crate::http::Response;
use crate::status::{self, Reading, Status};

pub fn route(state_root: &Path, path: &str) -> Response {
    match path {
        "/" => Response {
            status: 200,
            body: page("Katabatic", &overview(state_root)),
        },
        _ => Response {
            status: 404,
            body: page(
                "Not found",
                &format!("<p>No such page: {}</p>", escape(path)),
            ),
        },
    }
}

fn overview(state_root: &Path) -> String {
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
        Reading::Decoded(status) => render_status(&status),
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
    Response {
        status: 405,
        body: page("Method not allowed", "<p>This view only answers GET.</p>"),
    }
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
