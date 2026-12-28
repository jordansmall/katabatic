use std::path::Path;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use katabatic::events::parse_rfc3339;

use crate::events;
use crate::history;
use crate::http::{Actions, Response};
use crate::ledger;
use crate::logs;
// Only for the untouched `use super::…` imports in `tests`, so they still resolve.
#[cfg(test)]
use crate::markup::external_link;
use crate::markup::{escape, is_plain, palette_slot};
use crate::parts;
use crate::query::{Look, Offset, Query, Side, Theme};
use crate::read_model::{self, Explanation, ReadModel, Unavailable};
use crate::settings;
// `pub(crate)` only so the untouched `crate::pages::STYLE` in Parts' test still resolves.
pub(crate) use crate::style::STYLE;
use crate::usage;
use crate::wording::{ago, time_text, utc_note};
use katabatic::status_reader::{self, HoldCause, Project, Reading, Status};

/// `query` is the raw text after `?`.
#[expect(clippy::too_many_arguments)]
pub fn route(
    state_root: &Path,
    default_look: Look,
    path: &str,
    query: &str,
    range: Option<&str>,
    readable: bool,
    actions: &Actions,
    now: SystemTime,
) -> Response {
    let query = Query::parse(query).with_default_look(default_look);
    match path {
        "/" => root(state_root, &query, actions, now),
        "/projects" => {
            let offset = Offset::from_query(&query);
            // One read, so the header's age and the cards describe the same file.
            let reading = shown(status_reader::read(state_root));
            let model = read_model::open(state_root);
            let (status, body) = match &reading {
                Ok(status) => (
                    Some(&**status),
                    render_projects(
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
        "/events" => {
            let projects: Vec<String> = shown(status_reader::read(state_root))
                .map(|status| status.projects.iter().map(|p| p.name.clone()).collect())
                .unwrap_or_default();
            let body = match read_model::open(state_root) {
                Ok(model) => {
                    events::render(&model, now, Offset::from_query(&query), &query, &projects)
                }
                Err(unavailable) => unavailable.explanation(),
            };
            Response::html(
                200,
                page(
                    state_root,
                    path,
                    &query,
                    "Events",
                    Some(NavEntry::Events),
                    LEDGER_SCRIPT,
                    &body,
                    now,
                ),
            )
        }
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
            .unwrap_or_else(|| {
                Response::html(
                    404,
                    page(
                        state_root,
                        path,
                        &query,
                        "Not found",
                        None,
                        "",
                        &format!("<p>No such page: {}</p>", escape(path)),
                        now,
                    ),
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
                events::render_child(&facts, removal_days, query, now)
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
fn status_epoch(status: &Status) -> Option<u64> {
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
    let (theme, look) = (Theme::from_query(query), Look::from_query(query));
    let nav = nav(query, current);
    // A one-sided look writes no pin: there is nothing to choose between.
    let (html_attr, scheme) = match (look.one_side(), theme) {
        (Some(Side::Light), _) => ("", "light"),
        (Some(Side::Dark), _) => ("", "dark"),
        (None, Theme::Auto) => ("", "light dark"),
        (None, Theme::Light) => (" data-theme=\"light\"", "light"),
        (None, Theme::Dark) => (" data-theme=\"dark\"", "dark"),
    };
    let look_attr = look
        .value()
        .map_or(String::new(), |value| format!(" data-look=\"{value}\""));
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

fn render_projects(
    status: &Status,
    query: &Query,
    offset: Option<Offset>,
    now: SystemTime,
    model: Result<&ReadModel, &Unavailable>,
    offered: Option<&ledger::Offered>,
) -> String {
    let asked = ledger::asked_project(query, model, offset);
    let mut out = settings::pool_block(status.pool.size.unwrap_or_default());
    out.push_str("<div class=\"projects\">\n");
    for project in &status.projects {
        out.push_str(&project_card(
            project,
            query,
            offset,
            now,
            offered,
            asked.as_ref(),
        ));
    }
    out.push_str("</div>");
    out
}

fn project_card(
    project: &Project,
    query: &Query,
    offset: Option<Offset>,
    now: SystemTime,
    offered: Option<&ledger::Offered>,
    asked: Option<&ledger::ProjectAsked>,
) -> String {
    let (word, tone) = ledger::state_word(project);
    let plain = is_plain(&project.name);
    let id = if plain {
        format!(" id=\"{}\"", escape(&project.name))
    } else {
        String::new()
    };
    let mut card = format!(
        "<article class=\"project\"{id} data-part=\"{}\" data-colour=\"{}\"><h2>{} <span data-tone=\"{}\">{}</span></h2>",
        parts::PROJECT.name(),
        palette_slot(&project.name),
        escape(&project.name),
        tone.name(),
        word
    );
    let facts = if project.enabled == Some(false) {
        Vec::new()
    } else {
        facts(project, offset, now)
    };
    if !facts.is_empty() {
        card.push_str("\n<ul class=\"facts\">");
        for fact in facts {
            card.push_str(&format!("<li>{fact}</li>"));
        }
        card.push_str("</ul>\n");
    }
    if let Some(offered) = offered {
        card.push_str(&ledger::project_actions(
            offered,
            project,
            ledger::Page::Projects,
        ));
        card.push('\n');
    }
    card.push_str(ledger::ProjectAsked::line_for(asked, &project.name));
    card.push_str(&settings::project_block(project));
    if plain {
        let filter = query.settings_with("project", &project.name);
        card.push_str(&format!(
            "<p class=\"links\"><a href=\"{}\">History</a> <a href=\"{}\">Events</a></p>\n",
            escape(&format!("/{filter}")),
            escape(&format!("/events{filter}"))
        ));
    }
    card.push_str("</article>\n");
    card
}

/// The facts a card lists, one sentence each, already escaped. A fact is left out unless it holds.
fn facts(project: &Project, offset: Option<Offset>, now: SystemTime) -> Vec<String> {
    let mut facts: Vec<String> = project
        .held
        .iter()
        .map(|cause| held_cause(cause, offset, now))
        .collect();
    if let Some(pause) = &project.pause {
        facts.push(format!(
            "Paused until {}",
            time_text(&pause.ends, offset, now)
        ));
    }
    if let Some(backing) = &project.backing_off {
        let next = backing.next_trial.as_deref().map_or_else(
            || "a Trial Child is running".to_string(),
            |at| format!("next Trial Child {}", time_text(at, offset, now)),
        );
        let failures = backing.failures;
        let plural = if failures == 1 { "" } else { "s" };
        facts.push(format!(
            "Backing off after {failures} failure{plural}; {next}"
        ));
    }
    if project.probe_failed || project.probe_interval_seconds.is_some() {
        let state = if project.probe_failed {
            "failing"
        } else {
            "ok"
        };
        let interval = project
            .probe_interval_seconds
            .map_or(String::new(), |seconds| format!(", every {seconds}s"));
        facts.push(format!("probe {state}{interval}"));
    }
    let sweep_state = if project.sweep_failing {
        "failing"
    } else {
        "ok"
    };
    match &project.last_sweep {
        Some(last) => facts.push(format!(
            "sweep {sweep_state}; last ended {}, {}",
            time_text(&last.ended, offset, now),
            if last.succeeded {
                "succeeded"
            } else {
                "failed"
            }
        )),
        None if project.sweep_failing => facts.push("sweep failing; none ended yet".to_string()),
        None => {}
    }
    for (kind, demand) in &project.demand {
        let count = match (demand.failed, demand.count) {
            (true, _) => "failed".to_string(),
            (false, Some(count)) => count.to_string(),
            (false, None) => "unknown".to_string(),
        };
        facts.push(format!(
            "Demand {}: {count}, asked {}",
            escape(kind),
            time_text(&demand.asked, offset, now)
        ));
    }
    let running = project.running.unwrap_or_default();
    match (project.weight, project.cap) {
        (Some(weight), Some(cap)) => facts.push(format!(
            "running {running} of Cap {cap} \u{b7} Weight {weight}"
        )),
        (Some(weight), None) => {
            facts.push(format!("running {running}, no Cap \u{b7} Weight {weight}"))
        }
        (None, _) if running > 0 => facts.push(format!("running {running}")),
        (None, _) => {}
    }
    for blocker in &project.external_blockers {
        let mut text = format!(
            "{} blocked by {}",
            escape(&blocker.issue),
            escape(&blocker.blocker)
        );
        if let Some(owner) = &blocker.project {
            text.push_str(&format!(" ({})", escape(owner)));
        }
        text.push_str(&format!(", {}", escape(&blocker.state)));
        if let Some(error) = &blocker.error {
            text.push_str(&format!(": {}", escape(error)));
        }
        facts.push(text);
    }
    if project.held_on_route > 0 {
        facts.push(format!("{} held on route", project.held_on_route));
    }
    for child in &project.older_build_children {
        facts.push(format!(
            "Child {} runs an older build: {}",
            child.child.unwrap_or_default(),
            escape(&child.build)
        ));
    }
    let build: Vec<String> = project
        .pin
        .iter()
        .map(|pin| {
            // Characters, not bytes: a byte slice could split a multi-byte one.
            let head: String = pin.chars().take(12).collect();
            format!(
                "Pin <code title=\"{}\">{}</code>",
                escape(pin),
                escape(&head)
            )
        })
        .chain(
            project
                .spindrift_version
                .iter()
                .map(|version| format!("spindrift {}", escape(version))),
        )
        .collect();
    if !build.is_empty() {
        facts.push(build.join(" \u{b7} "));
    }
    facts
}

/// One Held cause as a sentence. Only the causes this Dashboard knows are spelled out; any other
/// cause, including one added later, shows by its `cause` name alone.
fn held_cause(cause: &HoldCause, offset: Option<Offset>, now: SystemTime) -> String {
    match cause {
        HoldCause::Credentials { need, files } => {
            let need: Vec<String> = need
                .iter()
                .map(|alternative| {
                    let names: Vec<String> = alternative.iter().map(|name| escape(name)).collect();
                    names.join(" + ")
                })
                .collect();
            let mut text = format!("Held for credentials: needs {}", need.join(" or "));
            for file in files {
                text.push_str(&format!(
                    "; {} {}",
                    escape(&file.path),
                    escape(&file.problem)
                ));
                if let Some(line) = file.line {
                    text.push_str(&format!(" at line {line}"));
                }
            }
            text.push('.');
            text
        }
        HoldCause::ForeignClaim {
            issues,
            history,
            stamped_at,
        } => {
            let issues: Vec<String> = issues
                .iter()
                .map(|claimed| format!("{} {}", escape(&claimed.kind), escape(&claimed.issue)))
                .collect();
            let mut text = format!("Held for a Foreign claim on {}", issues.join(", "));
            if let Some(history) = history {
                text.push_str(&format!(" ({})", escape(history)));
            }
            if let Some(at) = stamped_at {
                text.push_str(&format!(", stamped {}", time_text(at, offset, now)));
            }
            text.push('.');
            text
        }
        HoldCause::Box => "Held until its Box is built.".to_string(),
        HoldCause::Runtime { reason } => match reason {
            Some(reason) => format!(
                "Held for its Runtime: {}.",
                escape(reason.strip_suffix('.').unwrap_or(reason))
            ),
            None => "Held for its Runtime.".to_string(),
        },
        HoldCause::ModelAccount => "Held while its Model account waits out a limit.".to_string(),
        HoldCause::Unknown { name, .. } => escape(name.as_deref().unwrap_or("unknown cause")),
    }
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

        let serve = |path: &str| {
            let page = route(
                root,
                Look::Ledger,
                path,
                "",
                None,
                false,
                &Actions::off(),
                now,
            );
            String::from_utf8_lossy(&page.body).into_owned()
        };
        let child_path = format!("/child/{running_id}");
        for path in ["/", "/projects", "/events", "/nowhere", child_path.as_str()] {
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

        let events = serve("/events");
        let headings: Vec<&str> = events
            .split("<h3>")
            .skip(1)
            .map(|part| part.split("</h3>").next().unwrap())
            .collect();
        assert_eq!(headings, ["Today", "Yesterday"], "{events}");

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
