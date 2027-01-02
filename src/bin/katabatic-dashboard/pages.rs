use std::path::Path;
use std::time::SystemTime;

use crate::api;
use crate::assets;
use crate::http::{Actions, Response};
use crate::logs;
use crate::markup::{escape, is_plain};
use crate::query::{Look, Query, Side};
use crate::read_model::Explanation;
use katabatic::status_reader::{self, Reading};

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
        "/" => app_page(
            state_root,
            &query,
            actions,
            now,
            200,
            "Katabatic",
            Inline::History,
        ),
        "/projects" => app_page(
            state_root,
            &query,
            actions,
            now,
            200,
            "Projects",
            Inline::Projects,
        ),
        "/events" => app_page(
            state_root,
            &query,
            actions,
            now,
            200,
            "Events",
            Inline::Events,
        ),
        _ => child_page(state_root, &query, actions, path, now)
            .or_else(|| match logs::serve(state_root, path, range, readable) {
                Ok(served) => served,
                // Not 200: a client fetching a log must not take the explanation for its bytes.
                Err(unavailable) => Some(Response::text(503, unavailable.plain())),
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
fn child_page(
    state_root: &Path,
    query: &Query,
    actions: &Actions,
    path: &str,
    now: SystemTime,
) -> Option<Response> {
    let id = path.strip_prefix("/child/")?;
    if !is_plain(id) {
        return None;
    }
    // Live first: see `app_page`.
    let live = api::live(state_root, actions, now).body;
    let blocks = match api::child_with_etag(state_root, id, now) {
        // No page, so the address is the app's "No such page".
        api::InlineChild::Unknown => return None,
        api::InlineChild::Unread => Vec::new(),
        api::InlineChild::Found(etag, body) => vec![("child", Some((etag, body)))],
    };
    Some(page_shell(live, blocks, query, actions, 200, "Child"))
}

/// The Child the Ledger's `open` names, when it is plain and has started: the app draws its logs
/// at once. Any other `open` carries nothing, and the Ledger draws as usual.
fn open_child(state_root: &Path, query: &Query, now: SystemTime) -> Option<(String, Vec<u8>)> {
    let id = query.get("open").filter(|id| is_plain(id))?;
    match api::child_with_etag(state_root, id, now) {
        api::InlineChild::Found(etag, body) => Some((etag, body)),
        api::InlineChild::Unknown | api::InlineChild::Unread => None,
    }
}

/// The Projects the status file names, none when it cannot be read: the names the Events filter
/// offers besides those of the rows themselves.
pub(crate) fn status_projects(state_root: &Path) -> Vec<String> {
    match status_reader::read(state_root) {
        Reading::Decoded(status) => status.projects.iter().map(|p| p.name.clone()).collect(),
        _ => Vec::new(),
    }
}

/// The `color-scheme` a look declares: both sides unless the look has one only.
fn color_scheme(look: Look) -> &'static str {
    match look.one_side() {
        Some(Side::Light) => "light",
        Some(Side::Dark) => "dark",
        None => "light dark",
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

/// A block the page carries: the script's `id` and, when it has one, the list's `ETag` and body.
type Block = (&'static str, Option<(String, Vec<u8>)>);

/// What the app's page carries besides the Live view.
enum Inline {
    /// The Events list its query asks for, left out when it is not a 200: the app then asks.
    Events,
    /// The Projects resource, which has no query.
    Projects,
    /// The History its query asks for, left out when it is not a 200: the app then asks; and,
    /// when its `open` names a started Child, that Child's facts as the `child` block.
    History,
    /// A page that has no list to draw first: one with no page at that address.
    Nothing,
}

/// The page the app draws: the Live view as an inert JSON block, the stylesheet, the blocking
/// first-frame script and the bundle, with nothing inline that runs. It names its build on
/// `<html>`, and carries the list its page draws, with that list's `ETag`, as a second block
/// (`events`, `projects` or `history`), so the first view arrives filled in. The Ledger also
/// carries the `child` block of the Child it has open.
fn app_page(
    state_root: &Path,
    query: &Query,
    actions: &Actions,
    now: SystemTime,
    status: u16,
    title: &str,
    inline: Inline,
) -> Response {
    // Live before any Child: the app seeds its Child's version from the Live block, so a Child
    // read first could be older than the version the app then trusts it to match.
    let live = api::live(state_root, actions, now).body;
    let blocks = match inline {
        Inline::Events => vec![("events", api::events_with_etag(state_root, query))],
        Inline::Projects => vec![("projects", Some(api::projects_with_etag(state_root)))],
        Inline::History => vec![
            ("history", api::history_with_etag(state_root, query)),
            ("child", open_child(state_root, query, now)),
        ],
        Inline::Nothing => Vec::new(),
    };
    page_shell(live, blocks, query, actions, status, title)
}

/// The document around the Live body and the blocks that carry their lists.
fn page_shell(
    live: Vec<u8>,
    blocks: Vec<Block>,
    query: &Query,
    actions: &Actions,
    status: u16,
    title: &str,
) -> Response {
    let live = inert_json(live);
    let list: String = blocks
        .into_iter()
        .filter_map(|(id, listed)| {
            let (etag, body) = listed?;
            Some(format!(
                "<script type=\"application/json\" id=\"{id}\" data-etag=\"{}\">{}</script>\n",
                escape(&etag),
                inert_json(body)
            ))
        })
        .collect();
    // Only the configured default is drawn here: the first-frame script puts the reader's own
    // Look and theme on the root element, from their storage and the link's `look`.
    let configured = Query::parse("").with_default_look(query.default_look());
    let scheme = color_scheme(configured.default_look());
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
            "<!doctype html>\n<html lang=\"en\"{} data-default-look=\"{default_look}\" data-build=\"{}\">\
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, UNIX_EPOCH};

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
                source: None,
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
            source: None,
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
                None,
                &Actions::off(),
                now,
            );
            String::from_utf8_lossy(&page.body).into_owned()
        };
        let child_path = format!("/child/{running_id}");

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
        let ledger = serve("/");
        let events = serve("/events");
        let child = serve(&child_path);
        for page in [&ledger, &events, &child] {
            assert!(
                page.contains(&format!(
                    "id=\"live\">{}</script>",
                    live.replace('<', "\\u003c")
                )),
                "{page}"
            );
        }

        // Its log is gone but only six minutes old, so a day's removal has not come for it yet.
        assert!(child.contains("\"state\":\"missing\""), "{child}");
    }
}
