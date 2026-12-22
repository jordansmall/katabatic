use crate::http::Response;

pub fn route(path: &str) -> Response {
    match path {
        "/" => Response {
            status: 200,
            body: page("Katabatic", "<p>Read-only view of this State root.</p>"),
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
