//! A Pass log read as rows: what the agent said and did, without the stream-json envelope.

use serde_json::Value;

use crate::markup::escape;

pub(crate) struct Row {
    pub(crate) kind: &'static str,
    pub(crate) text: String,
}

/// The rows of `text`, or None when no line is a JSON object, so the log stays as written.
pub(crate) fn read(text: &str) -> Option<Vec<Row>> {
    let (rows, any_object) = scan(text);
    any_object.then_some(rows)
}

/// The rows of `text` whether or not any line is a JSON object; a line that is not one is a
/// "written" row.
pub(crate) fn all_rows(text: &str) -> Vec<Row> {
    scan(text).0
}

/// The list items for `rows`, one line each.
pub(crate) fn items(rows: &[Row]) -> String {
    rows.iter()
        .map(|row| {
            format!(
                "<li data-kind=\"{}\">{}</li>\n",
                row.kind,
                escape(&row.text)
            )
        })
        .collect()
}

fn scan(text: &str) -> (Vec<Row>, bool) {
    let mut any_object = false;
    let mut rows = Vec::new();
    for line in text.split_inclusive('\n') {
        // A line without its newline is still being written.
        let Some(line) = line.strip_suffix('\n') else {
            break;
        };
        let line = line.strip_suffix('\r').unwrap_or(line);
        match serde_json::from_str::<Value>(line) {
            Ok(Value::Object(event)) => {
                any_object = true;
                rows.extend(event_rows(&event));
            }
            _ => rows.push(Row {
                kind: "written",
                text: line.to_string(),
            }),
        }
    }
    (rows, any_object)
}

fn cut(text: &str, chars: usize) -> String {
    text.chars().take(chars).collect()
}

fn event_rows(event: &serde_json::Map<String, Value>) -> Vec<Row> {
    let str_of = |key: &str| event.get(key).and_then(Value::as_str);
    match str_of("type") {
        Some("assistant") => content(event).iter().filter_map(assistant_row).collect(),
        Some("user") => match event.get("message").and_then(|m| m.get("content")) {
            Some(Value::String(text)) => vec![Row {
                kind: "tool-result",
                text: cut(text, 240),
            }],
            _ => content(event)
                .iter()
                .filter(|item| item["type"] == "tool_result")
                .map(|item| result_row(&result_text(&item["content"])))
                .collect(),
        },
        Some("system") => {
            let subtype = str_of("subtype").unwrap_or("");
            if subtype == "thinking_tokens" {
                return Vec::new();
            }
            let who = if subtype.starts_with("task_") {
                "subagent"
            } else {
                "system"
            };
            let mut text = format!("{who} {subtype}");
            let non_empty = |key| str_of(key).filter(|value| !value.is_empty());
            for extra in [
                non_empty("model"),
                non_empty("description").or(non_empty("summary")),
            ]
            .into_iter()
            .flatten()
            {
                text.push_str(" · ");
                text.push_str(extra);
            }
            vec![Row {
                kind: "system",
                text,
            }]
        }
        Some("result") => vec![Row {
            kind: "system",
            text: format!("result {}", str_of("subtype").unwrap_or("")),
        }],
        _ => Vec::new(),
    }
}

fn content(event: &serde_json::Map<String, Value>) -> &[Value] {
    event
        .get("message")
        .and_then(|message| message.get("content"))
        .and_then(Value::as_array)
        .map_or(&[], Vec::as_slice)
}

fn assistant_row(item: &Value) -> Option<Row> {
    match item["type"].as_str()? {
        "text" => Some(Row {
            kind: "speech",
            text: item["text"].as_str()?.to_string(),
        }),
        "tool_use" => {
            let name = item["name"].as_str().unwrap_or("");
            let summary = ["description", "command", "file_path", "pattern", "prompt"]
                .iter()
                .find_map(|key| {
                    item["input"][key]
                        .as_str()
                        .filter(|value| !value.is_empty())
                });
            let text = match summary {
                Some(summary) => format!("→ {name}  {summary}"),
                None => format!("→ {name}"),
            };
            Some(Row {
                kind: "tool-call",
                text: cut(&text, 400),
            })
        }
        "thinking" => Some(Row {
            kind: "thinking",
            text: "(thinking)".to_string(),
        }),
        _ => None,
    }
}

fn result_text(content: &Value) -> String {
    match content {
        Value::String(text) => text.clone(),
        Value::Array(items) => items
            .iter()
            .filter_map(|item| item["text"].as_str())
            .collect::<Vec<_>>()
            .join(" "),
        Value::Null => String::new(),
        other => other.to_string(),
    }
}

fn result_row(text: &str) -> Row {
    let collapsed = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let text = if collapsed.is_empty() {
        "←".to_string()
    } else {
        format!("← {collapsed}")
    };
    Row {
        kind: "tool-result",
        text: cut(&text, 240),
    }
}
