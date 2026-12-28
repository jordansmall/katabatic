use std::path::Path;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use katabatic::events::parse_rfc3339;

use crate::events;
use crate::history;
use crate::http::{Actions, Response};
use crate::ledger;
use crate::logs;
use crate::parts;
use crate::query::{Look, Offset, Query, Side, Theme};
use crate::read_model::{self, Explanation, ReadModel, Unavailable};
use crate::settings;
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
    if !events::is_plain(id) {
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
/// The Project colours repeat in each variant so that a look's block is complete on its own;
/// each `--project-text-N` is its `--project-N`, or that colour moved along its own hue just far
/// enough to read as text (4.5:1) on both grounds, since the identity colour itself must not change.
macro_rules! ledger_light {
    () => {
        "\
  --bg: #f6f7f9; --surface: #ffffff; --text: #1d232b; --muted: #5e6978; --hairline: #dde1e7;
  --faint: #69717c; --dash: #c9ced6; --soft: #eef0f3;
  --warning: #a6610a; --failure: #c0392b; --success: #2a7d4f;
  --project-0: #60a5fa; --project-1: #34d399; --project-2: #f472b6; --project-3: #fbbf24;
  --project-4: #a78bfa; --project-5: #22d3ee; --project-6: #fb923c; --project-7: #f87171;
  --project-text-0: #4373af; --project-text-1: #1f7f5c; --project-text-2: #ad5181; --project-text-3: #8d6b14;
  --project-text-4: #7864b4; --project-text-5: #147c8c; --project-text-6: #a66028; --project-text-7: #b55252;
  --shadow: #0000000f;
"
    };
}

macro_rules! ledger_dark {
    () => {
        "\
  --bg: #14181d; --surface: #1c2229; --text: #e4e8ee; --muted: #9aa4b1; --hairline: #2d3641;
  --faint: #808995; --dash: #38424e; --soft: #232a32;
  --warning: #e0a050; --failure: #ef7b6c; --success: #5fc08a;
  --project-0: #60a5fa; --project-1: #34d399; --project-2: #f472b6; --project-3: #fbbf24;
  --project-4: #a78bfa; --project-5: #22d3ee; --project-6: #fb923c; --project-7: #f87171;
  --project-text-0: #60a5fa; --project-text-1: #34d399; --project-text-2: #f472b6; --project-text-3: #fbbf24;
  --project-text-4: #a78bfa; --project-text-5: #22d3ee; --project-text-6: #fb923c; --project-text-7: #f87171;
  --shadow: #00000066;
"
    };
}

// Solarized's official palette. No official tone sits at the hairline, dash and soft steps,
// so those mix their neighbours: hairline and soft must differ from --bg, which pills and
// stripes sit on, and dash from --faint, the text of an idle Slot inside its dashed border.
// A text colour that fell short of 4.5:1 (see the contrast test) is darkened or lightened in its
// own hue, and text takes Base02 (light) and Base2 (dark).
macro_rules! solarized_light {
    () => {
        "\
  --bg: #eee8d5; --surface: #fdf6e3; --text: #073642; --muted: #53676d; --hairline: #d3d3c5;
  --faint: #616a6a; --dash: #b3bab3; --soft: #e0ddcd;
  --warning: #846400; --failure: #c52d2a; --success: #616f00;
  --project-0: #268bd2; --project-1: #859900; --project-2: #d33682; --project-3: #b58900;
  --project-4: #6c71c4; --project-5: #2aa198; --project-6: #cb4b16; --project-7: #dc322f;
  --project-text-0: #1e6ca4; --project-text-1: #606e00; --project-text-2: #ba3072; --project-text-3: #846400;
  --project-text-4: #5d61a9; --project-text-5: #1e746d; --project-text-6: #b54314; --project-text-7: #c42d2a;
  --shadow: #0736421a;
"
    };
}

macro_rules! solarized_dark {
    () => {
        "\
  --bg: #002b36; --surface: #073642; --text: #eee8d5; --muted: #a3afaf; --hairline: #274c56;
  --faint: #8b9ba0; --dash: #3f5d65; --soft: #17414c;
  --warning: #bb9315; --failure: #e87674; --success: #8fa114;
  --project-0: #268bd2; --project-1: #859900; --project-2: #d33682; --project-3: #b58900;
  --project-4: #6c71c4; --project-5: #2aa198; --project-6: #cb4b16; --project-7: #dc322f;
  --project-text-0: #4b9fda; --project-text-1: #8fa114; --project-text-2: #e174a9; --project-text-3: #bc9417;
  --project-text-4: #8f93d2; --project-text-5: #39a89f; --project-text-6: #db815c; --project-text-7: #e87674;
  --shadow: #00000066;
"
    };
}

// Catppuccin's official palettes; Latte is the light variant of all three flavours. Hairline,
// dash and soft take the surface0, surface1 and crust steps, none of which is --bg or --faint.
// Latte's muted takes subtext1; its faint is darkened from the palette to stay readable on a light base.
macro_rules! catppuccin_latte {
    () => {
        "\
  --bg: #e6e9ef; --surface: #eff1f5; --text: #4c4f69; --muted: #5b5e76; --hairline: #ccd0da;
  --faint: #666876; --dash: #bcc0cc; --soft: #dce0e8;
  --warning: #935d13; --failure: #d00f39; --success: #307820;
  --project-0: #1e66f5; --project-1: #40a02b; --project-2: #ea76cb; --project-3: #df8e1d;
  --project-4: #8839ef; --project-5: #179299; --project-6: #fe640b; --project-7: #d20f39;
  --project-text-0: #1c5fe4; --project-text-1: #307820; --project-text-2: #9a4e86; --project-text-3: #915c13;
  --project-text-4: #8738ed; --project-text-5: #127379; --project-text-6: #b24608; --project-text-7: #d00f38;
  --shadow: #4c4f691a;
"
    };
}

macro_rules! catppuccin_frappe {
    () => {
        "\
  --bg: #292c3c; --surface: #303446; --text: #c6d0f5; --muted: #b5bfe2; --hairline: #414559;
  --faint: #949cbb; --dash: #51576d; --soft: #232634;
  --warning: #e5c890; --failure: #e78284; --success: #a6d189;
  --project-0: #8caaee; --project-1: #a6d189; --project-2: #f4b8e4; --project-3: #e5c890;
  --project-4: #ca9ee6; --project-5: #81c8be; --project-6: #ef9f76; --project-7: #e78284;
  --project-text-0: #8caaee; --project-text-1: #a6d189; --project-text-2: #f4b8e4; --project-text-3: #e5c890;
  --project-text-4: #ca9ee6; --project-text-5: #81c8be; --project-text-6: #ef9f76; --project-text-7: #e78284;
  --shadow: #00000066;
"
    };
}

macro_rules! catppuccin_macchiato {
    () => {
        "\
  --bg: #1e2030; --surface: #24273a; --text: #cad3f5; --muted: #a5adcb; --hairline: #363a4f;
  --faint: #939ab7; --dash: #494d64; --soft: #181926;
  --warning: #eed49f; --failure: #ed8796; --success: #a6da95;
  --project-0: #8aadf4; --project-1: #a6da95; --project-2: #f5bde6; --project-3: #eed49f;
  --project-4: #c6a0f6; --project-5: #8bd5ca; --project-6: #f5a97f; --project-7: #ed8796;
  --project-text-0: #8aadf4; --project-text-1: #a6da95; --project-text-2: #f5bde6; --project-text-3: #eed49f;
  --project-text-4: #c6a0f6; --project-text-5: #8bd5ca; --project-text-6: #f5a97f; --project-text-7: #ed8796;
  --shadow: #00000066;
"
    };
}

macro_rules! catppuccin_mocha {
    () => {
        "\
  --bg: #181825; --surface: #1e1e2e; --text: #cdd6f4; --muted: #a6adc8; --hairline: #313244;
  --faint: #9399b2; --dash: #45475a; --soft: #11111b;
  --warning: #f9e2af; --failure: #f38ba8; --success: #a6e3a1;
  --project-0: #89b4fa; --project-1: #a6e3a1; --project-2: #f5c2e7; --project-3: #f9e2af;
  --project-4: #cba6f7; --project-5: #94e2d5; --project-6: #fab387; --project-7: #f38ba8;
  --project-text-0: #89b4fa; --project-text-1: #a6e3a1; --project-text-2: #f5c2e7; --project-text-3: #f9e2af;
  --project-text-4: #cba6f7; --project-text-5: #94e2d5; --project-text-6: #fab387; --project-text-7: #f38ba8;
  --shadow: #00000066;
"
    };
}

// Gruvbox publishes seven accent hues; Project 2 borrows its bright purple (faded in light) for
// pink and Project 4 takes the neutral purple for violet. Bases step bg1/bg0 (light) and bg0/bg1
// (dark); soft is bg0_s. Muted takes fg2 and faint fg3 on both sides, the steps that reach 4.5:1.
macro_rules! gruvbox_light {
    () => {
        "\
  --bg: #ebdbb2; --surface: #fbf1c7; --text: #3c3836; --muted: #504945; --hairline: #d5c4a1;
  --faint: #665c54; --dash: #bdae93; --soft: #f2e5bc;
  --warning: #86570f; --failure: #9d0006; --success: #68630c;
  --project-0: #076678; --project-1: #79740e; --project-2: #8f3f71; --project-3: #b57614;
  --project-4: #b16286; --project-5: #427b58; --project-6: #af3a03; --project-7: #9d0006;
  --project-text-0: #076678; --project-text-1: #67630c; --project-text-2: #8f3f71; --project-text-3: #86570f;
  --project-text-4: #8c4d6a; --project-text-5: #396b4d; --project-text-6: #ad3903; --project-text-7: #9d0006;
  --shadow: #3c38361a;
"
    };
}

macro_rules! gruvbox_dark {
    () => {
        "\
  --bg: #282828; --surface: #3c3836; --text: #ebdbb2; --muted: #d5c4a1; --hairline: #504945;
  --faint: #bdae93; --dash: #665c54; --soft: #32302f;
  --warning: #fabd2f; --failure: #fc7b6b; --success: #b8bb26;
  --project-0: #83a598; --project-1: #b8bb26; --project-2: #d3869b; --project-3: #fabd2f;
  --project-4: #b16286; --project-5: #8ec07c; --project-6: #fe8019; --project-7: #fb4934;
  --project-text-0: #88a99c; --project-text-1: #b8bb26; --project-text-2: #d68da1; --project-text-3: #fabd2f;
  --project-text-4: #c993ac; --project-text-5: #8ec07c; --project-text-6: #fe8019; --project-text-7: #fc7c6d;
  --shadow: #00000066;
"
    };
}

// Tokyo Night's official palettes; Day is the light variant of all three. Violet takes purple
// and pink magenta2, as magenta is a lavender too close to purple; Moon's purple is itself a pink,
// so there pink takes purple and violet magenta.
// Hairline, dash and soft take fg_gutter, terminal_black and bg_highlight; Day's hairline is its
// border and its dash fg_gutter, as its terminal_black is darker still. None is --bg or --faint.
macro_rules! tokyo_night_day {
    () => {
        "\
  --bg: #d0d5e3; --surface: #e1e2e7; --text: #274891; --muted: #485583; --hairline: #b4b5b9;
  --faint: #565b76; --dash: #a8aecb; --soft: #c4c8da;
  --warning: #735833; --failure: #b21e49; --success: #4c6431;
  --project-0: #2e7de9; --project-1: #587539; --project-2: #d20065; --project-3: #8c6c3e;
  --project-4: #7847bd; --project-5: #007197; --project-6: #b15c00; --project-7: #f52a65;
  --project-text-0: #225baa; --project-text-1: #4b6330; --project-text-2: #b70058; --project-text-3: #715732;
  --project-text-4: #7243b4; --project-text-5: #006385; --project-text-6: #8f4b00; --project-text-7: #b01e49;
  --shadow: #3760bf1a;
"
    };
}

macro_rules! tokyo_night_night {
    () => {
        "\
  --bg: #16161e; --surface: #1a1b26; --text: #c0caf5; --muted: #a9b1d6; --hairline: #3b4261;
  --faint: #7b81a7; --dash: #414868; --soft: #292e42;
  --warning: #e0af68; --failure: #f7768e; --success: #9ece6a;
  --project-0: #7aa2f7; --project-1: #9ece6a; --project-2: #ff007c; --project-3: #e0af68;
  --project-4: #9d7cd8; --project-5: #7dcfff; --project-6: #ff9e64; --project-7: #f7768e;
  --project-text-0: #7aa2f7; --project-text-1: #9ece6a; --project-text-2: #ff007c; --project-text-3: #e0af68;
  --project-text-4: #9d7cd8; --project-text-5: #7dcfff; --project-text-6: #ff9e64; --project-text-7: #f7768e;
  --shadow: #00000066;
"
    };
}

macro_rules! tokyo_night_storm {
    () => {
        "\
  --bg: #1f2335; --surface: #24283b; --text: #c0caf5; --muted: #a9b1d6; --hairline: #3b4261;
  --faint: #888eac; --dash: #414868; --soft: #292e42;
  --warning: #e0af68; --failure: #f7768e; --success: #9ece6a;
  --project-0: #7aa2f7; --project-1: #9ece6a; --project-2: #ff007c; --project-3: #e0af68;
  --project-4: #9d7cd8; --project-5: #7dcfff; --project-6: #ff9e64; --project-7: #f7768e;
  --project-text-0: #7aa2f7; --project-text-1: #9ece6a; --project-text-2: #ff429e; --project-text-3: #e0af68;
  --project-text-4: #9f7fd9; --project-text-5: #7dcfff; --project-text-6: #ff9e64; --project-text-7: #f7768e;
  --shadow: #00000066;
"
    };
}

macro_rules! tokyo_night_moon {
    () => {
        "\
  --bg: #1e2030; --surface: #222436; --text: #c8d3f5; --muted: #9ea5c8; --hairline: #3b4261;
  --faint: #828bb8; --dash: #444a73; --soft: #2f334d;
  --warning: #ffc777; --failure: #ff757f; --success: #c3e88d;
  --project-0: #82aaff; --project-1: #c3e88d; --project-2: #fca7ea; --project-3: #ffc777;
  --project-4: #c099ff; --project-5: #86e1fc; --project-6: #ff966c; --project-7: #ff757f;
  --project-text-0: #82aaff; --project-text-1: #c3e88d; --project-text-2: #fca7ea; --project-text-3: #ffc777;
  --project-text-4: #c099ff; --project-text-5: #86e1fc; --project-text-6: #ff966c; --project-text-7: #ff757f;
  --shadow: #00000066;
"
    };
}

// Dracula's official spec: Classic is the dark side, Alucard the light. It publishes seven accents,
// so Project 0 borrows a blue: Classic's Comment, its blue-grey, and Alucard's Functional Cyan, the
// bluest published colour, as Alucard's Comment is an olive brown. Classic grounds are Background
// Dark, Background, Background Light, Selection and Background Lighter; Alucard's are Background
// Lighter, Background, Floating, Background Light and Background Dark. No published neutral sits
// between Classic's Foreground and Comment, so its muted shares text's Foreground. Alucard's
// Comment is the one neutral close to readable on its Background, so muted and faint share it there,
// darkened a step to reach 4.5:1 on a tinted Slot card.
macro_rules! alucard {
    () => {
        "\
  --bg: #ece9df; --surface: #fffbeb; --text: #1f1f1f; --muted: #6a654a; --hairline: #dedccf;
  --faint: #6a654a; --dash: #ceccc0; --soft: #efeddc;
  --warning: #7c6714; --failure: #c03728; --success: #14710a;
  --project-0: #0081d6; --project-1: #14710a; --project-2: #a3144d; --project-3: #846e15;
  --project-4: #644ac9; --project-5: #036a96; --project-6: #a34d14; --project-7: #cb3a2a;
  --project-text-0: #006cb4; --project-text-1: #14710a; --project-text-2: #a3144d; --project-text-3: #7c6714;
  --project-text-4: #644ac9; --project-text-5: #036a96; --project-text-6: #a34d14; --project-text-7: #bf3727;
  --shadow: #1f1f1f1a;
"
    };
}

macro_rules! dracula {
    () => {
        "\
  --bg: #21222c; --surface: #282a36; --text: #f8f8f2; --muted: #f8f8f2; --hairline: #44475a;
  --faint: #8390b7; --dash: #424450; --soft: #343746;
  --warning: #f1fa8c; --failure: #ff5555; --success: #50fa7b;
  --project-0: #6272a4; --project-1: #50fa7b; --project-2: #ff79c6; --project-3: #f1fa8c;
  --project-4: #bd93f9; --project-5: #8be9fd; --project-6: #ffb86c; --project-7: #ff5555;
  --project-text-0: #8390b7; --project-text-1: #50fa7b; --project-text-2: #ff79c6; --project-text-3: #f1fa8c;
  --project-text-4: #bd93f9; --project-text-5: #8be9fd; --project-text-6: #ffb86c; --project-text-7: #ff5555;
  --shadow: #00000066;
"
    };
}

// Nord's official palette, which has no light theme. Its one purple is a mauve that reads pink,
// so Project 2 takes it, and Project 4's violet borrows Frost's deepest blue. Polar Night's four
// shades cover bg, surface, hairline and dash, so soft shares hairline's, which keeps empty hours
// visible on the surface; faint is a lightened mix of its documented brightened comment shade.
macro_rules! nord {
    () => {
        "\
  --bg: #2e3440; --surface: #3b4252; --text: #eceff4; --muted: #d8dee9; --hairline: #434c5e;
  --faint: #a6aebc; --dash: #4c566a; --soft: #434c5e;
  --warning: #ebcb8b; --failure: #d89fa4; --success: #a3be8c;
  --project-0: #81a1c1; --project-1: #a3be8c; --project-2: #b48ead; --project-3: #ebcb8b;
  --project-4: #5e81ac; --project-5: #88c0d0; --project-6: #d08770; --project-7: #bf616a;
  --project-text-0: #96b1cc; --project-text-1: #a3be8c; --project-text-2: #c3a5bd; --project-text-3: #ebcb8b;
  --project-text-4: #9ab0cb; --project-text-5: #88c0d0; --project-text-6: #daa08e; --project-text-7: #d89fa4;
  --shadow: #00000066;
"
    };
}

// Nord Snow Storm: Nord's Snow Storm shades as the ground, as its documentation suggests for
// bright designs, with Polar Night text. Frost and Aurora are too pale on #eceff4, so every
// accent under 3:1 there is darkened in its own hue to 3:1; nord11 already passes. Project 4
// goes deeper than nord10, which passes, to stay apart from Project 0's darkened nord9. Soft is nord5,
// which stays visible on the surface; hairline, dash and faint step down from the ground.
macro_rules! nord_snow_storm {
    () => {
        "\
  --bg: #d8dee9; --surface: #eceff4; --text: #2e3440; --muted: #4c566a; --hairline: #c0c8d6;
  --faint: #596275; --dash: #a3adc0; --soft: #e5e9f0;
  --warning: #7f5c16; --failure: #954c53; --success: #50693c;
  --project-0: #668db4; --project-1: #719454; --project-2: #a87ca0; --project-3: #b2811f;
  --project-4: #44648f; --project-5: #4494ab; --project-6: #c87358; --project-7: #bf616a;
  --project-text-0: #486480; --project-text-1: #50693c; --project-text-2: #775872; --project-text-3: #7e5c16;
  --project-text-4: #43638e; --project-text-5: #306979; --project-text-6: #8e523e; --project-text-7: #954c53;
  --shadow: #2e34401a;
"
    };
}

/// A look's three rules: a light base, dark under the system setting unless light is pinned,
/// and dark when pinned. Order against the neutral rules does not matter: wherever the light
/// base only ties a neutral dark rule, the look's own dark rule also matches and outranks both.
macro_rules! look_rules {
    ($look:literal, $light:expr, $dark:expr) => {
        concat!(
            ":root[data-look=\"",
            $look,
            "\"] {\n",
            $light,
            "}\n@media (prefers-color-scheme: dark) {\n  :root[data-look=\"",
            $look,
            "\"]:not([data-theme=\"light\"]) {\n",
            $dark,
            "  }\n}\n:root[data-look=\"",
            $look,
            "\"][data-theme=\"dark\"] {\n",
            $dark,
            "}\n"
        )
    };
}

/// A look with one side only: a single rule that pins its own `color-scheme`, as the neutral
/// pins do not reach it. It follows them in STYLE, so at equal specificity it wins by order.
macro_rules! one_sided_look {
    ($look:literal, $scheme:literal, $values:expr) => {
        concat!(
            ":root[data-look=\"",
            $look,
            "\"] {\n  color-scheme: ",
            $scheme,
            ";\n",
            $values,
            "}\n"
        )
    };
}

/// Every colour is a custom property, so a look and a variant differ only in these values.
/// A pin on `<html>` outranks the system setting, so the media query yields to a light pin.
pub(super) const STYLE: &str = concat!(
    ":root {\n  color-scheme: light dark;\n  --log-font: 12px/1.5 ui-monospace, SFMono-Regular, Menlo, monospace;\n",
    ledger_light!(),
    "}
:root[data-theme=\"light\"] { color-scheme: light; }
@media (prefers-color-scheme: dark) {
  :root:not([data-theme=\"light\"]) {
",
    ledger_dark!(),
    "  }
}
:root[data-theme=\"dark\"] {
  color-scheme: dark;
",
    ledger_dark!(),
    "}
",
    look_rules!("solarized", solarized_light!(), solarized_dark!()),
    look_rules!("catppuccin-frappe", catppuccin_latte!(), catppuccin_frappe!()),
    look_rules!("catppuccin-macchiato", catppuccin_latte!(), catppuccin_macchiato!()),
    look_rules!("catppuccin-mocha", catppuccin_latte!(), catppuccin_mocha!()),
    look_rules!("gruvbox", gruvbox_light!(), gruvbox_dark!()),
    look_rules!("tokyo-night", tokyo_night_day!(), tokyo_night_night!()),
    look_rules!("tokyo-night-storm", tokyo_night_day!(), tokyo_night_storm!()),
    look_rules!("tokyo-night-moon", tokyo_night_day!(), tokyo_night_moon!()),
    look_rules!("dracula", alucard!(), dracula!()),
    one_sided_look!("nord", "dark", nord!()),
    one_sided_look!("nord-snow-storm", "light", nord_snow_storm!()),
    "\
[data-colour=\"0\"] { --project: var(--project-0); --project-text: var(--project-text-0); }
[data-colour=\"1\"] { --project: var(--project-1); --project-text: var(--project-text-1); }
[data-colour=\"2\"] { --project: var(--project-2); --project-text: var(--project-text-2); }
[data-colour=\"3\"] { --project: var(--project-3); --project-text: var(--project-text-3); }
[data-colour=\"4\"] { --project: var(--project-4); --project-text: var(--project-text-4); }
[data-colour=\"5\"] { --project: var(--project-5); --project-text: var(--project-text-5); }
[data-colour=\"6\"] { --project: var(--project-6); --project-text: var(--project-text-6); }
[data-colour=\"7\"] { --project: var(--project-7); --project-text: var(--project-text-7); }
[data-tone=\"warning\"] { color: var(--warning); }
[data-tone=\"failure\"] { color: var(--failure); }
[data-tone=\"muted\"] { color: var(--muted); }
body { max-width: 62rem; margin: 0 auto; padding: 2.5rem 1.5rem 4rem; background: var(--bg);
  color: var(--text); font: 16px/1.5 system-ui, -apple-system, \"Segoe UI\", Roboto, sans-serif; }
a { color: inherit; }
body[data-page=\"ledger\"] a { text-decoration: none; }
body[data-page=\"ledger\"] section p a { text-decoration: underline; }
header { display: flex; flex-wrap: wrap; justify-content: space-between; align-items: baseline;
  gap: 0.5rem 1.25rem; margin-bottom: 3rem; color: var(--muted); font-size: 0.875rem; }
header nav a { margin-right: 1.25rem; text-decoration: none; }
header nav a:first-child { color: var(--text); font-weight: 600; }
header nav a[aria-current] { color: var(--text); text-decoration: underline; text-underline-offset: 0.25em; }
header p { margin: 0; }
header > div { display: flex; flex-wrap: wrap; gap: 0.5rem 1.25rem; align-items: baseline; }
header > :not(nav) a, header > :not(nav) span[role=img] { padding: 0 0.6rem; border: 1px solid var(--hairline);
  border-radius: 999px; font-size: 0.8125rem; text-decoration: none; }
header > :not(nav) a:hover { color: var(--text); border-color: var(--dash); }
header p svg { width: 1em; height: 1em; vertical-align: -0.15em; }
header p a, header p span[role=img] { display: inline-block; }
header details { position: relative; }
header summary { padding: 0 0.6rem; border: 1px solid var(--hairline); border-radius: 999px;
  font-size: 0.8125rem; cursor: pointer; list-style: none; }
header summary::-webkit-details-marker { display: none; }
header summary:hover { color: var(--text); border-color: var(--dash); }
header details ul { position: absolute; right: 0; z-index: 1; min-width: 100%; margin: 0.4rem 0 0;
  padding: 0.25rem; list-style: none; background: var(--surface); border: 1px solid var(--hairline);
  border-radius: 0.5rem; box-shadow: 0 4px 12px var(--shadow); }
header details a, header details a:hover { display: block; padding: 0.15rem 0.6rem; border: 0;
  border-radius: 0.25rem; font-size: 0.8125rem; text-decoration: none; white-space: nowrap; }
header details a:hover { color: var(--text); }
header details a[aria-current] { color: var(--text); font-weight: 600; }
section[data-part=\"headline\"] p { margin: 0 0 1.1rem; font-size: 2.75rem; font-weight: 300;
  letter-spacing: -0.03em; line-height: 1.1; }
section { margin-bottom: 2.5rem; }
section[data-part=\"running\"] > h2, section[data-part=\"history\"] > h2,
section[data-part=\"events\"] > h2,
section[data-part=\"last-24-hours\"] > h2 {
  margin: 0 0 1rem; padding-bottom: 0.5rem;
  border-bottom: 1px solid var(--hairline); color: var(--muted); font-size: 0.75rem;
  font-weight: 400; letter-spacing: 0.1em; text-transform: uppercase; }
.visually-hidden { position: absolute; width: 1px; height: 1px; padding: 0; margin: -1px;
  overflow: hidden; clip: rect(0, 0, 0, 0); white-space: nowrap; border: 0; }
section ul { display: flex; flex-wrap: wrap; gap: 0.5rem; margin: 0; padding: 0; list-style: none; }
section[data-part=\"slots\"] { margin-bottom: 0; }
/* font-size sits on the ul so the ch in --slot-width resolves at the card text size. */
section[data-part=\"slots\"] ul { display: grid; gap: 6px; font-size: 0.75rem;
  grid-template-columns: repeat(auto-fit, minmax(min(100%, calc(var(--slot-width) + 1.5rem + 2px)), 1fr));
  grid-auto-rows: 1fr; }
section[data-part=\"slots\"] li { display: flex; flex-direction: column; justify-content: center;
  box-sizing: border-box; min-width: 0; min-height: 46px; padding: 0.4rem 0.75rem;
  border: 1px dashed var(--dash); border-radius: 8px; color: var(--faint);
  line-height: 1.35; overflow-wrap: anywhere; }
section[data-part=\"slots\"] li[data-colour] {
  border: 1px solid color-mix(in srgb, var(--project) 40%, var(--surface));
  background: color-mix(in srgb, var(--project) 13%, var(--surface)); color: var(--text); }
section[data-part=\"slots\"] li > a { display: flex; flex: 1; flex-direction: column;
  justify-content: center; min-width: 0; margin: -0.4rem -0.75rem; padding: 0.4rem 0.75rem; }
section[data-part=\"slots\"] b { font-size: 0.78rem; font-weight: 600; }
section[data-part=\"slots\"] li span { color: var(--muted); }
section[data-part=\"projects\"] { margin-top: 1rem; }
section[data-part=\"projects\"] ul { gap: 0.25rem 1.5rem; font-size: 0.84rem; }
section[data-part=\"last-24-hours\"] { display: grid; }
section[data-part=\"last-24-hours\"] > h2 { grid-area: 1 / 1; line-height: 1rem; }
section[data-part=\"last-24-hours\"] p { grid-area: 1 / 1; justify-self: end; align-self: start;
  margin: 0 0 0 9rem; text-align: right; color: var(--muted); font-size: 0.78rem;
  line-height: 1rem; }
section[data-part=\"last-24-hours\"] ol { display: flex; gap: 3px; height: 60px; margin: 0;
  padding: 0; list-style: none; }
section[data-part=\"last-24-hours\"] li { position: relative; display: flex; flex: 1 1 0;
  flex-direction: column-reverse; min-width: 0; border-radius: 3px; background: var(--soft); }
section[data-part=\"last-24-hours\"] li[data-no-data] {
  background: repeating-linear-gradient(135deg, var(--soft) 0 3px, var(--bg) 3px 6px); }
section[data-part=\"last-24-hours\"] i { display: block; flex: none;
  background: color-mix(in srgb, var(--project) 70%, var(--surface));
  box-shadow: inset 0 0 0 1px var(--project-text); }
/* Rounded by the segments themselves: overflow: hidden on the li would clip the tooltip. */
section[data-part=\"last-24-hours\"] i:first-of-type { border-radius: 0 0 3px 3px; }
section[data-part=\"last-24-hours\"] i:last-of-type { border-radius: 3px 3px 0 0; }
section[data-part=\"last-24-hours\"] i:only-of-type { border-radius: 3px; }
section[data-part=\"last-24-hours\"] div { display: flex; justify-content: space-between;
  margin-top: 0.4rem; color: var(--faint); font-size: 0.72rem; font-variant-numeric: tabular-nums; }
/* Clipped rather than display: none, which would hide the figures from assistive tech: these
   spans are what a screen reader reads for the chart. */
section[data-part=\"last-24-hours\"] li span { position: absolute; width: 1px; height: 1px;
  overflow: hidden; clip-path: inset(50%); white-space: nowrap; }
section[data-part=\"last-24-hours\"] li:hover:not([data-dismissed]) span,
section[data-part=\"last-24-hours\"] li:focus-visible:not([data-dismissed]) span {
  bottom: 100%; left: 50%; z-index: 1; width: auto; height: auto; overflow: visible;
  clip-path: none; margin-bottom: 0.25rem;
  padding: 0.25rem 0.5rem; transform: translateX(-50%); border: 1px solid var(--hairline);
  border-radius: 4px; background: var(--bg); color: var(--text); font-size: 0.75rem; }
section[data-part=\"last-24-hours\"] li:hover:not([data-dismissed]) span { z-index: 2; }
section[data-part=\"last-24-hours\"] li:focus-visible { outline: 2px solid var(--text);
  outline-offset: 0; }
/* The ring carries the 3:1 so the fill can stay the Project's own colour. */
span[data-colour] { display: inline-block; width: 0.625rem; height: 0.625rem; margin-right: 0.5rem;
  border-radius: 50%; background: var(--project);
  box-shadow: inset 0 0 0 1px var(--project-text); }
span[data-tone] { margin-left: 0.5rem; font-size: 0.875rem; }
section[data-part=\"history\"] > p a[aria-current] { font-weight: 600; text-decoration: underline; }
section[data-part=\"history\"] { display: grid; grid-template-columns: minmax(0, 1fr); }
section[data-part=\"history\"] > h2 { grid-area: 1 / 1; line-height: 1rem; }
section[data-part=\"history\"] > p:first-of-type { grid-area: 1 / 1; justify-self: end;
  align-self: start; margin: 0 0 0 9rem; display: flex; flex-wrap: wrap; justify-content: flex-end;
  gap: 0.25rem 0.75rem; text-align: right; color: var(--faint);
  font-size: 0.78rem; line-height: 1rem; }
section[data-part=\"history\"] > p:first-of-type a { color: inherit;
  text-decoration: none; }
section[data-part=\"history\"] > p:first-of-type a[href=\"/events\"] {
  color: var(--muted); }
section[data-part=\"history\"] h3 { margin: 1.5rem 0 0.25rem; color: var(--muted);
  font-size: 0.75rem; font-weight: 600; }
section[data-part=\"history\"] > ul { display: block; }
section[data-part=\"history\"] > ul > li { border-bottom: 1px solid var(--hairline); color: var(--text); }
section[data-part=\"history\"] > ul > li.open { padding: 0; background: var(--surface);
  box-shadow: 0 0 0 1px var(--hairline); }
section[data-part=\"history\"] li > div { position: relative; display: grid; align-items: center;
  grid-template-columns: 3.4rem 8.5rem 1fr 7.5rem 8.5rem 1.6rem; column-gap: 0.75rem;
  padding: 0.5rem 1rem; font-size: 0.9rem; }
section[data-part=\"history\"] > ul > li:not(.open) > div:hover { background: var(--surface); }
section[data-part=\"history\"] li[data-event] > div { grid-template-columns: 3.4rem 8.5rem 1fr; }
section[data-part=\"history\"] li > div > * { min-width: 0; overflow-wrap: anywhere; }
section[data-part=\"history\"] li > div > a[data-open] { color: inherit; text-decoration: none; }
section[data-part=\"history\"] li > div > a[data-open]::after { content: ''; position: absolute; inset: 0; }
section[data-part=\"history\"] li > div > span[data-work] > a[data-open] { color: inherit; text-decoration: none; }
section[data-part=\"history\"] li > div > span[data-work] > a[data-open]::after { content: ''; position: absolute; inset: 0; }
section[data-part=\"history\"] li > div > span[data-work] > a:not([data-open]) { position: relative; z-index: 1;
  color: inherit; text-decoration: none; }
section[data-part=\"history\"] li > div > span[data-work] > a:not([data-open]):hover { text-decoration: underline; }
section[data-part=\"history\"] time { position: relative; z-index: 1; justify-self: start;
  color: var(--faint); font-variant-numeric: tabular-nums; }
section[data-part=\"history\"] [data-run] { display: flex; align-items: center; gap: 0.5rem; }
section[data-part=\"history\"] [data-track] { flex: 1; min-width: 0; }
section[data-part=\"history\"] [data-run] > span:last-child { color: var(--muted);
  font-variant-numeric: tabular-nums; }
section[data-part=\"history\"] [data-bar] { display: block; height: 4px;
  border-radius: 2px;
  background: color-mix(in srgb, var(--project) 55%, var(--surface));
  box-shadow: inset 0 0 0 1px var(--project-text); }
section[data-part=\"history\"] li > div > a[data-pr] { position: relative; z-index: 1;
  display: inline-flex; align-items: center; justify-content: center; min-width: 1.5rem;
  min-height: 1.5rem;
  color: var(--faint); font-size: 0.75rem; text-decoration: none; }
section[data-part=\"history\"] li > div > a[data-pr]:hover { color: var(--text); text-decoration: underline; }
section[data-part=\"history\"] [data-tone=\"success\"] [data-outcome] { color: var(--success); }
section[data-part=\"history\"] [data-tone=\"neutral\"] [data-outcome] { color: var(--muted); }
section[data-part=\"history\"] [data-tone=\"failure\"] [data-outcome] { color: var(--failure); }
section[data-part=\"history\"] [data-outcome][data-settle=\"success\"] { color: var(--success); }
section[data-part=\"history\"] [data-outcome][data-settle=\"warning\"] { color: var(--warning); }
section[data-part=\"history\"] [data-outcome][data-settle=\"muted\"] { color: var(--muted); }
section[data-part=\"history\"] [data-outcome][data-settle=\"neutral\"] { color: inherit; }
.projects { display: grid; grid-template-columns: repeat(auto-fill, minmax(18rem, 1fr)); gap: 1rem; }
article.project { padding: 0.75rem 1rem; background: var(--surface);
  border: 1px solid var(--hairline); border-left: 0.3rem solid var(--project-text); }
article.project h2 { margin: 0 0 0.5rem; font-size: 1rem; }
article.project .facts { margin: 0; padding: 0; list-style: none; overflow-wrap: anywhere; }
.settings { margin: 0 0 1rem; color: var(--muted); }
article.project .settings { margin: 0.75rem 0 0; }
.project-actions { display: flex; flex-wrap: wrap; gap: 0.25rem 0.75rem; margin: 0.5rem 0 0;
  font-size: 0.8125rem; }
.project-actions form { display: inline-flex; gap: 0.35rem; align-items: center; }
.project-actions .note { color: var(--warning); }
button.glyph { position: relative; display: inline-flex; align-items: center;
  justify-content: center; min-width: 1.75rem; min-height: 1.75rem; padding: 0;
  border: 1px solid var(--hairline); border-radius: 4px; background: transparent;
  color: var(--text); cursor: pointer; }
/* Repeats the base colour so the per-Look 3:1 test also covers the disabled glyph. */
button.glyph:disabled { color: var(--text); cursor: not-allowed; border-style: dashed; }
/* A native title shows on hover only; this tip also shows for keyboard focus (WCAG 1.4.13). */
button.glyph:hover::after, button.glyph:focus-visible::after { content: attr(aria-label);
  position: absolute; bottom: 100%; left: 0; z-index: 2; margin-bottom: 0.25rem;
  padding: 0.25rem 0.5rem; border: 1px solid var(--hairline);
  border-radius: 4px; background: var(--bg); color: var(--text); font-size: 0.75rem;
  white-space: nowrap; pointer-events: none; }
.settings p { margin: 0 0 0.5rem; overflow-wrap: anywhere; }
.settings pre { margin: 0 0 0.25rem; padding: 0.5rem 0.75rem; font: var(--log-font); color: var(--text); }
.settings .copy { padding: 0.1rem 0.5rem; border: 1px solid var(--hairline); background: none;
  color: var(--muted); font: inherit; font-size: 0.75rem; cursor: pointer; }
.settings .copy:hover { color: var(--text); }
section[data-part=\"child\"] [data-tone=\"success\"] { color: var(--success); }
section[data-part=\"child\"] [data-tone=\"neutral\"] { color: var(--muted); }
section[data-part=\"events\"] h3 { margin: 1.5rem 0 0.25rem; color: var(--muted);
  font-size: 0.75rem; font-weight: 600; }
section[data-part=\"events\"] > ul { display: block; }
section[data-part=\"events\"] > ul > li { border-bottom: 1px solid var(--hairline);
  color: var(--text); }
section[data-part=\"events\"] li > div { display: grid; align-items: center; column-gap: 0.75rem;
  grid-template-columns: 3.4rem 8.5rem 1fr 4.5rem; padding: 0.5rem 0; }
section[data-part=\"events\"] li > div > * { min-width: 0; overflow-wrap: anywhere; }
section[data-part=\"events\"] li > div > span[data-sentence] { margin: 0; font-size: inherit; }
section[data-part=\"events\"] li > div > span[data-sentence][data-tone=\"success\"] {
  color: var(--success); }
section[data-part=\"events\"] li > div > span[data-sentence][data-tone=\"neutral\"] {
  color: var(--muted); }
section[data-part=\"events\"] li > div > span[data-project] { color: var(--project-text); }
section[data-part=\"events\"] time { color: var(--faint); font-variant-numeric: tabular-nums; }
section[data-part=\"events\"] details { padding: 0 0 0.5rem 4.15rem; color: var(--muted);
  font-size: 0.875rem; }
section[data-part=\"events\"] details p { margin: 0.25rem 0 0; overflow-wrap: anywhere; }
section[data-part=\"events\"] li.raw { padding: 0.5rem 0; color: var(--muted); }
@media (max-width: 40rem) {
section[data-part=\"history\"] li > div, section[data-part=\"history\"] li[data-event] > div,
section[data-part=\"events\"] li > div { grid-template-columns: minmax(0, 1fr); row-gap: 0.125rem; }
section[data-part=\"events\"] details { padding-left: 0; }
header { position: relative; }
header details { position: static; }
header details ul { right: auto; left: 0; }
}
nav[aria-label=\"Filter events\"] { margin: 0 0 1rem; }
nav[aria-label=\"Filter events\"] a[aria-current] { font-weight: 600; text-decoration: underline; }
table { border-collapse: collapse; width: 100%; }
th, td { padding: 0.5rem 0.75rem; border-bottom: 1px solid var(--hairline); text-align: left;
  vertical-align: top; }
th { color: var(--muted); font-size: 0.75rem; font-weight: 400; letter-spacing: 0.08em;
  text-transform: uppercase; }
pre { overflow-x: auto; padding: 1rem; background: var(--surface); border: 1px solid var(--hairline); }
section[data-part=\"open-child\"] .tabs { display: flex; align-items: baseline; gap: 0.75rem; }
section[data-part=\"open-child\"] .close, section[data-part=\"open-child\"] .view {
  font-size: 0.8125rem; }
section[data-part=\"open-child\"] ul[aria-label=\"Logs\"] { align-items: flex-end; flex: 1;
  margin-bottom: -1px; }
section[data-part=\"open-child\"] ul[aria-label=\"Logs\"] a { display: block; padding: 0.15rem 0.6rem;
  border: 1px solid var(--hairline); border-radius: 6px 6px 0 0; font-size: 0.8125rem;
  background: var(--bg); color: var(--muted); text-decoration: none; }
/* The strip's -1px margin pulls the panel's top border under the tab; the positioned tab paints
   over it and its surface-coloured bottom border hides that line. */
section[data-part=\"open-child\"] ul[aria-label=\"Logs\"] a[aria-current] { position: relative;
  background: var(--surface); border-bottom-color: var(--surface); color: var(--text);
  font-weight: 600; }
section[data-part=\"open-child\"] ol[data-readable] { max-height: 70vh; overflow-y: auto;
  font: var(--log-font); white-space: pre-wrap; overflow-wrap: anywhere; padding: 1rem;
  background: var(--surface); border: 1px solid var(--hairline); margin: 0; list-style: none; }
section[data-part=\"open-child\"] ol[data-readable] > li[data-kind=\"speech\"] { color: var(--text); }
section[data-part=\"open-child\"] ol[data-readable] > li[data-kind=\"tool-call\"] { color: var(--success); }
section[data-part=\"open-child\"] ol[data-readable] > li[data-kind=\"tool-result\"] { color: var(--muted); }
section[data-part=\"open-child\"] ol[data-readable] > li[data-kind=\"system\"] { color: var(--warning); }
section[data-part=\"open-child\"] ol[data-readable] > li[data-kind=\"thinking\"] { color: var(--muted);
  font-style: italic; }
section[data-part=\"open-child\"] pre { margin: 0; max-height: 70vh; overflow-y: auto; font: var(--log-font);
  white-space: pre-wrap; overflow-wrap: anywhere; }
section[data-part=\"running\"] section[data-part=\"open-child\"],
section[data-part=\"history\"] section[data-part=\"open-child\"] { margin: 0;
  padding: 0 1rem 0.75rem; }
@media (prefers-reduced-motion: no-preference) {
  section[data-part=\"open-child\"] { transition: height 0.2s ease-out; }
}
section[data-part=\"running\"] > ul { display: grid; grid-template-columns: minmax(0, 1fr);
  gap: 0.6rem; }
section[data-part=\"running\"] > ul > li { border: 1px solid var(--hairline); border-radius: 10px;
  background: var(--surface); transition: box-shadow 0.15s; }
section[data-part=\"running\"] > ul > li:has(> a:hover) { box-shadow: 0 1px 8px var(--shadow); }
section[data-part=\"running\"] > ul > li > a { display: block; }
section[data-part=\"running\"] > ul > li > .card { position: relative; }
section[data-part=\"running\"] > ul > li:has(> .card:hover) { box-shadow: 0 1px 8px var(--shadow); }
section[data-part=\"running\"] .card-open { position: absolute; inset: 0; border-radius: 10px 10px 0 0; }
section[data-part=\"running\"] > ul > li > .card:last-child .card-open { border-radius: 10px; }
section[data-part=\"running\"] .issue a { position: relative; z-index: 1; color: inherit;
  text-decoration: none; }
section[data-part=\"running\"] .issue a:hover { text-decoration: underline; }
section[data-part=\"running\"] .run-line { display: flex; gap: 0.6rem; align-items: baseline;
  flex-wrap: wrap; padding: 0.75rem 1rem 0.5rem; font-size: 0.9rem; }
section[data-part=\"running\"] .dot { display: block; flex: none; width: 8px; height: 8px;
  border-radius: 50%; background: var(--project);
  box-shadow: inset 0 0 0 1px var(--project-text); }
section[data-part=\"running\"] em { color: var(--muted); font-style: normal; }
section[data-part=\"running\"] .chip { padding: 0 0.55rem; border: 1px solid var(--hairline);
  border-radius: 999px; color: var(--muted); font-size: 0.75rem; }
section[data-part=\"running\"] .note { color: var(--warning); font-size: 0.78rem; }
section[data-part=\"running\"] .run-line button { z-index: 1; flex: none; }
section[data-part=\"running\"] .run-end { display: flex; flex: none; gap: 0.6rem;
  align-items: baseline; margin-left: auto; }
section[data-part=\"running\"] .run-end .since { margin-left: 0; }
section[data-part=\"running\"] > ul > li > .note { margin: 0; padding: 0 1rem 0.75rem 2.1rem; }
section[data-part=\"running\"] dialog { max-width: min(28rem, calc(100vw - 2rem)); padding: 1rem;
  border: 1px solid var(--hairline); border-radius: 10px; background: var(--surface);
  color: inherit; font-size: 0.8125rem; }
section[data-part=\"running\"] dialog::backdrop { background: var(--shadow); }
section[data-part=\"running\"] dialog p { margin: 0 0 0.75rem; }
section[data-part=\"running\"] dialog form { display: flex; gap: 0.6rem; }
section[data-part=\"running\"] dialog button { min-height: 24px; }
section[data-part=\"running\"] dialog button[type=\"submit\"] { color: var(--failure); }
section[data-part=\"running\"] .since { margin-left: auto; color: var(--muted);
  font-size: 0.8125rem; font-variant-numeric: tabular-nums; white-space: nowrap; }
/* 2.1rem indents the peek to the Project name: card padding, dot and flex gap.
   flex-end clips overflow at the top, so wrapped lines never hide the newest. */
section[data-part=\"running\"] pre.peek { max-height: 4.5em; margin: 0;
  display: flex; flex-direction: column; justify-content: flex-end;
  padding: 0 1rem 0.75rem 2.1rem; overflow: hidden; border: 0; background: none;
  color: var(--muted); font: var(--log-font);
  white-space: pre-wrap; word-break: break-word;
  -webkit-mask-image: linear-gradient(#0000, #000 55%); mask-image: linear-gradient(#0000, #000 55%); }
/* Only here: the page script removes a leaving card at once when it has no running
   animations, so reduced motion must leave none to wait for. */
@media (prefers-reduced-motion: no-preference) {
  @keyframes fade-in { from { opacity: 0; } }
  @keyframes fade-out { to { opacity: 0; } }
  [data-key][data-fade=\"in\"] { animation: fade-in 0.15s ease-out; }
  [data-key][data-fade=\"out\"] { animation: fade-out 0.15s ease-in forwards; }
}
"
);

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

/// Everything that reaches a page from a file or a request goes through here.
pub fn escape(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&#39;")
}

/// The one builder for a link that leaves the Dashboard. `href` and `text` are raw and
/// escaped here; `attrs` is trusted attribute names placed before `href` (empty, or e.g.
/// `data-pr`), spaced here. The caller must pass only an http or https `href`.
pub(crate) fn external_link(attrs: &str, href: &str, text: &str) -> String {
    debug_assert!(events::is_web_url(href), "not a web URL: {href}");
    let attrs = if attrs.is_empty() {
        String::new()
    } else {
        format!("{attrs} ")
    };
    format!(
        "<a {attrs}href=\"{}\" target=\"_blank\" rel=\"noopener noreferrer\">{}<span class=\"visually-hidden\"> (opens in a new tab)</span></a>",
        escape(href),
        escape(text)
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
    let plain = events::is_plain(&project.name);
    let id = if plain {
        format!(" id=\"{}\"", escape(&project.name))
    } else {
        String::new()
    };
    let mut card = format!(
        "<article class=\"project\"{id} data-part=\"{}\" data-colour=\"{}\"><h2>{} <span data-tone=\"{}\">{}</span></h2>",
        parts::PROJECT.name(),
        ledger::palette_slot(&project.name),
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

    fn rule_at(selector: &str) -> &'static str {
        let start = STYLE.find(selector).unwrap_or_else(|| panic!("{selector}"));
        STYLE[start..].split('}').next().unwrap()
    }

    #[test]
    fn fades_animate_only_under_no_preference_motion() {
        let motion = "@media (prefers-reduced-motion: no-preference)";
        // The rules open at `at`, outermost first.
        let open_at = |at: usize| {
            let mut open = Vec::new();
            let mut start = 0;
            for (i, c) in STYLE[..at].char_indices() {
                match c {
                    '{' => {
                        open.push(STYLE[start..i].trim());
                        start = i + 1;
                    }
                    '}' => {
                        open.pop();
                        start = i + 1;
                    }
                    ';' => start = i + 1,
                    _ => {}
                }
            }
            open
        };
        let mut found = Vec::new();
        for (at, _) in STYLE
            .match_indices("animation:")
            .chain(STYLE.match_indices("animation-"))
        {
            let open = open_at(at);
            assert!(
                open.iter().any(|rule| rule.ends_with(motion)),
                "animation outside {motion}: {}",
                STYLE[at..].split(';').next().unwrap()
            );
            found.push(open.last().copied().unwrap());
        }
        // A fade could be a transition as well: one on opacity (or `all`) needs the same guard.
        for (at, _) in STYLE.match_indices("transition") {
            let declaration = STYLE[at..].split([';', '}']).next().unwrap();
            let fades = declaration
                .split(|c: char| !(c.is_ascii_alphanumeric() || c == '-'))
                .any(|word| word == "opacity" || word == "all");
            assert!(
                !fades || open_at(at).iter().any(|rule| rule.ends_with(motion)),
                "transition outside {motion}: {declaration}"
            );
        }
        for fade in ["in", "out"] {
            let selector = format!("[data-key][data-fade=\"{fade}\"]");
            assert!(
                found.contains(&selector.as_str()),
                "no animation on {selector}"
            );
        }
    }

    type Rgb = [f64; 3];

    fn parse_hex(value: &str) -> Rgb {
        let digits = value
            .trim()
            .strip_prefix('#')
            .unwrap_or_else(|| panic!("{value}"));
        assert!(digits.len() == 6 || digits.len() == 8, "{value}");
        let channel = |i: usize| f64::from(u8::from_str_radix(&digits[i..i + 2], 16).unwrap());
        [channel(0), channel(2), channel(4)]
    }

    fn luminance(rgb: Rgb) -> f64 {
        let linear = |c: f64| {
            let c = c / 255.0;
            if c <= 0.04045 {
                c / 12.92
            } else {
                ((c + 0.055) / 1.055).powf(2.4)
            }
        };
        0.2126 * linear(rgb[0]) + 0.7152 * linear(rgb[1]) + 0.0722 * linear(rgb[2])
    }

    fn contrast(a: Rgb, b: Rgb) -> f64 {
        let (a, b) = (luminance(a), luminance(b));
        (a.max(b) + 0.05) / (a.min(b) + 0.05)
    }

    /// `color-mix(in srgb, over percent%, under)`: a straight per-channel blend.
    fn mix(over: Rgb, percent: f64, under: Rgb) -> Rgb {
        let p = percent / 100.0;
        [0, 1, 2].map(|i| over[i] * p + under[i] * (1.0 - p))
    }

    /// The Project share of a busy Slot card's background, read from the rule rather than repeated.
    fn slot_tint_percent() -> f64 {
        let rule = rule_at("section[data-part=\"slots\"] li[data-colour] {");
        let mix = "background: color-mix(in srgb, var(--project) ";
        let start = rule.find(mix).expect(rule) + mix.len();
        rule[start..]
            .split('%')
            .next()
            .unwrap()
            .parse()
            .expect(rule)
    }

    /// Every palette block in STYLE, named by its Look and side, with its token text.
    fn palettes() -> Vec<(String, &'static str)> {
        STYLE
            .match_indices("--bg:")
            .map(|(at, _)| {
                let head = &STYLE[..at];
                let header = &head[head.rfind(":root").unwrap()..];
                let look = header
                    .split_once("data-look=\"")
                    .map_or("ledger", |(_, rest)| rest.split('"').next().unwrap());
                let dark = header.contains("data-theme=\"dark\"")
                    || header.contains(":not([data-theme=\"light\"])")
                    || header.contains("color-scheme: dark;");
                let side = if dark { "dark" } else { "light" };
                (
                    format!("{look} {side}"),
                    STYLE[at..].split('}').next().unwrap(),
                )
            })
            .collect()
    }

    /// Text colours must reach 4.5:1 (WCAG 1.4.3) on both grounds and on every tinted Slot card;
    /// each Project's ring shade must reach 3:1 (WCAG 1.4.11) on the chart track and the tinted cards.
    fn contrast_failures(name: &str, block: &str, tint: f64) -> Vec<String> {
        let tokens: std::collections::HashMap<&str, &str> = block
            .split(';')
            .filter_map(|decl| decl.split_once(':'))
            .map(|(token, value)| (token.trim(), value.trim()))
            .collect();
        let colour = |token: &str| {
            parse_hex(
                tokens
                    .get(token)
                    .unwrap_or_else(|| panic!("{name}: {token} is not defined")),
            )
        };
        let mut failures = Vec::new();
        let mut check = |text: &str, ground: &str, ground_rgb: Rgb, needs: f64| {
            let ratio = contrast(colour(text), ground_rgb);
            if ratio < needs {
                failures.push(format!(
                    "{name}: {text} on {ground} is {ratio:.2}, needs {needs}"
                ));
            }
        };
        for text in [
            "--text",
            "--muted",
            "--faint",
            "--warning",
            "--failure",
            "--success",
        ] {
            for ground in ["--bg", "--surface"] {
                check(text, ground, colour(ground), 4.5);
            }
        }
        for n in 0..8 {
            for ground in ["--bg", "--surface"] {
                check(&format!("--project-text-{n}"), ground, colour(ground), 4.5);
            }
            let card = mix(colour(&format!("--project-{n}")), tint, colour("--surface"));
            for text in ["--text", "--muted"] {
                check(
                    text,
                    &format!("the Slot card tinted by --project-{n}"),
                    card,
                    4.5,
                );
            }
            // A chart segment's ring sits on the chart track, which is --soft.
            check(
                &format!("--project-text-{n}"),
                "--soft",
                colour("--soft"),
                3.0,
            );
            // The dot's ring is drawn in this shade, and a dot may sit inside a tinted Slot card.
            check(
                &format!("--project-text-{n}"),
                &format!("the Slot card tinted by --project-{n}"),
                card,
                3.0,
            );
        }
        failures
    }

    #[test]
    fn every_project_mark_carries_a_text_shade_ring() {
        // The busy Slot card is a tinted ground (its text is checked above); its border is decorative.
        let exempt = "section[data-part=\"slots\"] li[data-colour] {";
        let marks: Vec<&str> = STYLE
            .split('}')
            .filter(|rule| rule.contains("var(--project)"))
            .filter(|rule| !rule.contains(exempt))
            .collect();
        assert!(marks.len() >= 4, "{marks:?}");
        for rule in marks {
            assert!(
                rule.contains("box-shadow: inset 0 0 0 1px var(--project-text);"),
                "{rule}"
            );
        }
    }

    #[test]
    fn every_look_reaches_text_contrast() {
        let palettes = palettes();
        // A Look the parser skips would otherwise go unchecked.
        let mut expected: Vec<String> = Look::ALL
            .into_iter()
            .flat_map(|look| {
                let sides = match look.one_side() {
                    Some(Side::Light) => vec!["light"],
                    Some(Side::Dark) => vec!["dark"],
                    // Dark is written twice: for the system and for a pinned theme.
                    None => vec!["light", "dark", "dark"],
                };
                sides
                    .into_iter()
                    .map(move |side| format!("{} {side}", look.query_value()))
            })
            .collect();
        let mut found: Vec<&str> = palettes.iter().map(|(name, _)| name.as_str()).collect();
        expected.sort();
        found.sort();
        assert_eq!(found, expected);
        let tint = slot_tint_percent();
        let failures: Vec<String> = palettes
            .iter()
            .flat_map(|(name, block)| contrast_failures(name, block, tint))
            .collect();
        assert!(failures.is_empty(), "{}", failures.join("\n"));
    }

    #[test]
    fn contrast_check_reports_a_colour_set_below_contrast() {
        let (name, block) = palettes().remove(0);
        let dimmed = format!("{block}\n--faint: #f4f5f7;");
        let failures = contrast_failures(&name, &dimmed, slot_tint_percent());
        assert!(
            failures
                .iter()
                .any(|f| f.starts_with(&format!("{name}: --faint on --bg is"))),
            "{failures:?}"
        );
        assert!(
            !failures.iter().any(|f| f.contains("--text on")),
            "{failures:?}"
        );
    }

    #[test]
    fn contrast_check_reports_a_project_text_colour_below_contrast() {
        let (name, block) = palettes().remove(0);
        let washed = format!("{block}\n--project-text-3: #f4f5f7;");
        let failures = contrast_failures(&name, &washed, slot_tint_percent());
        assert!(
            failures
                .iter()
                .any(|f| f.starts_with(&format!("{name}: --project-text-3 on --bg is"))),
            "{failures:?}"
        );
        assert!(
            !failures.iter().any(|f| f.contains("--project-text-2 on")),
            "{failures:?}"
        );
    }

    #[test]
    fn contrast_check_reports_a_washed_project_text_on_a_dark_palette() {
        let (name, block) = palettes()
            .into_iter()
            .find(|(name, _)| name == "nord dark")
            .unwrap();
        let washed = format!("{block}\n--project-text-3: #434c5e;");
        let failures = contrast_failures(&name, &washed, slot_tint_percent());
        assert!(
            failures
                .iter()
                .any(|f| f.starts_with(&format!("{name}: --project-text-3 on --soft is"))),
            "{failures:?}"
        );
    }

    #[test]
    fn ledger_prose_links_are_underlined() {
        let rule = rule_at("body[data-page=\"ledger\"] section p a {");
        assert!(rule.contains("text-decoration: underline"), "{rule}");
    }

    /// A length in px, reading rem as 16px.
    fn px(rule: &str, property: &str) -> f32 {
        let value = rule
            .split(&format!("{property}:"))
            .nth(1)
            .unwrap_or_else(|| panic!("no {property} in {rule}"));
        // A shorthand such as `gap` lists row then column; the first token is the row.
        let value = value
            .split(';')
            .next()
            .unwrap()
            .split_whitespace()
            .next()
            .unwrap();
        match value.strip_suffix("rem") {
            Some(rem) => rem.parse::<f32>().unwrap() * 16.0,
            None => value.strip_suffix("px").unwrap().parse().unwrap(),
        }
    }

    #[test]
    fn history_pr_link_target_is_at_least_24_by_24_pixels() {
        let rule = rule_at("section[data-part=\"history\"] li > div > a[data-pr] {");
        assert!(px(rule, "min-width") >= 24.0, "{rule}");
        assert!(px(rule, "min-height") >= 24.0, "{rule}");
    }

    #[test]
    fn history_filter_links_have_room_to_wrap_without_overlapping() {
        let rule = history_rule("> p:first-of-type");
        assert!(rule.contains("display: flex"), "{rule}");
        assert!(rule.contains("flex-wrap: wrap"), "{rule}");
        assert!(px(rule, "gap") >= 4.0, "{rule}");
    }

    #[test]
    fn history_time_is_raised_above_the_stretched_link() {
        let rule = rule_at("section[data-part=\"history\"] time {");
        assert!(rule.contains("z-index: 1"), "{rule}");
        assert!(rule.contains("position: relative"), "{rule}");
    }

    const HISTORY: &str = "section[data-part=\"history\"]";

    fn history_rule(selector: &str) -> &'static str {
        let head = format!("{HISTORY} {selector} {{");
        let start = STYLE.find(&head).unwrap_or_else(|| panic!("{head}"));
        STYLE[start..].split('}').next().unwrap()
    }

    fn rem_font_size(rule: &str) -> f32 {
        let value = rule
            .split("font-size:")
            .nth(1)
            .unwrap_or_else(|| panic!("no font-size in {rule}"));
        let value = value.split(';').next().unwrap().trim();
        value
            .strip_suffix("rem")
            .unwrap_or_else(|| panic!("not rem: {value}"))
            .parse()
            .unwrap()
    }

    #[test]
    fn history_rows_share_one_font_size_below_the_body() {
        // The body is 16px, i.e. 1rem.
        assert!(rem_font_size(history_rule("li > div")) < 1.0);

        // The pull request link stays small.
        assert!(
            rem_font_size(history_rule("li > div > a[data-pr]"))
                < rem_font_size(history_rule("li > div"))
        );

        // Columns inherit the row size, so only the PR link may set its own.
        let overriding: Vec<&str> = STYLE
            .split('}')
            .filter_map(|rule| rule.split_once('{'))
            .filter(|(_, body)| body.contains("font-size") || body.contains("font:"))
            .flat_map(|(selectors, _)| selectors.split(','))
            .map(str::trim)
            .filter(|selector| selector.contains(HISTORY) && !selector.ends_with("> h2"))
            .filter(|selector| {
                let selector = selector.strip_prefix(HISTORY).unwrap_or(selector).trim();
                !matches!(
                    selector,
                    "li > div" | "li > div > a[data-pr]" | "h3" | "> p:first-of-type"
                )
            })
            .collect();
        assert!(overriding.is_empty(), "{overriding:?}");
    }

    #[test]
    fn history_day_headings_are_smaller_than_rows() {
        assert!(rem_font_size(history_rule("h3")) < rem_font_size(history_rule("li > div")));
    }

    #[test]
    fn readable_log_rows_are_coloured_by_kind() {
        let list = rule_at("section[data-part=\"open-child\"] ol[data-readable] {");
        assert!(list.contains("font: var(--log-font)"), "{list}");
        assert!(list.contains("white-space: pre-wrap"), "{list}");
        assert!(list.contains("list-style: none"), "{list}");
        for (kind, colour) in [
            ("speech", "--text"),
            ("tool-call", "--success"),
            ("tool-result", "--muted"),
            ("system", "--warning"),
            ("thinking", "--muted"),
        ] {
            let row = rule_at(&format!("ol[data-readable] > li[data-kind=\"{kind}\"] {{"));
            assert!(row.contains(&format!("color: var({colour})")), "{row}");
        }
    }

    #[test]
    fn open_log_and_peek_share_one_font_and_the_log_wraps() {
        let root = rule_at(":root {");
        let decl = root
            .lines()
            .find(|l| l.trim_start().starts_with("--log-font:"))
            .expect("shared --log-font in the neutral :root");
        assert!(decl.contains("12px/1.5 ui-monospace"), "{decl}");
        let font = "font: var(--log-font);";
        let peek = rule_at("section[data-part=\"running\"] pre.peek {");
        assert!(peek.contains(font), "{peek}");
        let log = rule_at("section[data-part=\"open-child\"] pre {");
        assert!(log.contains(font), "{log}");
        assert!(log.contains("white-space: pre-wrap"), "{log}");
        assert!(log.contains("overflow-wrap: anywhere"), "{log}");
    }

    #[test]
    fn card_open_overlay_rounds_only_the_top_unless_the_card_ends_the_item() {
        let rule = rule_at("section[data-part=\"running\"] .card-open {");
        assert!(rule.contains("border-radius: 10px 10px 0 0"), "{rule}");
        let last =
            rule_at("section[data-part=\"running\"] > ul > li > .card:last-child .card-open {");
        assert!(last.contains("border-radius: 10px;"), "{last}");
    }

    #[test]
    fn history_links_are_styled_by_attribute_not_column_position() {
        assert!(!STYLE.contains("nth-child"), "column position in the CSS");
        assert!(
            !STYLE.contains("a:last-child"),
            "column position in the CSS"
        );
        assert!(STYLE.contains("li > div > a[data-open]::after"));
        assert!(STYLE.contains("li > div > a[data-pr] {"));
        assert!(!STYLE.contains("\n[data-bar]"), "global bar rule is dead");
    }

    #[test]
    fn log_tabs_are_small_bordered_tabs() {
        let tab = rule_at("section[data-part=\"open-child\"] ul[aria-label=\"Logs\"] a {");
        assert!(tab.contains("border: 1px solid var(--hairline)"), "{tab}");
        let size = |rule: &str, prefix: &str, suffix: &str| -> f32 {
            let rest = rule
                .split(prefix)
                .nth(1)
                .unwrap_or_else(|| panic!("{prefix} in {rule}"));
            rest.split(suffix).next().unwrap().trim().parse().unwrap()
        };
        let body = size(rule_at("body {"), "font:", "px");
        let tab_px = size(tab, "font-size:", "rem") * 16.0;
        assert!(tab_px < body, "tab {tab_px}px vs body {body}px");
    }

    #[test]
    fn close_and_view_toggle_share_the_tab_row_at_tab_size() {
        let row = rule_at("section[data-part=\"open-child\"] .tabs {");
        assert!(row.contains("display: flex"), "{row}");
        assert!(row.contains("align-items: baseline"), "{row}");
        let action = rule_at(
            "section[data-part=\"open-child\"] .close, section[data-part=\"open-child\"] .view {",
        );
        assert!(action.contains("font-size: 0.8125rem"), "{action}");
        assert!(!action.contains("float"), "{action}");
        assert!(!action.contains("padding-bottom"), "{action}");
    }

    #[test]
    fn selected_log_tab_joins_the_panel() {
        let tab = rule_at("section[data-part=\"open-child\"] ul[aria-label=\"Logs\"] a {");
        assert!(tab.contains("background: var(--bg)"), "{tab}");
        let selected =
            rule_at("section[data-part=\"open-child\"] ul[aria-label=\"Logs\"] a[aria-current] {");
        assert!(
            selected.contains("background: var(--surface)"),
            "{selected}"
        );
        assert!(
            selected.contains("border-bottom-color: var(--surface)"),
            "{selected}"
        );
        assert!(selected.contains("font-weight: 600"), "{selected}");
        assert!(selected.contains("position: relative"), "{selected}");
        let strip = rule_at("section[data-part=\"open-child\"] ul[aria-label=\"Logs\"] {");
        assert!(strip.contains("margin-bottom: -1px"), "{strip}");
    }

    #[test]
    fn open_child_shade_transition_sits_under_the_reduced_motion_check() {
        let head = "@media (prefers-reduced-motion: no-preference)";
        let mut blocks = Vec::new();
        let mut from = 0;
        while let Some(found) = STYLE[from..].find(head) {
            let start = from + found;
            let mut depth = 0;
            let mut end = None;
            for (i, c) in STYLE[start..].char_indices() {
                match c {
                    '{' => depth += 1,
                    '}' => {
                        depth -= 1;
                        if depth == 0 {
                            end = Some(start + i + 1);
                            break;
                        }
                    }
                    _ => {}
                }
            }
            let end = end.expect("block closes");
            blocks.push((start, end));
            from = end;
        }

        let open_child = "section[data-part=\"open-child\"] {";
        assert!(
            blocks.iter().any(|&(start, end)| {
                STYLE[start..end]
                    .split_once(open_child)
                    .is_some_and(|(_, rule)| {
                        rule.split('}')
                            .next()
                            .unwrap()
                            .contains("transition: height 0.2s")
                    })
            }),
            "open-child height transition is not inside a reduced-motion block"
        );

        let mut outside = String::new();
        let mut last = 0;
        for &(start, end) in &blocks {
            outside.push_str(&STYLE[last..start]);
            last = end;
        }
        outside.push_str(&STYLE[last..]);
        // A shorthand naming no property (`transition: 0.2s`) transitions `all`, height included.
        let timing = ["ease", "ease-in", "ease-out", "ease-in-out", "linear"];
        let property = |t: &&str| {
            !timing.contains(t) && !t.starts_with(|c: char| c.is_ascii_digit() || c == '.')
        };
        for rule in outside.split('}') {
            let body = rule.rsplit('{').next().unwrap();
            for decl in body.split(';') {
                let Some((name, value)) = decl.split_once(':') else {
                    continue;
                };
                let name = name.trim();
                if name != "transition" && name != "transition-property" {
                    continue;
                }
                for item in value.split(',') {
                    let tokens: Vec<&str> = item.split_whitespace().collect();
                    let broad = tokens.iter().any(|&t| t == "height" || t == "all")
                        || (name == "transition" && !tokens.iter().any(property));
                    assert!(
                        !broad,
                        "height or all transition outside the reduced-motion check: {rule}"
                    );
                }
            }
        }
    }

    const TOKENS: [&str; 28] = [
        "--bg:",
        "--surface:",
        "--text:",
        "--muted:",
        "--hairline:",
        "--faint:",
        "--dash:",
        "--soft:",
        "--warning:",
        "--failure:",
        "--success:",
        "--project-0:",
        "--project-1:",
        "--project-2:",
        "--project-3:",
        "--project-4:",
        "--project-5:",
        "--project-6:",
        "--project-7:",
        "--project-text-0:",
        "--project-text-1:",
        "--project-text-2:",
        "--project-text-3:",
        "--project-text-4:",
        "--project-text-5:",
        "--project-text-6:",
        "--project-text-7:",
        "--shadow:",
    ];

    const LOOK_VARIANTS: [(&str, &str); 18] = [
        ("ledger light", ledger_light!()),
        ("ledger dark", ledger_dark!()),
        ("solarized light", solarized_light!()),
        ("solarized dark", solarized_dark!()),
        ("catppuccin latte", catppuccin_latte!()),
        ("catppuccin frappe", catppuccin_frappe!()),
        ("catppuccin macchiato", catppuccin_macchiato!()),
        ("catppuccin mocha", catppuccin_mocha!()),
        ("gruvbox light", gruvbox_light!()),
        ("gruvbox dark", gruvbox_dark!()),
        ("tokyo night day", tokyo_night_day!()),
        ("tokyo night night", tokyo_night_night!()),
        ("tokyo night storm", tokyo_night_storm!()),
        ("tokyo night moon", tokyo_night_moon!()),
        ("alucard", alucard!()),
        ("dracula", dracula!()),
        ("nord", nord!()),
        ("nord snow storm", nord_snow_storm!()),
    ];

    #[test]
    fn every_look_defines_every_colour_in_both_variants() {
        for (name, values) in LOOK_VARIANTS {
            for token in TOKENS {
                assert_eq!(values.matches(token).count(), 1, "{name} lacks {token}");
            }
        }
    }

    #[test]
    fn every_look_in_the_menu_has_its_own_rules() {
        for look in Look::ALL {
            if let Some(value) = look.value() {
                let selector = format!(":root[data-look=\"{value}\"]");
                assert!(STYLE.contains(&selector), "no rules for {value}");
            }
        }
    }

    #[test]
    fn each_look_pairs_its_own_light_and_dark_flavours() {
        // Each flavour's official base, written apart from the macros so a swapped pairing fails.
        let looks = [
            ("catppuccin-frappe", "#eff1f5", "#303446"),
            ("catppuccin-macchiato", "#eff1f5", "#24273a"),
            ("catppuccin-mocha", "#eff1f5", "#1e1e2e"),
            ("gruvbox", "#fbf1c7", "#3c3836"),
            ("tokyo-night", "#e1e2e7", "#1a1b26"),
            ("tokyo-night-storm", "#e1e2e7", "#24283b"),
            ("tokyo-night-moon", "#e1e2e7", "#222436"),
            ("dracula", "#fffbeb", "#282a36"),
        ];
        let rule = |selector: String| {
            let rest = STYLE.split(&format!("{selector} {{")).nth(1).unwrap();
            rest.split('}').next().unwrap().to_string()
        };
        for (look, light, dark) in looks {
            let root = format!(":root[data-look=\"{look}\"]");
            let surface = |hex: &str| format!("--surface: {hex};");
            assert!(rule(root.clone()).contains(&surface(light)), "{look} light");
            let system = rule(format!("{root}:not([data-theme=\"light\"])"));
            assert!(system.contains(&surface(dark)), "{look} system dark");
            let pinned = rule(format!("{root}[data-theme=\"dark\"]"));
            assert!(pinned.contains(&surface(dark)), "{look} pinned dark");
        }
    }

    #[test]
    fn a_one_sided_look_has_one_rule_holding_its_side_and_scheme() {
        // Written apart from the macro so a swapped side fails.
        let looks = [
            ("nord", "dark", "#3b4252"),
            ("nord-snow-storm", "light", "#eceff4"),
        ];
        for (look, scheme, surface) in looks {
            let selector = format!(":root[data-look=\"{look}\"] {{");
            assert_eq!(STYLE.matches(&selector).count(), 1, "{look}");
            let rest = STYLE.split(&selector).nth(1).unwrap();
            let rule = rest.split('}').next().unwrap();
            assert!(rule.contains(&format!("color-scheme: {scheme};")), "{look}");
            assert!(rule.contains(&format!("--surface: {surface};")), "{look}");
            let neutral = STYLE.find(":root[data-theme=\"dark\"] {").unwrap();
            assert!(
                STYLE.find(&selector).unwrap() > neutral,
                "{look} source order"
            );
            assert!(!STYLE.contains(&format!(":root[data-look=\"{look}\"]:not(")));
            assert!(!STYLE.contains(&format!(":root[data-look=\"{look}\"][data-theme")));
        }
    }

    #[test]
    fn header_pills_take_their_baseline_from_a_line_box_like_the_summary() {
        assert!(STYLE.contains("header p a, header p span[role=img] { display: inline-block; }"));
        assert!(
            STYLE.contains("header p svg { width: 1em; height: 1em; vertical-align: -0.15em; }")
        );
        assert!(
            !STYLE
                .lines()
                .any(|rule| rule.trim_start().starts_with("header p")
                    && rule.contains("inline-flex")),
            "a flex pill has no text baseline"
        );
    }

    #[test]
    fn each_look_has_one_palette_in_hue_order_for_both_variants() {
        let pastel = [
            "#60a5fa", "#34d399", "#f472b6", "#fbbf24", "#a78bfa", "#22d3ee", "#fb923c", "#f87171",
        ];
        let solarized = [
            "#268bd2", "#859900", "#d33682", "#b58900", "#6c71c4", "#2aa198", "#cb4b16", "#dc322f",
        ];
        let latte = [
            "#1e66f5", "#40a02b", "#ea76cb", "#df8e1d", "#8839ef", "#179299", "#fe640b", "#d20f39",
        ];
        let frappe = [
            "#8caaee", "#a6d189", "#f4b8e4", "#e5c890", "#ca9ee6", "#81c8be", "#ef9f76", "#e78284",
        ];
        let macchiato = [
            "#8aadf4", "#a6da95", "#f5bde6", "#eed49f", "#c6a0f6", "#8bd5ca", "#f5a97f", "#ed8796",
        ];
        let mocha = [
            "#89b4fa", "#a6e3a1", "#f5c2e7", "#f9e2af", "#cba6f7", "#94e2d5", "#fab387", "#f38ba8",
        ];
        let gruvbox_light = [
            "#076678", "#79740e", "#8f3f71", "#b57614", "#b16286", "#427b58", "#af3a03", "#9d0006",
        ];
        let gruvbox_dark = [
            "#83a598", "#b8bb26", "#d3869b", "#fabd2f", "#b16286", "#8ec07c", "#fe8019", "#fb4934",
        ];
        let tokyo_day = [
            "#2e7de9", "#587539", "#d20065", "#8c6c3e", "#7847bd", "#007197", "#b15c00", "#f52a65",
        ];
        let tokyo_night = [
            "#7aa2f7", "#9ece6a", "#ff007c", "#e0af68", "#9d7cd8", "#7dcfff", "#ff9e64", "#f7768e",
        ];
        let tokyo_moon = [
            "#82aaff", "#c3e88d", "#fca7ea", "#ffc777", "#c099ff", "#86e1fc", "#ff966c", "#ff757f",
        ];
        let alucard = [
            "#0081d6", "#14710a", "#a3144d", "#846e15", "#644ac9", "#036a96", "#a34d14", "#cb3a2a",
        ];
        let dracula = [
            "#6272a4", "#50fa7b", "#ff79c6", "#f1fa8c", "#bd93f9", "#8be9fd", "#ffb86c", "#ff5555",
        ];
        let nord = [
            "#81a1c1", "#a3be8c", "#b48ead", "#ebcb8b", "#5e81ac", "#88c0d0", "#d08770", "#bf616a",
        ];
        let nord_snow_storm = [
            "#668db4", "#719454", "#a87ca0", "#b2811f", "#44648f", "#4494ab", "#c87358", "#bf616a",
        ];
        let palette_of = |values: &str| {
            (0..8)
                .map(|n| {
                    let rest = values.split(&format!("--project-{n}: ")).nth(1).unwrap();
                    rest.split(';').next().unwrap().to_string()
                })
                .collect::<Vec<_>>()
        };
        for values in [ledger_light!(), ledger_dark!()] {
            assert_eq!(palette_of(values), pastel);
        }
        for values in [solarized_light!(), solarized_dark!()] {
            assert_eq!(palette_of(values), solarized);
        }
        assert_eq!(palette_of(catppuccin_latte!()), latte);
        assert_eq!(palette_of(catppuccin_frappe!()), frappe);
        assert_eq!(palette_of(catppuccin_macchiato!()), macchiato);
        assert_eq!(palette_of(catppuccin_mocha!()), mocha);
        assert_eq!(palette_of(gruvbox_light!()), gruvbox_light);
        assert_eq!(palette_of(gruvbox_dark!()), gruvbox_dark);
        assert_eq!(palette_of(tokyo_night_day!()), tokyo_day);
        for values in [tokyo_night_night!(), tokyo_night_storm!()] {
            assert_eq!(palette_of(values), tokyo_night);
        }
        assert_eq!(palette_of(tokyo_night_moon!()), tokyo_moon);
        assert_eq!(palette_of(alucard!()), alucard);
        assert_eq!(palette_of(dracula!()), dracula);
        assert_eq!(palette_of(nord!()), nord);
        assert_eq!(palette_of(nord_snow_storm!()), nord_snow_storm);
        assert_eq!(
            STYLE.matches("--project-0:").count(),
            32,
            "a palette outside the looks"
        );
    }

    /// Whether a single selector (no commas) can match something inside a Slot card, whose
    /// markup is `section[data-part="slots"] > ul > li > a > b, span` under `body`.
    fn reaches_slot_cards(selector: &str) -> bool {
        let selector = selector.trim();
        if (selector.contains("aria-label=") || selector.contains("data-part="))
            && !selector.contains("data-part=\"slots\"")
        {
            return false;
        }
        let mut outside_brackets = String::new();
        let mut depth = 0usize;
        for c in selector.chars() {
            match c {
                '[' => depth += 1,
                ']' => depth = depth.saturating_sub(1),
                _ if depth == 0 => outside_brackets.push(c),
                _ => {}
            }
        }
        if outside_brackets.contains('.') {
            return false;
        }
        let compounds: Vec<&str> = selector.split_whitespace().collect();
        if compounds.len() == 1 && compounds[0].starts_with(":root") {
            return false;
        }
        let card_span_attribute = ["span[data-colour]", "span[data-tone]"];
        let last = compounds.last().copied().unwrap_or_default();
        if card_span_attribute
            .iter()
            .any(|span| last.starts_with(span))
        {
            return false;
        }
        let outside = ["header", "article", "table", "th", "td", "pre"];
        !compounds.iter().any(|compound| {
            let tag = compound.split(|c: char| !c.is_ascii_alphanumeric() && c != '-');
            tag.into_iter()
                .next()
                .is_some_and(|tag| outside.contains(&tag))
        })
    }

    /// The clipping declarations found in rules whose selector could reach a Slot card.
    fn slot_card_clippers(css: &str) -> Vec<String> {
        let mut bare = String::new();
        for (index, piece) in css.split("/*").enumerate() {
            match (index, piece.split_once("*/")) {
                (0, _) => bare.push_str(piece),
                (_, Some((_, after))) => bare.push_str(after),
                (_, None) => {}
            }
        }
        bare.split('}')
            .filter_map(|rule| rule.rsplit_once('{'))
            .filter(|(selectors, _)| selectors.split(',').any(reaches_slot_cards))
            .flat_map(|(_, declarations)| {
                declarations
                    .split(';')
                    .filter_map(|declaration| declaration.split_once(':'))
                    .map(|(property, value)| (property.trim(), value.trim()))
                    .filter(|(property, value)| {
                        let overflow =
                            matches!(*property, "overflow" | "overflow-x" | "overflow-y")
                                && (value.contains("hidden") || value.contains("clip"));
                        overflow
                            || matches!(*property, "text-overflow" | "height" | "max-height")
                            || property.ends_with("line-clamp")
                            || value.contains("nowrap")
                    })
                    .map(move |(property, _)| format!("{property} in {declarations}"))
            })
            .collect()
    }

    #[test]
    fn slot_card_scan_reaches_cards_through_broad_selectors() {
        for rule in [
            "section li { overflow: hidden; }",
            ":root[data-look=\"x\"] section li { text-overflow: ellipsis; }",
            "a, .x { white-space: nowrap; }",
            "section[data-part=\"slots\"] b { height: 1rem; }",
            "section li { max-height: 2rem; }",
            "li { overflow:hidden; }",
            "a { overflow-x: clip; }",
            "b { -webkit-line-clamp: 2; }",
            "a[href$=\".x\"] { overflow: hidden; }",
        ] {
            assert_eq!(slot_card_clippers(rule).len(), 1, "{rule}");
        }
        for rule in [
            "header a { white-space: nowrap; }",
            "section[data-part=\"history\"] li { overflow: hidden; }",
            ".peek { overflow: hidden; }",
            "pre { overflow: hidden; }",
            ":root[data-look=\"x\"] { height: 1px; }",
            "span[data-colour] { height: 1px; }",
            "section[data-part=\"slots\"] li { line-height: 1.2; min-height: 0; overflow-wrap: anywhere; }",
        ] {
            assert!(slot_card_clippers(rule).is_empty(), "{rule}");
        }
    }

    #[test]
    fn slot_cards_show_their_whole_text_in_a_wrapping_grid() {
        assert_eq!(slot_card_clippers(STYLE), Vec::<String>::new());
        let strip = STYLE
            .split('}')
            .find(|rule| rule.contains("section[data-part=\"slots\"] ul {"))
            .expect("Slots ul rule");
        for wrapping in ["var(--slot-width)", "grid-auto-rows: 1fr"] {
            assert!(strip.contains(wrapping), "{wrapping} missing: {strip}");
        }
    }

    /// The value a rule gives `property`, matched whole so `color` is not `background-color`.
    fn declared<'a>(rule: &'a str, property: &str) -> &'a str {
        rule.split(['{', ';'])
            .find_map(|decl| decl.trim().strip_prefix(&format!("{property}:")))
            .unwrap_or_else(|| panic!("{property} missing in {rule}"))
            .trim()
    }

    /// A length declared in `px` or `rem` (16px to the rem), in pixels.
    fn declared_pixels(rule: &str, property: &str) -> f64 {
        let value = declared(rule, property);
        if let Some(px) = value.strip_suffix("px") {
            px.parse().expect(value)
        } else if let Some(rem) = value.strip_suffix("rem") {
            rem.parse::<f64>().expect(value) * 16.0
        } else {
            panic!("{property}: {value} is not in px or rem")
        }
    }

    #[test]
    fn project_action_glyph_buttons_are_at_least_24_by_24_pixels() {
        let rule = rule_at("button.glyph {");
        for property in ["min-width", "min-height"] {
            let pixels = declared_pixels(rule, property);
            assert!(pixels >= 24.0, "{property} is {pixels}px: {rule}");
        }
    }

    #[test]
    fn project_action_glyphs_reach_three_to_one_on_each_ground_in_every_look() {
        let rules = [
            rule_at("button.glyph {"),
            rule_at("button.glyph:disabled {"),
        ];
        // The button is transparent, so it sits on what its Project is drawn on: the Ledger's
        // list on the page ground, the Projects page's card on the surface.
        assert_eq!(declared(rules[0], "background"), "transparent");
        for (name, values) in LOOK_VARIANTS {
            for rule in rules {
                let var = declared(rule, "color");
                let token = var
                    .strip_prefix("var(")
                    .and_then(|rest| rest.strip_suffix(')'))
                    .unwrap_or_else(|| panic!("{var} is not a var()"));
                for ground in ["--bg", "--surface"] {
                    let ratio = contrast(
                        parse_hex(declared(values, token)),
                        parse_hex(declared(values, ground)),
                    );
                    assert!(ratio >= 3.0, "{name}: {token} on {ground} is {ratio:.2}:1");
                }
            }
        }
    }

    #[test]
    fn project_action_glyphs_show_their_wording_on_hover_and_keyboard_focus() {
        let rule = rule_at("button.glyph:hover::after");
        let selector = rule.split('{').next().unwrap();
        for trigger in [
            "button.glyph:hover::after",
            "button.glyph:focus-visible::after",
        ] {
            assert!(selector.contains(trigger), "{trigger} missing: {rule}");
        }
        assert_eq!(declared(rule, "content"), "attr(aria-label)");
        // Pointer events pass through so the tip cannot take the hover from a neighbour.
        assert_eq!(declared(rule, "pointer-events"), "none");
        assert_eq!(declared(rule, "white-space"), "nowrap");
        // The tip reads like the chart's: ink on the page ground, so the Looks' text contrast holds.
        assert_eq!(declared(rule, "color"), "var(--text)");
        assert_eq!(declared(rule, "background"), "var(--bg)");
    }

    #[test]
    fn chart_segments_carry_no_outline() {
        let segment = rule_at("section[data-part=\"last-24-hours\"] i {");
        assert!(!segment.contains("outline"), "{segment}");
    }

    #[test]
    fn chart_bars_reach_three_to_one_against_their_track_in_every_look() {
        fn token_in<'a>(declarations: &'a str, name: &str) -> &'a str {
            let rest = declarations
                .split(&format!("{name}:"))
                .nth(1)
                .unwrap_or_else(|| panic!("{name} missing"));
            rest.split(';').next().unwrap().trim()
        }
        fn var_name(declaration: &str) -> &str {
            declaration
                .split("var(")
                .nth(1)
                .and_then(|rest| rest.split(')').next())
                .unwrap_or_else(|| panic!("no var() in {declaration}"))
        }
        fn luminance(hex: &str) -> f64 {
            let channel = |at: usize| {
                let value = u8::from_str_radix(&hex[at..at + 2], 16).expect(hex) as f64 / 255.0;
                if value <= 0.04045 {
                    value / 12.92
                } else {
                    ((value + 0.055) / 1.055).powf(2.4)
                }
            };
            0.2126 * channel(1) + 0.7152 * channel(3) + 0.0722 * channel(5)
        }

        let segment = rule_at("section[data-part=\"last-24-hours\"] i {");
        let ring = var_name(token_in(segment, "box-shadow"));
        let track = rule_at("section[data-part=\"last-24-hours\"] li {");
        let track = var_name(token_in(track, "background"));
        for (name, values) in LOOK_VARIANTS {
            let ground = luminance(token_in(values, track));
            // Count the shades from the Look itself, so a ninth colour is checked too.
            let shades: Vec<String> = (0..)
                .map(|n| format!("{ring}-{n}"))
                .take_while(|shade| values.contains(&format!("{shade}:")))
                .collect();
            assert!(!shades.is_empty(), "{name}: no {ring}-N shades");
            for shade in shades {
                let bar = luminance(token_in(values, &shade));
                let ratio = (bar.max(ground) + 0.05) / (bar.min(ground) + 0.05);
                assert!(ratio >= 3.0, "{name}: {shade} on {track} is {ratio:.2}:1");
            }
        }
    }

    #[test]
    fn project_marks_mix_at_the_issues_strengths() {
        let mix =
            |percent: u32| format!("color-mix(in srgb, var(--project) {percent}%, var(--surface))");
        let marks = [
            ("section[data-part=\"slots\"] li[data-colour] {", mix(13)),
            ("section[data-part=\"slots\"] li[data-colour] {", mix(40)),
            ("section[data-part=\"last-24-hours\"] i {", mix(70)),
            ("section[data-part=\"history\"] [data-bar] {", mix(55)),
            (
                "section[data-part=\"running\"] .dot {",
                "background: var(--project);".to_string(),
            ),
        ];
        for (selector, declaration) in marks {
            let start = STYLE
                .find(selector)
                .unwrap_or_else(|| panic!("rule {selector}"));
            let rule = STYLE[start..].split('}').next().unwrap();
            assert!(
                rule.contains(&declaration),
                "{selector} lacks {declaration}: {rule}"
            );
        }
    }

    #[test]
    fn the_chart_figures_stay_readable_to_assistive_tech_until_revealed() {
        let base = rule_at("section[data-part=\"last-24-hours\"] li span {");
        assert!(!base.contains("display: none"), "{base}");
        assert!(base.contains("clip-path: inset(50%)"), "{base}");
        // One rule for both triggers so a keyboard user never sees fewer figures than a pointer.
        // Escape sets data-dismissed to hide the figures visually (WCAG 1.4.13) while the
        // clipped base rule keeps them readable.
        let reveal =
            rule_at("section[data-part=\"last-24-hours\"] li:hover:not([data-dismissed]) span");
        assert!(
            reveal.contains("li:focus-visible:not([data-dismissed]) span"),
            "{reveal}"
        );
        // A mouse click focuses the bar too; plain :focus would pin its figures open.
        assert!(!reveal.contains("li:focus:not("), "{reveal}");
        assert!(reveal.contains("clip-path: none"), "{reveal}");
        // The bars sit 3px apart; a 2px ring with no offset fits that gap instead of covering a neighbour.
        let ring = rule_at("section[data-part=\"last-24-hours\"] li:focus-visible {");
        assert!(ring.contains("outline: 2px solid"), "{ring}");
        assert!(ring.contains("outline-offset: 0;"), "{ring}");
        // Both reveals use z-index 1, so a hovered bar needs a higher layer than a focused neighbour.
        let hovered =
            rule_at("section[data-part=\"last-24-hours\"] li:hover:not([data-dismissed]) span {");
        assert!(hovered.contains("z-index: 2;"), "{hovered}");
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
