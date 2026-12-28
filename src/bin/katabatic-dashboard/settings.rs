//! The Projects page's account of the settings that live in the Configuration flake: each
//! reads as a sentence, followed by the flake text that sets it. Display only; nothing here
//! writes. The status file is untrusted, so the sentences and snippets are built as plain text
//! and escaped once, when they become HTML.

use crate::markup::escape;
use katabatic::status_reader::{Project, Span};

const SET_IN_FLAKE: &str = "set in your Configuration flake, so change";

/// The Pool's sentence and flake text, as a block of HTML.
pub fn pool_block(size: u64) -> String {
    let slots = if size == 1 {
        "1 Slot"
    } else {
        &format!("{size} Slots")
    };
    block(
        &format!(
            "The Pool is {slots}, shared by every Project. It is {SET_IN_FLAKE} it there and Apply."
        ),
        &format!("pool.size = {size};"),
    )
}

/// A Project's sentence and flake text, as a block of HTML; empty while the status file does not
/// say whether the Project is enabled.
pub fn project_block(project: &Project) -> String {
    match project.enabled {
        Some(true) => block(&enabled_sentence(project), &enabled_snippet(project)),
        Some(false) => block(&disabled_sentence(project), &disabled_snippet(project)),
        None => String::new(),
    }
}

fn block(sentence: &str, snippet: &str) -> String {
    format!(
        "<div class=\"settings\"><p>{}</p><pre>{}</pre><button type=\"button\" class=\"copy\">Copy</button></div>\n",
        escape(sentence),
        escape(snippet)
    )
}

fn disabled_sentence(project: &Project) -> String {
    format!(
        "{} is turned off: Katabatic does not evaluate, build or check it. It is {SET_IN_FLAKE} it there and Apply.",
        project.name
    )
}

fn disabled_snippet(project: &Project) -> String {
    format!("{}.enabled = false;", attr_path(&project.name))
}

fn enabled_sentence(project: &Project) -> String {
    let mut sentences = vec![format!("{} is enabled.", project.name)];
    sentences.push(match project.cap {
        None => "It may run as many Children as the Pool allows.".to_string(),
        Some(1) => "It may run up to 1 Child at once.".to_string(),
        Some(cap) => format!("It may run up to {cap} Children at once."),
    });
    if let Some(weight) = project.weight {
        sentences.push(format!(
            "It has Weight {weight} when Projects compete for Slots."
        ));
    }
    match project.awake_window.as_deref() {
        None => {}
        Some([]) => sentences.push(
            "It has no Awake window of its own, so it is awake whenever the host is.".to_string(),
        ),
        Some(spans) => {
            let spans: Vec<String> = spans.iter().map(span_phrase).collect();
            sentences.push(format!(
                "It is awake only {}, inside the host's Awake window.",
                spans.join(", and ")
            ));
        }
    }
    format!(
        "{} These are {SET_IN_FLAKE} them there and Apply.",
        sentences.join(" ")
    )
}

/// `on Mon, Tue and Fri from 09:00 to 17:30`, `every day from 22:00 to 06:00 the next day`.
fn span_phrase(span: &Span) -> String {
    let days = match span.days.as_deref() {
        None => "every day".to_string(),
        Some([]) => "on no day".to_string(),
        Some(days) => {
            let days: Vec<String> = days.iter().map(|day| capitalised(day)).collect();
            match days.split_last() {
                Some((last, rest)) if !rest.is_empty() => {
                    format!("on {} and {last}", rest.join(", "))
                }
                _ => format!("on {}", days.join("")),
            }
        }
    };
    // `HH:MM` compares as text; the Configuration flake's options refuse any other form.
    let (start, end) = (&span.start, &span.end);
    let times = match end.cmp(start) {
        std::cmp::Ordering::Less => format!("from {start} to {end} the next day"),
        std::cmp::Ordering::Equal => format!("for 24 hours from {start}"),
        std::cmp::Ordering::Greater => format!("from {start} to {end}"),
    };
    format!("{days} {times}")
}

fn capitalised(word: &str) -> String {
    let mut chars = word.chars();
    chars.next().map_or_else(String::new, |first| {
        first.to_uppercase().chain(chars).collect()
    })
}

fn enabled_snippet(project: &Project) -> String {
    let mut lines = vec![
        format!("{} = {{", attr_path(&project.name)),
        "  enabled = true;".to_string(),
    ];
    if let Some(weight) = project.weight {
        lines.push(format!("  weight = {weight};"));
    }
    lines.push(match project.cap {
        Some(cap) => format!("  cap = {cap};"),
        None => "  cap = null;".to_string(),
    });
    match project.awake_window.as_deref() {
        None => {}
        Some([]) => lines.push("  awakeWindow = [ ];".to_string()),
        Some(spans) => {
            lines.push("  awakeWindow = [".to_string());
            for span in spans {
                lines.push(format!("    {}", span_attrs(span)));
            }
            lines.push("  ];".to_string());
        }
    }
    lines.push("};".to_string());
    lines.join("\n")
}

/// `days` is left out when null: the option's default is every day.
fn span_attrs(span: &Span) -> String {
    let mut attrs = format!(
        "{{ start = {}; end = {};",
        nix_string(&span.start),
        nix_string(&span.end)
    );
    if let Some(days) = &span.days {
        let days: Vec<String> = days.iter().map(|day| nix_string(day)).collect();
        attrs.push_str(&format!(" days = [ {} ];", days.join(" ")));
    }
    attrs.push_str(" }");
    attrs
}

/// `projects.demo`, or `projects."my.proj"` when the name is not a plain Nix identifier.
fn attr_path(name: &str) -> String {
    const KEYWORDS: [&str; 10] = [
        "assert", "else", "if", "in", "inherit", "let", "or", "rec", "then", "with",
    ];
    let mut bytes = name.bytes();
    let plain = bytes
        .next()
        .is_some_and(|first| first.is_ascii_alphabetic() || first == b'_')
        && bytes.all(|b| b.is_ascii_alphanumeric() || b"_'-".contains(&b))
        && !KEYWORDS.contains(&name);
    if plain {
        format!("projects.{name}")
    } else {
        format!("projects.{}", nix_string(name))
    }
}

/// A Nix string literal; `${` would open an interpolation, so it is escaped along with `\` and `"`.
fn nix_string(text: &str) -> String {
    let mut out = String::from("\"");
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '$' if chars.peek() == Some(&'{') => out.push_str("\\$"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn project(json: serde_json::Value) -> Project {
        serde_json::from_value(json).unwrap()
    }

    fn span(start: &str, end: &str, days: Option<&[&str]>) -> Span {
        Span {
            start: start.into(),
            end: end.into(),
            days: days.map(|days| days.iter().map(|day| (*day).to_string()).collect()),
        }
    }

    #[test]
    fn a_span_by_day_list_and_time() {
        let days = ["mon", "tue", "fri"];
        assert_eq!(
            span_phrase(&span("09:00", "17:30", Some(&days))),
            "on Mon, Tue and Fri from 09:00 to 17:30"
        );
        assert_eq!(
            span_phrase(&span("09:00", "17:30", Some(&["sat", "sun"]))),
            "on Sat and Sun from 09:00 to 17:30"
        );
        assert_eq!(
            span_phrase(&span("09:00", "17:30", Some(&["wed"]))),
            "on Wed from 09:00 to 17:30"
        );
    }

    #[test]
    fn a_span_with_no_days_is_every_day() {
        assert_eq!(
            span_phrase(&span("09:00", "17:30", None)),
            "every day from 09:00 to 17:30"
        );
    }

    #[test]
    fn a_span_crossing_midnight_ends_the_next_day() {
        assert_eq!(
            span_phrase(&span("22:00", "06:00", None)),
            "every day from 22:00 to 06:00 the next day"
        );
    }

    #[test]
    fn a_span_ending_where_it_starts_lasts_24_hours() {
        assert_eq!(
            span_phrase(&span("08:00", "08:00", Some(&["mon"]))),
            "on Mon for 24 hours from 08:00"
        );
    }

    #[test]
    fn several_spans_are_joined_with_and() {
        let p = project(
            serde_json::json!({"name": "demo", "enabled": true, "weight": 1,
            "awakeWindow": [
                {"start": "09:00", "end": "10:00", "days": null},
                {"start": "11:00", "end": "12:00", "days": ["sun"]},
            ]}),
        );
        assert!(
            enabled_sentence(&p).contains(
                "is awake only every day from 09:00 to 10:00, and on Sun from 11:00 to 12:00, inside the host's Awake window."
            ),
            "{}",
            enabled_sentence(&p)
        );
    }

    #[test]
    fn a_cap_of_one_is_singular_and_none_is_the_pool() {
        let one = project(serde_json::json!({"name": "d", "enabled": true, "cap": 1}));
        assert!(enabled_sentence(&one).contains("may run up to 1 Child at once"));
        assert!(enabled_snippet(&one).contains("cap = 1;"));
        let none = project(serde_json::json!({"name": "d", "enabled": true, "cap": null}));
        assert!(enabled_sentence(&none).contains("may run as many Children as the Pool allows"));
        assert!(enabled_snippet(&none).contains("cap = null;"));
    }

    #[test]
    fn an_unknown_weight_or_window_is_left_out() {
        let p = project(serde_json::json!({"name": "d", "enabled": true}));
        assert_eq!(
            enabled_sentence(&p),
            "d is enabled. It may run as many Children as the Pool allows. These are set in your Configuration flake, so change them there and Apply."
        );
        let snippet = enabled_snippet(&p);
        assert!(
            !snippet.contains("weight") && !snippet.contains("awakeWindow"),
            "{snippet}"
        );
    }

    #[test]
    fn an_empty_window_is_awake_whenever_the_host_is() {
        let p = project(
            serde_json::json!({"name": "d", "enabled": true, "weight": 2, "awakeWindow": []}),
        );
        assert!(
            enabled_sentence(&p).contains(
                "It has Weight 2 when Projects compete for Slots. It has no Awake window of its own, so it is awake whenever the host is."
            )
        );
        assert!(enabled_snippet(&p).contains("  awakeWindow = [ ];\n"));
    }

    #[test]
    fn the_snippet_lays_out_the_spans_as_the_flake_takes_them() {
        let p = project(
            serde_json::json!({"name": "demo", "enabled": true, "weight": 3,
            "cap": 2, "awakeWindow": [
                {"start": "09:00", "end": "17:30", "days": ["mon", "tue", "fri"]},
                {"start": "22:00", "end": "06:00", "days": null},
            ]}),
        );
        assert_eq!(
            enabled_snippet(&p),
            "projects.demo = {\n  enabled = true;\n  weight = 3;\n  cap = 2;\n  awakeWindow = [\n    { start = \"09:00\"; end = \"17:30\"; days = [ \"mon\" \"tue\" \"fri\" ]; }\n    { start = \"22:00\"; end = \"06:00\"; }\n  ];\n};"
        );
    }

    #[test]
    fn the_pool_counts_its_slots() {
        assert!(pool_block(1).contains("The Pool is 1 Slot, shared"));
        assert!(pool_block(4).contains("The Pool is 4 Slots, shared"));
        assert!(pool_block(4).contains("<pre>pool.size = 4;</pre>"));
    }

    #[test]
    fn a_name_that_is_not_an_identifier_is_a_quoted_attribute() {
        assert_eq!(attr_path("demo"), "projects.demo");
        assert_eq!(attr_path("_a'b-c9"), "projects._a'b-c9");
        assert_eq!(attr_path("my.proj"), "projects.\"my.proj\"");
        assert_eq!(attr_path("9lives"), "projects.\"9lives\"");
        assert_eq!(attr_path(""), "projects.\"\"");
        assert_eq!(attr_path("if"), "projects.\"if\"");
        assert_eq!(attr_path("a\\b\"c${d}"), "projects.\"a\\\\b\\\"c\\${d}\"");
        assert_eq!(attr_path("a$b"), "projects.\"a$b\"");
    }

    #[test]
    fn a_disabled_project_is_turned_off() {
        let p = project(serde_json::json!({"name": "my.proj", "enabled": false}));
        assert!(
            project_block(&p)
                .contains("my.proj is turned off: Katabatic does not evaluate, build or check it.")
        );
        assert!(project_block(&p).contains("projects.&quot;my.proj&quot;.enabled = false;"));
    }

    #[test]
    fn a_project_of_unknown_enabled_has_no_block() {
        let p = project(serde_json::json!({"name": "d"}));
        assert_eq!(project_block(&p), "");
    }

    #[test]
    fn everything_from_the_status_file_is_escaped() {
        let p = project(
            serde_json::json!({"name": "<b>x", "enabled": true, "weight": 1,
            "awakeWindow": [{"start": "<i>", "end": "<u>", "days": ["<s>"]}]}),
        );
        let html = project_block(&p);
        for raw in ["<b>", "<i>", "<u>", "<s>"] {
            assert!(!html.contains(raw), "{raw}: {html}");
        }
        assert!(html.contains("&lt;b&gt;x is enabled"), "{html}");
    }
}
