use std::path::Path;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use katabatic::events::parse_rfc3339;

use crate::api;
use crate::assets;
use crate::child;
use crate::history;
use crate::http::{Actions, Response};
use crate::ledger;
use crate::logs;
// Only for the untouched `use super::…` imports in `tests`, so they still resolve.
#[cfg(test)]
use crate::markup::external_link;
use crate::markup::{escape, is_plain};
use crate::parts;
use crate::projects;
use crate::query::{Look, Offset, Query, Side, Theme};
use crate::read_model::{self, Explanation};
// `pub(crate)` only so the untouched `crate::pages::STYLE` in Parts' test still resolves.
pub(crate) use crate::style::STYLE;
use crate::usage;
use crate::wording::{ago, utc_note};
use katabatic::status_reader::{self, Project, Reading, Status};

/// `query` is the raw text after `?`.
#[expect(clippy::too_many_arguments)]
pub fn route(
    state_root: &Path,
    default_look: Look,
    path: &str,
    query: &str,
    range: Option<&str>,
    readable: bool,
    if_none_match: Option<&str>,
    actions: &Actions,
    now: SystemTime,
) -> Response {
    let query = Query::parse(query).with_default_look(default_look);
    match path {
        _ if api::is_api_path(path) => {
            api::route(state_root, path, &query, actions, if_none_match, now)
        }
        "/" => root(state_root, &query, actions, now),
        // Today's page keeps its controls, which the app's page does not have yet.
        "/projects" if actions.token.is_none() => app_page(
            state_root,
            &query,
            actions,
            now,
            200,
            "Projects",
            Inline::Projects,
        ),
        "/projects" => {
            let offset = Offset::from_query(&query);
            // One read, so the header's age and the cards describe the same file.
            let reading = shown(status_reader::read(state_root));
            let model = read_model::open(state_root);
            let (status, body) = match &reading {
                Ok(status) => (
                    Some(&**status),
                    projects::render(
                        status,
                        &query,
                        offset,
                        now,
                        model.as_ref(),
                        offered(state_root, actions).as_ref(),
                    ),
                ),
                Err(explanation) => (None, explanation.clone()),
            };
            Response::html(
                200,
                page_with(
                    status,
                    path,
                    &query,
                    "Projects",
                    Some(NavEntry::Projects),
                    LEDGER_SCRIPT,
                    &body,
                    now,
                ),
            )
        }
        "/events" => app_page(
            state_root,
            &query,
            actions,
            now,
            200,
            "Events",
            Inline::Events,
        ),
        _ => child_page(state_root, &query, path, now)
            .or_else(|| match logs::serve(state_root, path, range, readable) {
                Ok(served) => served,
                // Not 200: a client fetching a log must not take the explanation for its bytes.
                Err(unavailable) => Some(Response::html(
                    503,
                    page(
                        state_root,
                        path,
                        &query,
                        "Log unavailable",
                        None,
                        "",
                        &unavailable.explanation(),
                        now,
                    ),
                )),
            })
            // The app names the address itself, from its own path.
            .unwrap_or_else(|| {
                app_page(
                    state_root,
                    &query,
                    actions,
                    now,
                    404,
                    "Not found",
                    Inline::Nothing,
                )
            }),
    }
}

/// `/child/<identity>`, the identity `children_v1` keys the Child by.
fn child_page(state_root: &Path, query: &Query, path: &str, now: SystemTime) -> Option<Response> {
    let id = path.strip_prefix("/child/")?;
    if !is_plain(id) {
        return None;
    }
    let status = shown(status_reader::read(state_root)).ok();
    let removal_days = status
        .as_deref()
        .and_then(|status| status.katabatic.removal_days());
    let mut title = "Child".to_string();
    let body = match read_model::open(state_root) {
        Ok(model) => match model.child(id) {
            Ok(Some(facts)) => {
                title = format!("Child {} of {}", facts.number, facts.project);
                match model.image_builds(id) {
                    Ok(image_builds) => {
                        child::render(&facts, &image_builds, removal_days, query, now)
                    }
                    Err(unavailable) => unavailable.explanation(),
                }
            }
            Ok(None) => return None,
            Err(unavailable) => unavailable.explanation(),
        },
        Err(unavailable) => unavailable.explanation(),
    };
    let under_nav = header(path, query, status.as_deref(), now);
    Some(Response::html(
        200,
        layout(&title, query, None, "", LEDGER_SCRIPT, &under_nav, &body),
    ))
}

/// Re-fetches the Ledger every few seconds and swaps the result in; the file says what it keeps.
pub(super) const LEDGER_SCRIPT: &str = include_str!("ledger.js");

/// What the actions' forms need, or `None` with actions off. Read per render, so the buttons
/// follow Katabatic starting and stopping.
fn offered<'a>(state_root: &Path, actions: &'a Actions) -> Option<ledger::Offered<'a>> {
    actions.token.as_deref().map(|token| ledger::Offered {
        token,
        unavailable: match katabatic::lock::running(state_root) {
            katabatic::lock::Running::Process(_) | katabatic::lock::Running::OutsideNamespace => {
                None
            }
            running => Some(running.message(state_root)),
        },
    })
}

/// The Ledger, with the status file's age in the header, then History; when the status file
/// cannot be shown, why in place of the Headline, Slots, Projects and Running, with Last 24 hours
/// and History still following.
fn root(state_root: &Path, query: &Query, actions: &Actions, now: SystemTime) -> Response {
    let offset = Offset::from_query(query);
    let filter = history::Filter::from_query(query);
    let model = read_model::open(state_root);
    let history_data = model
        .as_ref()
        .map_err(|unavailable| unavailable.explanation())
        .and_then(|model| {
            model
                .history(
                    filter.history_filter(),
                    query.get("open"),
                    query.before(),
                    query.through(),
                    query.page_size(),
                )
                .map_err(|unavailable| unavailable.explanation())
        });
    let history = |removal_days, projects: &[Project]| match &history_data {
        Ok(data) => history::render(data, &filter, query, now, offset, removal_days, projects),
        Err(explanation) => history::unavailable(explanation),
    };
    let offered = offered(state_root, actions);
    let html = match shown(status_reader::read(state_root)) {
        Ok(status) => {
            let history = history(status.katabatic.removal_days(), &status.projects);
            layout(
                "Katabatic",
                query,
                Some(NavEntry::Ledger),
                "ledger",
                LEDGER_SCRIPT,
                &header("/", query, Some(&status), now),
                &format!(
                    "{}\n{history}",
                    ledger::render(
                        &status,
                        query,
                        now,
                        offset,
                        &usage_section(model.as_ref(), status.pool.size, offset, now),
                        model.as_ref(),
                        offered.as_ref(),
                    )
                ),
            )
        }
        Err(explanation) => {
            // Without the status file pruned cannot be told from missing, so absent logs read as missing.
            let history = history(None, &[]);
            layout(
                "Katabatic",
                query,
                Some(NavEntry::Ledger),
                "ledger",
                LEDGER_SCRIPT,
                &header("/", query, None, now),
                &format!(
                    "{explanation}{}\n{history}",
                    usage_section(model.as_ref(), None, offset, now)
                ),
            )
        }
    };
    Response::html(200, html)
}

/// What sits under the nav on every page: the status file's age when `status` is the file as
/// decoded, then the Look menu, the theme control and the UTC note. The Look and theme links
/// lead back to `path` with its own query.
fn header(path: &str, query: &Query, status: Option<&Status>, now: SystemTime) -> String {
    // The 404 page passes the raw request path; a leading `//` or `/\` would make the
    // self-links protocol-relative and leave this host.
    let path = format!("/{}", path.trim_start_matches(['/', '\\']));
    let path = path.as_str();
    let (theme, look) = (Theme::from_query(query), Look::from_query(query));
    let switch = format!(
        "{}{}{}{}",
        look_menu(path, query, look),
        theme_control(path, query, theme, look),
        live_control(path, query),
        utc_note(Offset::from_query(query))
    );
    match status {
        Some(status) => format!(
            "<div>\n{}{switch}</div>\n",
            age_paragraph(&age_line(status, now), status_epoch(status))
        ),
        None => switch,
    }
}

/// The Last 24 hours section, worked out from the Events database as of now; without a Pool size
/// the bars are scaled to the busiest half hour. Says why in place when there is no read model.
fn usage_section(
    model: Result<&read_model::ReadModel, &read_model::Unavailable>,
    pool_size: Option<u64>,
    offset: Option<Offset>,
    now: SystemTime,
) -> String {
    let now = now
        .duration_since(SystemTime::UNIX_EPOCH)
        .map_or(0, |since| i64::try_from(since.as_secs()).unwrap_or(0));
    match model
        .map_err(|unavailable| unavailable.explanation())
        .and_then(|model| {
            model
                .spans(usage::window_start(now))
                .map_err(|unavailable| unavailable.explanation())
        }) {
        Ok(spans) => usage::render(
            &usage::build(now, &spans.children, spans.oldest, pool_size),
            offset,
        ),
        Err(explanation) => usage::unavailable(&explanation),
    }
}

/// The Projects the status file names, none when it cannot be read: the names the Events filter
/// offers besides those of the rows themselves.
pub(crate) fn status_projects(state_root: &Path) -> Vec<String> {
    shown(status_reader::read(state_root))
        .map(|status| status.projects.iter().map(|p| p.name.clone()).collect())
        .unwrap_or_default()
}

/// The decoded status, or the page body that says why there is none.
fn shown(reading: Reading) -> Result<Box<Status>, String> {
    Err(match reading {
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
        Reading::Decoded(status) => return Ok(status),
    })
}

/// Whole epoch seconds of the instant `status.at` names, when it parses and is not before the epoch.
pub(crate) fn status_epoch(status: &Status) -> Option<u64> {
    let written = parse_rfc3339(status.at.as_deref()?)?;
    Some(written.duration_since(UNIX_EPOCH).ok()?.as_secs())
}

fn age_line(status: &Status, now: SystemTime) -> String {
    let Some(at) = status.at.as_deref() else {
        return "Status written at an unknown time".into();
    };
    let Some(written) = parse_rfc3339(at) else {
        return format!("Status written at an unreadable time: {}", escape(at));
    };
    // A status written in the future (a clock set back) is as fresh as one can be.
    let age = now.duration_since(written).unwrap_or(Duration::ZERO);
    format!("Status written {}", ago(age))
}

/// `path` and `query` are the request's, so the 405 page carries the same header.
pub fn method_not_allowed(
    state_root: &Path,
    default_look: Look,
    path: &str,
    query: &str,
    now: SystemTime,
) -> Response {
    Response::html(
        405,
        page(
            state_root,
            path,
            &Query::parse(query).with_default_look(default_look),
            "Method not allowed",
            None,
            "",
            "<p>This view only answers GET.</p>",
            now,
        ),
    )
}

/// Writes a value block once, so a variant shares it between its media query and its pin.
/// A page that is not the Ledger; the status file is read for the header's age.
#[expect(clippy::too_many_arguments)]
fn page(
    state_root: &Path,
    path: &str,
    query: &Query,
    title: &str,
    current: Option<NavEntry>,
    script: &str,
    body: &str,
    now: SystemTime,
) -> String {
    let status = shown(status_reader::read(state_root)).ok();
    page_with(
        status.as_deref(),
        path,
        query,
        title,
        current,
        script,
        body,
        now,
    )
}

/// `status` is the decoded status file when there is one to show.
#[expect(clippy::too_many_arguments)]
fn page_with(
    status: Option<&Status>,
    path: &str,
    query: &Query,
    title: &str,
    current: Option<NavEntry>,
    script: &str,
    body: &str,
    now: SystemTime,
) -> String {
    let under_nav = header(path, query, status, now);
    layout(title, query, current, "", script, &under_nav, body)
}

/// The pages the header's nav links to.
#[derive(Clone, Copy, PartialEq, Eq)]
enum NavEntry {
    Ledger,
    Projects,
    Events,
}

/// The header's nav; its links carry only the settings, never another page's own parameters.
fn nav(query: &Query, current: Option<NavEntry>) -> String {
    let settings = query.settings();
    let links: Vec<String> = [
        (NavEntry::Ledger, "/", "Katabatic"),
        (NavEntry::Projects, "/projects", "Projects"),
        (NavEntry::Events, "/events", "Events"),
    ]
    .iter()
    .map(|&(entry, path, label)| {
        let mark = if current == Some(entry) {
            " aria-current=\"page\""
        } else {
            ""
        };
        format!(
            "<a href=\"{}\"{mark}>{label}</a>",
            escape(&format!("{path}{settings}"))
        )
    })
    .collect();
    format!("<nav>{}</nav>", links.join(" "))
}

/// `age` is already escaped text.
fn age_paragraph(age: &str, written: Option<u64>) -> String {
    let written = written.map_or_else(String::new, |secs| format!(" data-ago=\"{secs}\""));
    format!(
        "<p data-part=\"{}\"{written}>{age}</p>\n",
        parts::STATUS_AGE.name()
    )
}

/// The header's toggle for live updates: a link to pause them, or when `live=off` is set a note
/// that they are paused and a link to resume. Both lead back to `path` with its own query, `live`
/// set to `off` or every `live` segment dropped.
fn live_control(path: &str, query: &Query) -> String {
    if query.get("live") == Some("off") {
        let href = format!("{path}{}", query.with("live", None));
        format!(
            "<p data-part=\"{}\">Updates paused. <a href=\"{}\">Resume updates</a></p>\n",
            parts::LIVE.name(),
            escape(&href)
        )
    } else {
        let href = format!("{path}{}", query.with("live", Some("off")));
        format!(
            "<p data-part=\"{}\"><a href=\"{}\">Pause updates</a></p>\n",
            parts::LIVE.name(),
            escape(&href)
        )
    }
}

/// A disclosure listing every look as a plain link; the current one is marked.
fn look_menu(path: &str, query: &Query, current: Look) -> String {
    let entries: String = Look::ALL
        .iter()
        .map(|&look| {
            // The default look's address is the shortest: it has no `look` at all.
            let chosen = (look != query.default_look()).then(|| look.query_value());
            let href = format!("{path}{}", query.with("look", chosen));
            let mark = if look == current {
                " aria-current=\"true\""
            } else {
                ""
            };
            format!(
                "<li><a href=\"{}\"{mark}>{}</a></li>",
                escape(&href),
                look.name()
            )
        })
        .collect();
    format!(
        "<details aria-label=\"Look\" data-part=\"{}\"><summary>Look: {}</summary>\n<ul>{entries}</ul></details>\n",
        parts::LOOK.name(),
        current.name()
    )
}

/// The Theme switch, or for a look with one side only that side's icon, not a link: its page
/// ignores the pin, but links keep `theme` so a look with both sides restores it.
fn theme_control(path: &str, query: &Query, theme: Theme, look: Look) -> String {
    match look.one_side() {
        Some(side) => one_side_pill(side),
        None => theme_switch(path, query, theme),
    }
}

/// The fixed icon of a one-sided look; the span names it, as the link's label names the switch.
fn one_side_pill(side: Side) -> String {
    // The wrapper paragraph cannot carry a name, so the icon's name says what it is the theme
    // of; the tooltip keeps the bare note it always showed.
    let note = side.note();
    format!(
        "<p data-part=\"{}\"><span role=\"img\" aria-label=\"Theme: {note}\" title=\"{note}\">{}</span></p>\n",
        parts::THEME.name(),
        theme_icon(side.theme())
    )
}

/// A plain link to the next theme step, drawn as the icon of the current setting.
fn theme_switch(path: &str, query: &Query, theme: Theme) -> String {
    let href = format!("{path}{}", query.with("theme", theme.next().value()));
    // One text for both the accessible name and the tooltip: the icon carries no words.
    let name = format!("Theme: {}. Switch to {}", theme.name(), theme.next().name());
    format!(
        "<p data-part=\"{}\"><a href=\"{}\" title=\"{name}\" aria-label=\"{name}\">{}</a></p>\n",
        parts::THEME.name(),
        escape(&href),
        theme_icon(theme)
    )
}

/// A line drawing in the text colour; no `<title>`, which would add words to the link's text.
fn theme_icon(theme: Theme) -> &'static str {
    match theme {
        Theme::Light => concat!(
            "<svg viewBox=\"0 0 16 16\" width=\"16\" height=\"16\" fill=\"none\" stroke=\"currentColor\" ",
            "stroke-width=\"1.5\" stroke-linecap=\"round\" aria-hidden=\"true\">",
            "<circle cx=\"8\" cy=\"8\" r=\"3\"/>",
            "<path d=\"M8 1.5v1.5M8 13v1.5M1.5 8H3M13 8h1.5M3.4 3.4l1.1 1.1M11.5 11.5l1.1 1.1M3.4 12.6l1.1-1.1M11.5 4.5l1.1-1.1\"/>",
            "</svg>"
        ),
        Theme::Dark => concat!(
            "<svg viewBox=\"0 0 16 16\" width=\"16\" height=\"16\" fill=\"none\" stroke=\"currentColor\" ",
            "stroke-width=\"1.5\" stroke-linejoin=\"round\" aria-hidden=\"true\">",
            "<path d=\"M13.5 9.5A5.5 5.5 0 1 1 6.5 2.5a4.5 4.5 0 0 0 7 7z\"/>",
            "</svg>"
        ),
        Theme::Auto => concat!(
            "<svg viewBox=\"0 0 16 16\" width=\"16\" height=\"16\" fill=\"none\" stroke=\"currentColor\" ",
            "stroke-width=\"1.5\" aria-hidden=\"true\">",
            "<circle cx=\"8\" cy=\"8\" r=\"5.5\"/>",
            "<path d=\"M8 2.5a5.5 5.5 0 0 1 0 11z\" fill=\"currentColor\"/>",
            "</svg>"
        ),
    }
}

/// The pin the query puts on `<html>` and the `color-scheme` it declares.
fn theme_attr(query: &Query) -> (&'static str, &'static str) {
    // A one-sided look writes no pin: there is nothing to choose between.
    match (Look::from_query(query).one_side(), Theme::from_query(query)) {
        (Some(Side::Light), _) => ("", "light"),
        (Some(Side::Dark), _) => ("", "dark"),
        (None, Theme::Auto) => ("", "light dark"),
        (None, Theme::Light) => (" data-theme=\"light\"", "light"),
        (None, Theme::Dark) => (" data-theme=\"dark\"", "dark"),
    }
}

/// The look the query names on `<html>`; none for the Ledger's own.
fn look_attr(query: &Query) -> String {
    Look::from_query(query)
        .value()
        .map_or(String::new(), |value| format!(" data-look=\"{value}\""))
}

/// What the app's page may load and do: only the Dashboard's own scripts, styles and
/// connections. The stylesheet has no `url(`, so nothing wider is needed.
const APP_CONTENT_SECURITY_POLICY: &str = "default-src 'none'; script-src 'self'; \
    style-src 'self'; connect-src 'self'; img-src 'self'; base-uri 'none'; form-action 'self'; \
    frame-ancestors 'none'";

/// A JSON answer as the text of an inert script block.
fn inert_json(body: Vec<u8>) -> String {
    let json = String::from_utf8(body).expect("JSON is UTF-8");
    // `<` ends a script element's text if it begins `</script`; U+2028/2029 end a line in
    // older JavaScript. All occur only inside JSON strings, where the escape reads back the same.
    json.replace('<', "\\u003c")
        .replace('\u{2028}', "\\u2028")
        .replace('\u{2029}', "\\u2029")
}

/// What the app's page carries besides the Live view.
enum Inline {
    /// The Events list its query asks for, left out when it is not a 200: the app then asks.
    Events,
    /// The Projects resource, which has no query.
    Projects,
    /// A page that has no list to draw first: one with no page at that address.
    Nothing,
}

/// The page the app draws: the Live view as an inert JSON block, the stylesheet, the blocking
/// first-frame script and the bundle, with nothing inline that runs. It names its build on
/// `<html>`, and carries the list its page draws, with that list's `ETag`, as a second block
/// (`events` or `projects`), so the first view arrives filled in.
fn app_page(
    state_root: &Path,
    query: &Query,
    actions: &Actions,
    now: SystemTime,
    status: u16,
    title: &str,
    inline: Inline,
) -> Response {
    let live = inert_json(api::live(state_root, actions, now).body);
    let (id, listed) = match inline {
        Inline::Events => ("events", api::events_with_etag(state_root, query)),
        Inline::Projects => ("projects", Some(api::projects_with_etag(state_root))),
        Inline::Nothing => ("", None),
    };
    let list = listed.map_or(String::new(), |(etag, body)| {
        format!(
            "<script type=\"application/json\" id=\"{id}\" data-etag=\"{}\">{}</script>\n",
            escape(&etag),
            inert_json(body)
        )
    });
    // Only the configured default is drawn here: the first-frame script puts the reader's own
    // Look and theme on the root element, from their storage and the link's `look`.
    let configured = Query::parse("").with_default_look(query.default_look());
    let (html_attr, scheme) = theme_attr(&configured);
    let default_look = configured.default_look().query_value();
    // A meta element is inert under the page's policy; the token stays out of the Live block,
    // which the app polls.
    let token = actions.token.as_deref().map_or(String::new(), |token| {
        format!(
            "<meta name=\"katabatic-token\" content=\"{}\">\n",
            escape(token)
        )
    });
    let mut response = Response::html(
        status,
        format!(
            "<!doctype html>\n<html lang=\"en\"{html_attr}{} data-default-look=\"{default_look}\" data-build=\"{}\">\
             <head><meta charset=\"utf-8\">\n\
             <meta name=\"color-scheme\" content=\"{scheme}\">\n<title>{title}</title>\n\
             {token}<script src=\"{}\"></script>\n\
             <link rel=\"stylesheet\" href=\"{}\">\n\
             <script type=\"module\" src=\"{}\"></script></head>\n\
             <body>\n<script type=\"application/json\" id=\"live\">{live}</script>\n{list}\
             <div id=\"app\"></div>\n</body></html>\n",
            look_attr(&configured),
            env!("KATABATIC_BUILD"),
            assets::FIRST_FRAME.path,
            assets::STYLESHEET.path,
            assets::APP.path,
        ),
    );
    response.headers.push((
        "Content-Security-Policy",
        APP_CONTENT_SECURITY_POLICY.to_string(),
    ));
    response
}

/// `data_page` names the page on `<body>` for CSS to key on, or is empty for none.
/// `script` is inline JavaScript for the head, or empty for a page that has none.
/// A `body` holding its own `<h1>` is left to it; any other gets a hidden one naming the page.
fn layout(
    title: &str,
    query: &Query,
    current: Option<NavEntry>,
    data_page: &str,
    script: &str,
    under_nav: &str,
    body: &str,
) -> String {
    let nav = nav(query, current);
    let (html_attr, scheme) = theme_attr(query);
    let look_attr = look_attr(query);
    let body_attr = if data_page.is_empty() {
        String::new()
    } else {
        format!(" data-page=\"{data_page}\"")
    };
    let h1 = if body.contains("<h1") {
        String::new()
    } else {
        format!("<h1 class=\"visually-hidden\">{}</h1>\n", escape(title))
    };
    let script = if script.is_empty() {
        String::new()
    } else {
        format!("<script type=\"module\">\n{script}</script>\n")
    };
    format!(
        "<!doctype html>\n<html lang=\"en\"{html_attr}{look_attr}><head><meta charset=\"utf-8\">\n\
         <meta name=\"color-scheme\" content=\"{scheme}\">\n<title>{}</title>\n\
         {script}<style>\n{STYLE}</style></head>\n\
         <body{body_attr}>\n<header>\n{nav}\n{under_nav}</header>\n<main>\n{h1}{body}\n</main>\n</body></html>\n",
        escape(title)
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A State root removed on drop, so a failed assertion leaves nothing behind.
    struct TempRoot(std::path::PathBuf);

    impl TempRoot {
        fn new(label: &str) -> Self {
            let nanos = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos();
            let root = std::env::temp_dir().join(format!(
                "katabatic-dashboard-{label}-{}-{nanos}",
                std::process::id()
            ));
            std::fs::create_dir_all(&root).unwrap();
            Self(root)
        }
    }

    impl Drop for TempRoot {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn every_part_of_a_page_tells_the_time_from_the_one_now_the_route_is_given() {
        use katabatic::events::{Event, Writer};
        use katabatic::status::{
            Applied, ChildStatus, Katabatic, LogRemoval, Pool, Slot, SlotState, Status as Written,
        };
        let root = TempRoot::new("pages-now");
        let root = root.0.as_path();
        let running_id = "01945f2c-0000-7000-8000-000000000001";
        let earlier_id = "01945f2c-0000-7000-8000-000000000002";
        let gone_log = "/nonexistent/katabatic/child.log";
        let status = Written {
            katabatic: Katabatic {
                spindrift_version: "1.4.2".into(),
                configuration_revision: None,
                build: "/nix/store/x-katabatic".into(),
                applied: Applied {
                    build: "/nix/store/x-katabatic".into(),
                    at: "2026-01-02T03:00:00Z".into(),
                },
                replacement: None,
                log_removal: Some(LogRemoval { days: 1 }),
            },
            pool: Pool {
                size: 2,
                slots: vec![Slot {
                    slot: 0,
                    state: SlotState::Busy,
                    project: Some("alpha".into()),
                    child: Some(1),
                }],
                starting_turn: None,
            },
            children: vec![ChildStatus {
                child: 1,
                project: "alpha".into(),
                slot: 0,
                kind: "work".into(),
                issue: Some("7".into()),
                started: "2026-01-02T03:00:00Z".into(),
                claimed: None,
                pin: "0123456789abcdef0123456789abcdef01234567".into(),
                spindrift_version: "1.4.2".into(),
                configuration_revision: None,
                waiting: None,
            }],
            leftovers: Vec::new(),
            projects: Vec::new(),
        };
        // 2026-01-02T03:04:05Z, far from the real clock, so a part that read it again would differ.
        let written = UNIX_EPOCH + Duration::from_secs(1_767_323_045);
        katabatic::status::write(root, written, &status).unwrap();
        let now = written + Duration::from_secs(120);

        let started = |project: &str, child: u64, child_id: &str| Event::ChildStarted {
            project: project.into(),
            slot: 0,
            child,
            child_id: Some(child_id.into()),
            kind: "work".into(),
            child_log: gone_log.into(),
            pin: "0123456789abcdef".into(),
            spindrift_version: "1.4.2".into(),
            configuration_revision: None,
            model_account: None,
        };
        let ended = Event::ChildEnded {
            project: "beta".into(),
            slot: 1,
            child: 2,
            child_id: Some(earlier_id.into()),
            issue: None,
            exit: "exited".into(),
            code: Some(0),
            signal: None,
            reason: None,
            time_limit_seconds: None,
            outcome: None,
            recover: None,
            note: None,
            why: None,
            settle_reason: None,
            pr_url: None,
            child_log: gone_log.into(),
            pass_logs: Vec::new(),
            stopped_on_request: false,
        };
        // Child 1 started at 03:00:00, 6m 5s before now; Child 2 ran from 23:00 to 23:30 the day
        // before, inside the Last 24 hours.
        let running_at = written - Duration::from_secs(245);
        let earlier_at = running_at - Duration::from_secs(4 * 3_600);
        let mut writer = Writer::new(root, Vec::new()).unwrap();
        let earlier = started("beta", 2, earlier_id);
        writer.write(earlier_at, &earlier).unwrap();
        writer
            .write(earlier_at + Duration::from_secs(1_800), &ended)
            .unwrap();
        let running = started("alpha", 1, running_id);
        writer.write(running_at, &running).unwrap();

        // Only today's Projects page, served with actions on, draws the age on the server.
        let on = Actions::on(false).unwrap();
        let serve = |path: &str| {
            let actions = if path == "/projects" {
                &on
            } else {
                &Actions::off()
            };
            let page = route(
                root,
                Look::Ledger,
                path,
                "",
                None,
                false,
                None,
                actions,
                now,
            );
            String::from_utf8_lossy(&page.body).into_owned()
        };
        let child_path = format!("/child/{running_id}");
        for path in ["/", "/projects", child_path.as_str()] {
            let html = serve(path);
            assert!(
                html.contains("Status written 2 minutes ago"),
                "{path}: {html}"
            );
        }

        let ledger = serve("/");
        assert!(ledger.contains(">6m 5s</span>"), "{ledger}");
        for wanted in [
            "busiest half hour 03:00\u{2013}03:30 UTC, 1.0 \u{b7} average 0.2 Slots",
            "23:00\u{2013}23:30 UTC: 1.0 busy Slots (beta 1.0)",
        ] {
            assert!(ledger.contains(wanted), "{wanted}: {ledger}");
        }

        // The app's page inlines the Live view as of this same now, byte for byte.
        let live = String::from_utf8(
            api::route(
                root,
                "/api/v0/live",
                &Query::parse(""),
                &Actions::off(),
                None,
                now,
            )
            .body,
        )
        .unwrap();
        let events = serve("/events");
        assert!(
            events.contains(&format!(
                "id=\"live\">{}</script>",
                live.replace('<', "\\u003c")
            )),
            "{events}"
        );

        // Its log is gone but only six minutes old, so a day's removal has not come for it yet.
        let child = serve(&child_path);
        assert!(
            child.contains("<span class=\"missing\">missing</span>"),
            "{child}"
        );
        assert!(child.contains(">6m 5s</span>"), "{child}");
    }

    #[cfg(debug_assertions)]
    #[test]
    #[should_panic(expected = "not a web URL")]
    fn an_external_link_refuses_a_non_web_href() {
        external_link("", "javascript:alert(1)", "x");
    }

    #[test]
    fn an_external_link_separates_its_attribute_names_itself() {
        let link = external_link("data-pr", "https://example.com/p", "PR");
        assert!(
            link.starts_with("<a data-pr href=\"https://example.com/p\""),
            "{link}"
        );
    }
    #[test]
    fn the_script_dismisses_figures_by_the_attribute_the_stylesheet_excludes() {
        assert!(STYLE.contains("li:hover:not([data-dismissed]) span"));
        assert!(LEDGER_SCRIPT.contains("'Escape'"), "no Escape handler");
        assert!(
            LEDGER_SCRIPT.contains("setAttribute('data-dismissed'"),
            "the script never sets data-dismissed"
        );
        // A scripted focus only shows the bar's ring where the browser treats it as :focus-visible.
        assert!(
            LEDGER_SCRIPT.contains("sameBar.focus({ preventScroll: true, focusVisible: true })"),
            "refresh does not ask for a visible focus ring"
        );
    }
}
