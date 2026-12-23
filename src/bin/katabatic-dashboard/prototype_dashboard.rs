//! PROTOTYPE, throwaway: eight variants of the Dashboard's `/` page, switchable via
//! `?variant=A..H`, answering "what should a multi-Project Dashboard look like?". Live from one
//! JSON snapshot plus an offset-based log tail. Active only with KATABATIC_DASHBOARD_PROTOTYPE=1,
//! so tests and real builds keep the current page. Run it with `prototype-run.sh` beside this file.

use std::fs::OpenOptions;
use std::io::{Read, Seek, SeekFrom};
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::{Map, Value, json};

use crate::events;
use crate::http::Response;
use crate::logs;

const EVENTS: usize = 600;
/// One tail response never carries more than this; the client asks again from where it got to.
const MAX_CHUNK: u64 = 512 * 1024;

pub fn route(state_root: &Path, path: &str, query: &str) -> Option<Response> {
    std::env::var_os("KATABATIC_DASHBOARD_PROTOTYPE")?;
    match path {
        "/" => Some(Response::html(
            200,
            // `</` escaped so no string in the snapshot can close the script element.
            include_str!("prototype_dashboard.html").replacen(
                "/*INITIAL*/null",
                &snapshot(state_root).to_string().replace("</", "<\\/"),
                1,
            ),
        )),
        // Screenshot aid: `&wait=1` loads this image, holding the load event until tails have run.
        "/prototype/sleep" => {
            std::thread::sleep(std::time::Duration::from_millis(2500));
            None
        }
        "/prototype/state.json" => Some(json_response(snapshot(state_root))),
        _ => tail(state_root, path.strip_prefix("/prototype/tail")?, query),
    }
}

fn json_response(value: Value) -> Response {
    Response {
        status: 200,
        content_type: "application/json",
        body: serde_json::to_vec(&value).unwrap_or_default(),
        extra: "Cache-Control: no-store\r\n".into(),
    }
}

fn read_json(path: &Path) -> Result<Value, String> {
    let text = std::fs::read_to_string(path).map_err(|error| error.to_string())?;
    serde_json::from_str(&text).map_err(|error| error.to_string())
}

fn snapshot(state_root: &Path) -> Value {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    let (status, status_error) = match read_json(&state_root.join("status.json")) {
        Ok(value) => (value, Value::Null),
        Err(error) => (Value::Null, Value::String(error)),
    };
    let description = read_json(&state_root.join("applied/description.json"))
        .map(|d| pick_description(&d))
        .unwrap_or(Value::Null);
    let all = events::interpreted(state_root);
    let recent: Vec<Value> = all
        .iter()
        .skip(all.len().saturating_sub(EVENTS))
        .cloned()
        .map(Value::Object)
        .collect();
    // Children started earlier than the window still need their facts, so their own events are
    // kept whatever their age.
    let mut children: Vec<Value> = Vec::new();
    for event in &all {
        let kind = event.get("event").and_then(Value::as_str).unwrap_or("");
        if matches!(
            kind,
            "child-started" | "child-claimed" | "box-started" | "child-ended"
        ) {
            children.push(Value::Object(event.clone()));
        }
    }
    let mut urls = Map::new();
    for named in events::named_logs(state_root) {
        let url = logs::url(&named);
        let encoded = url.strip_prefix("/log").unwrap_or(&url).to_string();
        urls.insert(named, Value::String(encoded));
    }
    json!({
        "now": now,
        "status": status,
        "statusError": status_error,
        "description": description,
        "events": recent,
        "childEvents": children,
        "logs": urls,
    })
}

/// Only the settings a schedule estimate reads; the description holds paths the page needs not.
fn pick_description(description: &Value) -> Value {
    let host = &description["host"];
    let mut projects = Map::new();
    if let Some(map) = description["projects"].as_object() {
        for (name, project) in map {
            projects.insert(
                name.clone(),
                json!({
                    "awakeWindow": project["awakeWindow"],
                    "cap": project["cap"],
                    "weight": project["weight"],
                    "enabled": project["enabled"],
                    "modelAccount": project["modelAccount"],
                }),
            );
        }
    }
    json!({
        "probe": host["probe"],
        "boxCheckInterval": host["checkInterval"],
        "lateMergeSweep": host["lateMergeSweep"],
        "awakeWindow": host["awakeWindow"],
        "timeZone": host["timeZone"],
        "turnBound": host["child"]["turnBound"],
        "poolSize": host["pool"]["size"],
        "backingOff": host["backingOff"],
        "projects": projects,
    })
}

fn param(query: &str, key: &str) -> Option<u64> {
    query
        .split('&')
        .find_map(|pair| pair.strip_prefix(key)?.strip_prefix('=')?.parse().ok())
}

/// `/prototype/tail<encoded path>?from=N` or `?last=N`: the bytes of a log an event names, from
/// an offset, with the file's size in `X-Log-Size` so the client knows where to ask from next.
fn tail(state_root: &Path, encoded: &str, query: &str) -> Option<Response> {
    let wanted = format!("/log{encoded}");
    let named = events::named_logs(state_root)
        .into_iter()
        .find(|named| logs::url(named) == wanted)?;
    let missing = || Response {
        status: 404,
        content_type: "text/plain; charset=utf-8",
        body: b"missing".to_vec(),
        extra: String::new(),
    };
    let Ok(mut file) = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK | libc::O_CLOEXEC)
        .open(&named)
    else {
        return Some(missing());
    };
    let Ok(metadata) = file.metadata() else {
        return Some(missing());
    };
    if !metadata.is_file() {
        return Some(missing());
    }
    let size = metadata.len();
    let (start, reset) = match (param(query, "from"), param(query, "last")) {
        (Some(from), _) if from <= size => (from, false),
        (Some(_), _) => (0, true),
        (None, Some(last)) => (size.saturating_sub(last), false),
        (None, None) => (0, false),
    };
    let end = size.min(start + MAX_CHUNK);
    let mut body = vec![0u8; (end - start) as usize];
    if file.seek(SeekFrom::Start(start)).is_err() || file.read_exact(&mut body).is_err() {
        return Some(missing());
    }
    Some(Response {
        status: 200,
        content_type: "text/plain; charset=utf-8",
        body,
        extra: format!(
            "Cache-Control: no-store\r\nX-Log-Size: {size}\r\nX-Log-Start: {start}\r\nX-Log-End: {end}\r\nX-Log-Reset: {}\r\n",
            u8::from(reset)
        ),
    })
}
