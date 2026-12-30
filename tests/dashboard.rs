//! The Dashboard as an outside reader sees it: a spawned program, its stdout and stderr, and
//! the HTTP it speaks. The crate is reached only to seed what the Dashboard reads: events are
//! built as `katabatic::events::Event` and written by its `Writer`, and the status file by
//! `katabatic::status::write`.

use std::collections::BTreeMap;
use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStderr, ChildStdout, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use katabatic::events::{BlockedIssue, Event, HeldCause, Writer, parse_rfc3339};
use katabatic::status::{
    self, Applied, AwakeSpan, BackingOffStatus, ChildStatus, DemandReading, Katabatic, LastSweep,
    LeftoverState, LeftoverStatus, LogRemoval, PauseStatus, Pool, ProjectStatus, Slot, SlotState,
    Status, TrackerStatus, WaitingStatus,
};

#[path = "support/golden.rs"]
mod golden;

#[path = "support/events_history.rs"]
mod events_history;

static COUNTER: AtomicU64 = AtomicU64::new(0);

fn scratch(label: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!(
        "katabatic-dashboard-{label}-{}-{}-{nanos}",
        std::process::id(),
        COUNTER.fetch_add(1, Ordering::Relaxed)
    ));
    fs::create_dir_all(&dir).unwrap();
    dir
}

/// Writes `events` into `root`'s Events database with the real writer, each as of its time and in
/// the order given.
fn seed_events_at<'a>(root: &Path, events: impl IntoIterator<Item = (SystemTime, &'a Event)>) {
    let mut writer = Writer::new(root, Vec::new()).unwrap();
    for (at, event) in events {
        writer.write(at, event).unwrap();
    }
}

/// `seed_events_at` with each event's time given as RFC 3339 text.
fn seed_events<T: AsRef<str>>(root: &Path, events: &[(T, Event)]) {
    seed_events_at(
        root,
        events
            .iter()
            .map(|(at, event)| (parse_rfc3339(at.as_ref()).unwrap(), event)),
    );
}

/// What `plant_events_file` records as an event: an Events file is no longer written or read, so
/// it must never reach a page.
const BOGUS_EVENT: &str = "bogus-events-file-event";

/// Plants an Events file, with a line the database does not hold, at the path the retired Writer
/// used, and returns the path.
fn plant_events_file(root: &Path) -> PathBuf {
    let dir = root.join("events");
    fs::create_dir_all(&dir).unwrap();
    let day = dir.join("2026-01-02.jsonl");
    let line = format!(
        "{{\"schema\":1,\"at\":\"2026-01-02T03:00:30Z\",\"event\":\"{BOGUS_EVENT}\",\
         \"project\":\"bogus-project\"}}\n"
    );
    fs::write(&day, line).unwrap();
    day
}

/// A Child's identity as the writer keys it, derived from its number: Children of one test that
/// share a number are told apart with `with_child_id`.
fn child_id_of(child: u64) -> String {
    format!("01945f2c-0000-7000-8000-{child:012x}")
}

/// `event`, one of a Child's, as that of the Child `id`.
fn with_child_id(mut event: Event, id: &str) -> Event {
    let (Event::ChildStarted { child_id, .. }
    | Event::ChildEnded { child_id, .. }
    | Event::ChildNotStarted { child_id, .. }
    | Event::BoxStarted { child_id, .. }
    | Event::LeftoverChildEnded { child_id, .. }
    | Event::LeftoverChildGone { child_id, .. }) = &mut event
    else {
        unreachable!("not an event of a Child")
    };
    *child_id = Some(id.into());
    event
}

/// A `child-started` event; the build identity is fixed because no test here reads it.
fn child_started(project: &str, slot: u32, child: u64, kind: &str) -> Event {
    Event::ChildStarted {
        project: project.into(),
        slot,
        child,
        child_id: Some(child_id_of(child)),
        kind: kind.into(),
        child_log: format!("/var/lib/katabatic/projects/{project}/logs/child-{child}.log"),
        pin: "0123456789abcdef".into(),
        spindrift_version: "1.0.0".into(),
        configuration_revision: None,
        model_account: None,
    }
}

/// `event`, a `child-started`, naming `child_log` as its Child log.
fn with_child_log(mut event: Event, child_log: &str) -> Event {
    let Event::ChildStarted { child_log: log, .. } = &mut event else {
        unreachable!("not a ChildStarted event")
    };
    *log = child_log.into();
    event
}

/// A `child-started` event for `child_log`, as slot 1's `work` Child.
fn child_started_with_log(project: &str, child: u64, child_log: &str) -> Event {
    with_child_log(child_started(project, 1, child, "work"), child_log)
}

/// A `child-ended` event of slot 1 that exited cleanly; `issue`, `note`, `why` and `pr_url` are
/// left out for a test to fill in.
fn child_ended_event(
    project: &str,
    child: u64,
    child_log: &str,
    outcome: Option<&str>,
    pass_logs: &[&str],
) -> Event {
    Event::ChildEnded {
        project: project.into(),
        slot: 1,
        child,
        child_id: Some(child_id_of(child)),
        issue: None,
        exit: "exited".into(),
        code: Some(0),
        signal: None,
        reason: None,
        time_limit_seconds: None,
        outcome: outcome.map(Into::into),
        recover: None,
        note: None,
        why: None,
        settle_reason: None,
        pr_url: None,
        child_log: child_log.into(),
        pass_logs: pass_logs.iter().map(|log| (*log).into()).collect(),
        stopped_on_request: false,
    }
}

/// A `box-started` event of slot 1 naming `pass_log`.
fn box_started_event(project: &str, child: u64, pass_log: &str) -> Event {
    Event::BoxStarted {
        project: project.into(),
        slot: 1,
        child,
        child_id: Some(child_id_of(child)),
        issue: "9".into(),
        phase: None,
        pass_log: Some(pass_log.into()),
    }
}

fn child_not_started_event(project: &str, child: u64) -> Event {
    Event::ChildNotStarted {
        project: project.into(),
        slot: 1,
        child,
        child_id: Some(child_id_of(child)),
        kind: "work".into(),
        why: "held".into(),
        error: None,
    }
}

struct Dashboard {
    child: Child,
    stdout: BufReader<ChildStdout>,
    stderr: Option<ChildStderr>,
    serving: String,
    /// Katabatic's lock, for a test that wants Katabatic seen running.
    _lock: Option<katabatic::lock::Lock>,
}

impl Dashboard {
    fn start(state_root: &PathBuf, listen: &[&str]) -> Dashboard {
        let mut child = Command::new(env!("CARGO_BIN_EXE_katabatic-dashboard"))
            .arg("--state-root")
            .arg(state_root)
            .args(listen)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let mut stdout = BufReader::new(child.stdout.take().unwrap());
        let stderr = child.stderr.take();
        let mut line = String::new();
        stdout.read_line(&mut line).unwrap();
        let serving = line
            .trim_end()
            .strip_prefix("katabatic-dashboard: serving ")
            .unwrap_or_else(|| panic!("no serving line, got {line:?}"))
            .to_string();
        Dashboard {
            child,
            stdout,
            stderr,
            serving,
            _lock: None,
        }
    }

    fn request(&self, raw: &str) -> String {
        let mut stream = TcpStream::connect(&self.serving).unwrap();
        stream.write_all(raw.as_bytes()).unwrap();
        let mut response = String::new();
        stream.read_to_string(&mut response).unwrap();
        response
    }

    fn get(&self, path: &str) -> String {
        self.request(&format!(
            "GET {path} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n"
        ))
    }
}

impl Drop for Dashboard {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        let _ = &self.stdout;
        let _ = &self.stderr;
    }
}

#[test]
fn root_answers_with_html_over_loopback() {
    let root = scratch("root");
    let dashboard = Dashboard::start(&root, &["--listen", "127.0.0.1:0"]);
    let response = dashboard.get("/");
    assert!(response.starts_with("HTTP/1.1 200"), "{response}");
    assert!(response.contains("text/html"), "{response}");
    assert!(
        response.contains("X-Content-Type-Options: nosniff\r\n"),
        "{response}"
    );
    assert!(response.contains("<title>Katabatic"), "{response}");
}

/// Every `<script ...>` start tag in `page`, whole.
fn script_tags(page: &str) -> Vec<&str> {
    page.match_indices("<script")
        .map(|(at, _)| &page[at..at + page[at..].find('>').unwrap() + 1])
        .collect()
}

/// The value of `name` in the first tag of `page` that starts with `tag_start`.
fn attribute<'a>(page: &'a str, tag_start: &str, name: &str) -> Option<&'a str> {
    let at = page.find(tag_start)?;
    let tag = &page[at..at + page[at..].find('>')?];
    let from = tag.find(&format!(" {name}=\""))? + name.len() + 3;
    Some(&tag[from..from + tag[from..].find('"')?])
}

#[test]
fn events_answers_the_apps_page_with_a_strict_policy_linking_its_files_and_no_inline_script() {
    let root = scratch("app-events");
    let dashboard = Dashboard::start(&root, &["--listen", "127.0.0.1:0"]);
    let response = dashboard.get("/events");
    assert!(response.starts_with("HTTP/1.1 200"), "{response}");
    assert!(
        response.contains("Content-Type: text/html; charset=utf-8\r\n"),
        "{response}"
    );
    assert!(
        response.contains(concat!(
            "Content-Security-Policy: default-src 'none'; script-src 'self'; style-src 'self'; ",
            "connect-src 'self'; img-src 'self'; base-uri 'none'; form-action 'self'; ",
            "frame-ancestors 'none'\r\n"
        )),
        "{response}"
    );
    let page = body_of(&response);
    assert!(!page.contains("<style"), "{page}");
    assert!(!page.contains(" style="), "{page}");
    let scripts = script_tags(page);
    assert_eq!(scripts.len(), 3, "{page}");
    // Blocking and classic, so the reader's Look is on the page before it first draws.
    assert!(
        scripts[0].starts_with("<script src=\"/assets/first-frame-") && scripts[0].ends_with("\">"),
        "{page}"
    );
    assert!(
        scripts[1].starts_with("<script type=\"module\" src=\"/assets/app-"),
        "{page}"
    );
    assert_eq!(
        scripts[2], "<script type=\"application/json\" id=\"live\">",
        "{page}"
    );
    for (tag, name) in [("<script", "src"), ("<link", "href")] {
        let path = attribute(page, tag, name).unwrap_or_else(|| panic!("no {tag}: {page}"));
        let asset = dashboard.get(path);
        assert!(asset.starts_with("HTTP/1.1 200"), "{path}: {asset}");
    }
    for tag in &scripts[..2] {
        let path = attribute(tag, "<script", "src").unwrap();
        let asset = dashboard.get(path);
        assert!(asset.starts_with("HTTP/1.1 200"), "{path}: {asset}");
        assert!(
            asset.contains("Content-Type: text/javascript; charset=utf-8\r\n"),
            "{path}: {asset}"
        );
    }
    let first_frame = attribute(page, "<script", "src").unwrap();
    assert!(
        page.find(first_frame).unwrap() < page.find("<link rel=\"stylesheet\"").unwrap(),
        "{page}"
    );
    assert!(
        page.find("<meta name=\"color-scheme\"").unwrap() < page.find(first_frame).unwrap(),
        "the script edits the meta element, so it comes after it: {page}"
    );
}

/// The text of the app page's inert Live block, as the page has it.
fn live_block(page: &str) -> &str {
    let open = "<script type=\"application/json\" id=\"live\">";
    let from = page.find(open).unwrap() + open.len();
    &page[from..from + page[from..].find("</script>").unwrap()]
}

#[test]
fn the_apps_page_inlines_exactly_what_the_live_resource_answers() {
    let root = scratch("app-live");
    status::write(&root, fixed_status_time(), &a_status_with_a_project()).unwrap();
    seed_events(
        &root,
        &[(
            "2026-01-02T05:00:00Z",
            Event::Resumed {
                project: "demo".into(),
            },
        )],
    );
    let dashboard = Dashboard::start(&root, &["--listen", "127.0.0.1:0"]);
    // The age and the usage's half hours come from the clock, which a spawned Dashboard does not
    // let a test fix; a pair of resource reads that agree brackets a page read in the same second.
    for _ in 0..50 {
        let before = body_of(&dashboard.get("/api/v0/live")).to_string();
        let page = dashboard.get("/events");
        let after = body_of(&dashboard.get("/api/v0/live")).to_string();
        if before != after {
            continue;
        }
        let inlined = live_block(body_of(&page));
        // No escape outside what the page must make, so the bytes are the resource's own.
        assert_eq!(inlined, before);
        return;
    }
    panic!("the clock moved on every attempt");
}

#[test]
fn a_script_end_inside_the_live_view_cannot_end_the_inert_block() {
    let root = scratch("app-live-escape");
    let hostile = "x</script><script>alert(1)</script>\u{2028}\u{2029}<!--";
    status::write(
        &root,
        fixed_status_time(),
        &status_of_projects(vec![project_status(hostile)]),
    )
    .unwrap();
    let dashboard = Dashboard::start(&root, &["--listen", "127.0.0.1:0"]);
    let response = dashboard.get("/events");
    let page = body_of(&response);
    assert_eq!(script_tags(page).len(), 3, "{page}");
    let block = live_block(page);
    assert!(!block.contains('<'), "{block}");
    assert!(!block.contains('\u{2028}') && !block.contains('\u{2029}'));
    let live: serde_json::Value = serde_json::from_str(block).unwrap();
    assert_eq!(live["projects"][0]["name"], hostile, "{block}");
}

#[test]
fn the_apps_page_names_the_build_the_api_names() {
    let root = scratch("app-build");
    let dashboard = Dashboard::start(&root, &["--listen", "127.0.0.1:0"]);
    let api = dashboard.get("/api/v0/live");
    let build = header_of(&api, "X-Katabatic-Build").unwrap();
    let response = dashboard.get("/events");
    let page = body_of(&response);
    assert_eq!(
        attribute(page, "<html", "data-build"),
        Some(build),
        "{page}"
    );
}

/// The inert Events block of the app's page: its opening tag and its text, as the page has them.
fn events_block(page: &str) -> Option<(&str, &str)> {
    let open = "<script type=\"application/json\" id=\"events\"";
    let at = page.find(open)?;
    let tag_end = at + page[at..].find('>')? + 1;
    let end = tag_end + page[tag_end..].find("</script>")?;
    Some((&page[at..tag_end], &page[tag_end..end]))
}

#[test]
fn the_apps_page_inlines_the_events_list_its_query_asks_for_with_its_version() {
    let root = scratch("app-events-list");
    seed_events(
        &root,
        &[
            ("2026-01-02T05:00:00Z", child_started("demo", 0, 1, "build")),
            ("2026-01-02T05:01:00Z", child_started("demo", 1, 2, "build")),
            (
                "2026-01-02T05:02:00Z",
                child_started("other", 2, 3, "build"),
            ),
        ],
    );
    let dashboard = Dashboard::start(&root, &["--listen", "127.0.0.1:0"]);
    let own = "project=demo&routine=1&size=1";
    let api = dashboard.get(&format!("/api/v0/events?{own}"));
    let etag = header_of(&api, "ETag").unwrap();
    // The look and theme are the page's, not the list's: they leave its answer as it is.
    let response = dashboard.get(&format!("/events?{own}&look=gruvbox&theme=dark"));
    let page = body_of(&response);
    let (tag, text) = events_block(page).unwrap_or_else(|| panic!("no events block: {page}"));
    assert_eq!(
        tag,
        format!(
            "<script type=\"application/json\" id=\"events\" data-etag=\"{}\">",
            etag.replace('"', "&quot;")
        ),
    );
    assert!(!text.contains('<'), "{text}");
    assert_eq!(text, body_of(&api));
    let list: serde_json::Value = serde_json::from_str(text).unwrap();
    assert_eq!(list["size"], 1, "{text}");
    assert_eq!(list["filter"]["project"], "demo", "{text}");
}

/// The inert Projects block of the app's page, as `events_block` finds the Events block.
fn projects_block(page: &str) -> Option<(&str, &str)> {
    let open = "<script type=\"application/json\" id=\"projects\"";
    let at = page.find(open)?;
    let tag_end = at + page[at..].find('>')? + 1;
    let end = tag_end + page[tag_end..].find("</script>")?;
    Some((&page[at..tag_end], &page[tag_end..end]))
}

#[test]
fn with_actions_off_projects_answers_the_apps_page_with_the_projects_resource_inlined() {
    let root = scratch("app-projects-page");
    status::write(&root, fixed_status_time(), &a_status_with_a_project()).unwrap();
    let dashboard = Dashboard::start(&root, &["--listen", "127.0.0.1:0"]);
    let api = dashboard.get("/api/v0/projects");
    let etag = header_of(&api, "ETag").unwrap();
    // The look and theme are the page's, not the resource's.
    let response = dashboard.get("/projects?look=gruvbox&theme=dark");
    assert!(response.starts_with("HTTP/1.1 200"), "{response}");
    assert!(response.contains("Content-Security-Policy"), "{response}");
    let page = body_of(&response);
    assert!(page.contains("<title>Projects</title>"), "{page}");
    assert!(page.contains("<div id=\"app\"></div>"), "{page}");
    assert!(!page.contains("<main"), "{page}");
    assert!(page.contains("id=\"live\""), "{page}");
    let (tag, text) = projects_block(page).unwrap_or_else(|| panic!("no projects block: {page}"));
    assert_eq!(
        tag,
        format!(
            "<script type=\"application/json\" id=\"projects\" data-etag=\"{}\">",
            etag.replace('"', "&quot;")
        ),
    );
    assert!(!text.contains('<'), "{text}");
    assert_eq!(text, body_of(&api));
}

/// The inert Child block of the app's page, as `projects_block` finds the Projects block.
fn child_block(page: &str) -> Option<(&str, &str)> {
    let open = "<script type=\"application/json\" id=\"child\"";
    let at = page.find(open)?;
    let tag_end = at + page[at..].find('>')? + 1;
    let end = tag_end + page[tag_end..].find("</script>")?;
    Some((&page[at..tag_end], &page[tag_end..end]))
}

#[test]
fn a_childs_address_answers_the_apps_page_with_the_child_resource_inlined() {
    let root = scratch("app-child-page");
    events_history::write_fixture_history(&root);
    let dashboard = Dashboard::start(&root, &["--listen", "127.0.0.1:0"]);
    let id = "01945f2c-0000-7000-8000-000000000007";
    let api = dashboard.get(&format!("/api/v0/children/{id}"));
    let etag = header_of(&api, "ETag").unwrap();
    let response = dashboard.get(&format!("/child/{id}?look=gruvbox&theme=dark&tab=1"));
    assert!(response.starts_with("HTTP/1.1 200"), "{response}");
    assert!(response.contains("Content-Security-Policy"), "{response}");
    let page = body_of(&response);
    assert!(page.contains("<title>Child</title>"), "{page}");
    assert!(page.contains("<div id=\"app\"></div>"), "{page}");
    assert!(!page.contains("<main"), "{page}");
    assert!(page.contains("id=\"live\""), "{page}");
    let (tag, text) = child_block(page).unwrap_or_else(|| panic!("no child block: {page}"));
    assert_eq!(
        tag,
        format!(
            "<script type=\"application/json\" id=\"child\" data-etag=\"{}\">",
            etag.replace('"', "&quot;")
        ),
    );
    assert!(!text.contains('<'), "{text}");
    assert_eq!(text, body_of(&api));
}

/// The inert History block of the app's page, as `child_block` finds the Child block.
fn history_block(page: &str) -> Option<(&str, &str)> {
    let open = "<script type=\"application/json\" id=\"history\"";
    let at = page.find(open)?;
    let tag_end = at + page[at..].find('>')? + 1;
    let end = tag_end + page[tag_end..].find("</script>")?;
    Some((&page[at..tag_end], &page[tag_end..end]))
}

#[test]
fn with_actions_off_the_root_answers_the_apps_page_with_live_and_history_inlined() {
    let root = scratch("app-ledger-page");
    events_history::write_fixture_history(&root);
    let dashboard = Dashboard::start(&root, &["--listen", "127.0.0.1:0"]);
    let own = "project=demo&size=2";
    let api = dashboard.get(&format!("/api/v0/history?{own}"));
    let etag = header_of(&api, "ETag").unwrap();
    // The look and theme are the page's, not the History's.
    let response = dashboard.get(&format!("/?{own}&look=gruvbox&theme=dark"));
    assert!(response.starts_with("HTTP/1.1 200"), "{response}");
    assert!(response.contains("Content-Security-Policy"), "{response}");
    let page = body_of(&response);
    assert!(page.contains("<div id=\"app\"></div>"), "{page}");
    assert!(!page.contains("<main"), "{page}");
    assert!(page.contains("id=\"live\""), "{page}");
    let (tag, text) = history_block(page).unwrap_or_else(|| panic!("no history block: {page}"));
    assert_eq!(
        tag,
        format!(
            "<script type=\"application/json\" id=\"history\" data-etag=\"{}\">",
            etag.replace('"', "&quot;")
        ),
    );
    assert!(!text.contains('<'), "{text}");
    assert_eq!(text, body_of(&api));
}

#[test]
fn an_unknown_childs_address_answers_the_apps_no_such_page() {
    let root = scratch("app-child-unknown");
    events_history::write_fixture_history(&root);
    let dashboard = Dashboard::start(&root, &["--listen", "127.0.0.1:0"]);
    for id in [
        // No Child has it.
        "01945f2c-0000-7000-8000-000000000099",
        // Its row is `not-started`: that Child never started.
        "01945f2c-0000-7000-8000-000000000008",
    ] {
        let response = dashboard.get(&format!("/child/{id}"));
        assert!(response.starts_with("HTTP/1.1 404"), "{id}: {response}");
        let page = body_of(&response);
        assert!(page.contains("<title>Not found</title>"), "{id}: {page}");
        assert!(page.contains("<div id=\"app\"></div>"), "{id}: {page}");
        assert!(!page.contains("<main"), "{id}: {page}");
        assert!(child_block(page).is_none(), "{id}: {page}");
    }
}

#[test]
fn with_actions_on_projects_answers_the_apps_page_with_the_token() {
    let root = scratch("app-projects-actions-on");
    let dashboard = dashboard_with_projects_at(
        &root,
        "app-projects-actions-on",
        project_actions_projects(),
        true,
    );
    let response = dashboard.get("/projects");
    assert!(response.starts_with("HTTP/1.1 200"), "{response}");
    assert!(response.contains("Content-Security-Policy"), "{response}");
    assert!(response.contains("id=\"live\""), "{response}");
    assert!(response.contains("id=\"projects\""), "{response}");
    assert!(response.contains("name=\"katabatic-token\""), "{response}");
    assert!(!response.contains("<form method=\"post\""), "{response}");
}

#[test]
fn only_the_projects_page_inlines_the_projects_resource() {
    let root = scratch("app-projects-block-elsewhere");
    status::write(&root, fixed_status_time(), &a_status_with_a_project()).unwrap();
    seed_events(
        &root,
        &[("2026-01-02T05:00:00Z", child_started("demo", 0, 1, "build"))],
    );
    let dashboard = Dashboard::start(&root, &["--listen", "127.0.0.1:0"]);
    for path in ["/events", "/nowhere"] {
        let response = dashboard.get(path);
        assert!(!response.contains("id=\"projects\""), "{path}: {response}");
    }
    let response = dashboard.get("/projects");
    assert!(!response.contains("id=\"events\""), "{response}");
}

#[test]
fn the_apps_page_leaves_the_events_list_out_when_the_list_is_unavailable() {
    let root = scratch("app-events-list-unavailable");
    let dashboard = Dashboard::start(&root, &["--listen", "127.0.0.1:0"]);
    let api = dashboard.get("/api/v0/events");
    assert!(api.starts_with("HTTP/1.1 503"), "{api}");
    let response = dashboard.get("/events");
    let page = body_of(&response);
    assert!(!page.contains("id=\"events\""), "{page}");
    assert!(page.contains("id=\"live\""), "{page}");
}

#[test]
fn the_apps_page_carries_only_the_configured_look_on_its_root_element_whatever_the_query_says() {
    let root = scratch("app-root");
    let dashboard = Dashboard::start(&root, &["--listen", "127.0.0.1:0"]);
    let root_element = |target: &str| {
        let response = dashboard.get(target);
        let page = body_of(&response);
        let from = page.find("<html").unwrap();
        page[from..from + page[from..].find('>').unwrap() + 1].to_string()
    };
    let plain = root_element("/events");
    let build = header_of(&dashboard.get("/api/v0/live"), "X-Katabatic-Build")
        .unwrap()
        .to_string();
    assert_eq!(
        plain,
        format!("<html lang=\"en\" data-default-look=\"ledger\" data-build=\"{build}\">"),
    );
    // The reader's Look and theme are the browser's to apply, from storage and the link.
    assert_eq!(root_element("/events?look=gruvbox&theme=dark"), plain);
    let response = dashboard.get("/events?theme=light");
    assert!(
        body_of(&response).contains("<meta name=\"color-scheme\" content=\"light dark\">"),
        "{response}"
    );
    assert!(
        body_of(&dashboard.get("/events"))
            .contains("<meta name=\"color-scheme\" content=\"light dark\">")
    );

    let description = description_with_look("app-root-look", Some("dracula"));
    let described = Dashboard::start(
        &scratch("app-root-described"),
        &[
            "--listen",
            "127.0.0.1:0",
            "--description",
            description.to_str().unwrap(),
        ],
    );
    for target in ["/events", "/events?look=gruvbox&theme=light"] {
        let response = described.get(target);
        let page = body_of(&response);
        assert!(
            page.contains(
                "<html lang=\"en\" data-look=\"dracula\" data-default-look=\"dracula\" data-build=\""
            ),
            "{target}: {page}"
        );
    }
}

#[test]
fn with_actions_on_the_root_answers_the_apps_page_with_the_token() {
    let root = scratch("app-root-actions-on");
    let dashboard = dashboard_with_actions_at(&root);
    let response = dashboard.get("/");
    assert!(response.starts_with("HTTP/1.1 200"), "{response}");
    assert!(response.contains("Content-Security-Policy"), "{response}");
    assert!(response.contains("id=\"live\""), "{response}");
    assert!(response.contains("name=\"katabatic-token\""), "{response}");
    assert!(response.contains("<div id=\"app\"></div>"), "{response}");
    assert!(!response.contains("<main"), "{response}");
}

#[test]
fn the_app_page_carries_its_script_and_a_refused_post_does_not() {
    let root = scratch("ledger-script");
    let dashboard = dashboard_with_actions_at(&root);
    let response = dashboard.get("/");
    assert!(response.starts_with("HTTP/1.1 200"), "{response}");
    assert!(
        response.contains("<script type=\"module\" src=\"/assets/app-"),
        "{response}"
    );
    let refused =
        dashboard.request("POST /projects HTTP/1.1\r\nHost: x\r\nContent-Length: 0\r\n\r\n");
    assert!(refused.starts_with("HTTP/1.1 405"), "{refused}");
    assert!(!refused.contains("<script"), "{refused}");
}

#[test]
fn without_a_listen_address_it_binds_loopback_8098() {
    let root = scratch("default");
    let mut child = Command::new(env!("CARGO_BIN_EXE_katabatic-dashboard"))
        .arg("--state-root")
        .arg(&root)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut line = String::new();
    BufReader::new(child.stdout.take().unwrap())
        .read_line(&mut line)
        .unwrap();
    let _ = child.kill();
    let _ = child.wait();
    // 8098 may already be held by a running Dashboard or a parallel run; a refusal naming the
    // address still shows which one was chosen.
    if line.is_empty() {
        let mut stderr = String::new();
        child
            .stderr
            .take()
            .unwrap()
            .read_to_string(&mut stderr)
            .unwrap();
        assert!(
            stderr.contains("cannot listen on 127.0.0.1:8098"),
            "{stderr:?}"
        );
    } else {
        assert_eq!(line, "katabatic-dashboard: serving 127.0.0.1:8098\n");
    }
}

fn stderr_of(dashboard: &mut Dashboard) -> String {
    // The warning precedes the serving line, so it is in the pipe once start returns; killing
    // the child lets the read reach end of file.
    let _ = dashboard.child.kill();
    let _ = dashboard.child.wait();
    let mut text = String::new();
    dashboard
        .stderr
        .take()
        .unwrap()
        .read_to_string(&mut text)
        .unwrap();
    text
}

#[test]
fn a_non_loopback_address_warns_that_logs_are_unauthenticated() {
    let root = scratch("warn");
    let mut dashboard = Dashboard::start(&root, &["--listen", "0.0.0.0:0"]);
    let stderr = stderr_of(&mut dashboard);
    assert!(stderr.contains("unauthenticated"), "{stderr:?}");
    assert!(stderr.contains("every Project's logs"), "{stderr:?}");
}

#[test]
fn a_non_loopback_ipv6_address_warns() {
    let root = scratch("warn6");
    let mut dashboard = Dashboard::start(&root, &["--listen", "[::]:0"]);
    let stderr = stderr_of(&mut dashboard);
    assert!(stderr.contains("unauthenticated"), "{stderr:?}");
}

#[test]
fn a_loopback_address_does_not_warn() {
    for listen in ["127.0.0.1:0", "[::1]:0"] {
        let root = scratch("quiet");
        let mut dashboard = Dashboard::start(&root, &["--listen", listen]);
        let stderr = stderr_of(&mut dashboard);
        assert_eq!(stderr, "", "{listen}");
    }
}

#[test]
fn a_malformed_listen_address_is_refused_naming_the_setting() {
    let root = scratch("malformed");
    let output = Command::new(env!("CARGO_BIN_EXE_katabatic-dashboard"))
        .arg("--state-root")
        .arg(&root)
        .args(["--listen", "nonsense"])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(1));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("dashboard.listenAddress"), "{stderr}");
    assert!(stderr.contains("nonsense"), "{stderr}");
    assert!(output.stdout.is_empty());
}

#[test]
fn missing_or_unknown_arguments_print_usage_and_exit_2() {
    for args in [
        vec![],
        vec!["--listen", "127.0.0.1:0"],
        vec!["--state-root"],
        vec!["--state-root", "/nonexistent", "--bogus"],
    ] {
        let output = Command::new(env!("CARGO_BIN_EXE_katabatic-dashboard"))
            .args(&args)
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(2), "{args:?}");
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(stderr.contains("usage: katabatic-dashboard"), "{stderr}");
        assert!(output.stdout.is_empty(), "{args:?}");
    }
}

#[test]
fn unknown_methods_and_paths_are_refused() {
    let root = scratch("refused");
    let dashboard = Dashboard::start(&root, &["--listen", "127.0.0.1:0"]);
    let post = dashboard.request("POST / HTTP/1.1\r\nHost: x\r\nContent-Length: 0\r\n\r\n");
    assert!(post.starts_with("HTTP/1.1 405"), "{post}");
    let unknown = dashboard.get("/nowhere");
    assert!(unknown.starts_with("HTTP/1.1 404"), "{unknown}");
    let old_asset = dashboard.get("/assets/app-0000000000000000.js");
    assert!(old_asset.starts_with("HTTP/1.1 404"), "{old_asset}");
}

#[test]
fn head_answers_with_headers_and_no_body() {
    let root = scratch("head");
    let dashboard = Dashboard::start(&root, &["--listen", "127.0.0.1:0"]);
    let response = dashboard.request("HEAD / HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n");
    assert!(response.starts_with("HTTP/1.1 200"), "{response}");
    assert!(response.ends_with("\r\n\r\n"), "{response}");
}

#[test]
fn a_head_ending_in_bare_line_feeds_is_served() {
    let root = scratch("bare-lf");
    let dashboard = Dashboard::start(&root, &["--listen", "127.0.0.1:0"]);
    let response = dashboard.request("GET / HTTP/1.1\nHost: x\nConnection: close\n\n");
    assert!(response.starts_with("HTTP/1.1 200"), "{response}");
}

#[test]
fn a_client_trickling_its_head_is_disconnected_without_an_answer() {
    let root = scratch("trickle");
    let dashboard = Dashboard::start(&root, &["--listen", "127.0.0.1:0"]);
    let mut stream = TcpStream::connect(&dashboard.serving).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_millis(1000)))
        .unwrap();
    stream.write_all(b"GET / HTTP/1.1\r\n").unwrap();
    let started = Instant::now();
    let mut received = Vec::new();
    let mut buf = [0u8; 256];
    while started.elapsed() < Duration::from_secs(9) {
        // A write after the peer closed may fail; the read below tells what happened.
        let _ = stream.write_all(b"X");
        match stream.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => received.extend_from_slice(&buf[..n]),
            Err(error) if error.kind() == std::io::ErrorKind::ConnectionReset => break,
            Err(_) => {}
        }
    }
    assert!(
        started.elapsed() < Duration::from_secs(8),
        "still connected after {:?}",
        started.elapsed()
    );
    assert!(received.is_empty(), "{received:?}");
}

#[test]
fn a_client_trickling_a_refused_posts_body_is_disconnected_soon() {
    let root = scratch("trickle-post");
    let dashboard = Dashboard::start(&root, &["--listen", "127.0.0.1:0"]);
    let mut stream = TcpStream::connect(&dashboard.serving).unwrap();
    stream
        .write_all(b"POST / HTTP/1.1\r\nHost: x\r\nContent-Length: 100\r\n\r\n")
        .unwrap();
    // The server half-closes after answering, so this read ends at EOF.
    let mut answer = Vec::new();
    stream.read_to_end(&mut answer).unwrap();
    assert!(answer.starts_with(b"HTTP/1.1 "), "{answer:?}");
    let started = Instant::now();
    while started.elapsed() < Duration::from_secs(5) {
        if stream.write_all(b"X").is_err() {
            break;
        }
        std::thread::sleep(Duration::from_millis(40));
    }
    assert!(
        started.elapsed() < Duration::from_secs(2),
        "still connected after {:?}",
        started.elapsed()
    );
}

/// One response read off a connection that stays open: the head and `Content-Length` bytes of
/// body (none for `bodiless`, a HEAD answer). Reading to EOF would hang on a kept connection.
fn read_response(stream: &mut TcpStream, bodiless: bool) -> String {
    stream
        .set_read_timeout(Some(Duration::from_secs(3)))
        .unwrap();
    let mut response = Vec::new();
    let mut byte = [0u8; 1];
    while !response.ends_with(b"\r\n\r\n") {
        stream.read_exact(&mut byte).expect("the head arrived");
        response.push(byte[0]);
    }
    let head = String::from_utf8_lossy(&response).into_owned();
    let length = head
        .lines()
        .find_map(|line| line.strip_prefix("Content-Length: "))
        .map_or(0, |value| value.parse::<usize>().unwrap());
    if !bodiless {
        let mut body = vec![0u8; length];
        stream.read_exact(&mut body).expect("the body arrived");
        response.extend_from_slice(&body);
    }
    String::from_utf8_lossy(&response).into_owned()
}

#[test]
fn two_requests_one_after_the_other_on_one_connection_are_both_answered() {
    let root = scratch("keep-alive-two");
    let dashboard = Dashboard::start(&root, &["--listen", "127.0.0.1:0"]);
    let mut stream = TcpStream::connect(&dashboard.serving).unwrap();
    for (path, status) in [("/", "HTTP/1.1 200"), ("/nowhere", "HTTP/1.1 404")] {
        stream
            .write_all(format!("GET {path} HTTP/1.1\r\nHost: x\r\n\r\n").as_bytes())
            .unwrap();
        let response = read_response(&mut stream, false);
        assert!(response.starts_with(status), "{path}: {response}");
    }
}

#[test]
fn a_kept_connections_answer_does_not_say_close() {
    let root = scratch("keep-alive-header");
    let dashboard = Dashboard::start(&root, &["--listen", "127.0.0.1:0"]);
    let mut stream = TcpStream::connect(&dashboard.serving).unwrap();
    stream
        .write_all(b"GET / HTTP/1.1\r\nHost: x\r\n\r\n")
        .unwrap();
    let response = read_response(&mut stream, false);
    assert!(!response.contains("Connection: close"), "{response}");
}

#[test]
fn a_request_asking_to_close_is_closed_after_its_answer() {
    let root = scratch("keep-alive-close");
    let dashboard = Dashboard::start(&root, &["--listen", "127.0.0.1:0"]);
    for connection in ["close", "Close", "keep-alive, Close", "TE,\tclose"] {
        let mut stream = TcpStream::connect(&dashboard.serving).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(3)))
            .unwrap();
        stream
            .write_all(
                format!("GET / HTTP/1.1\r\nHost: x\r\nConnection: {connection}\r\n\r\n").as_bytes(),
            )
            .unwrap();
        let mut response = String::new();
        stream
            .read_to_string(&mut response)
            .unwrap_or_else(|error| panic!("{connection}: not closed: {error}"));
        assert!(response.starts_with("HTTP/1.1 200"), "{response}");
        assert!(response.contains("Connection: close"), "{response}");
    }
}

#[test]
fn an_http_1_0_request_without_keep_alive_is_closed_after_its_answer() {
    let root = scratch("keep-alive-http10");
    let dashboard = Dashboard::start(&root, &["--listen", "127.0.0.1:0"]);
    let mut stream = TcpStream::connect(&dashboard.serving).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(3)))
        .unwrap();
    stream.write_all(b"GET / HTTP/1.0\r\n\r\n").unwrap();
    let mut response = String::new();
    stream
        .read_to_string(&mut response)
        .unwrap_or_else(|error| panic!("not closed: {error}"));
    assert!(response.starts_with("HTTP/1.1 200"), "{response}");
    assert!(response.contains("Connection: close"), "{response}");
}

#[test]
fn an_http_1_0_request_with_keep_alive_stays_open_and_is_told_so() {
    let root = scratch("keep-alive-http10-keep");
    let dashboard = Dashboard::start(&root, &["--listen", "127.0.0.1:0"]);
    let mut stream = TcpStream::connect(&dashboard.serving).unwrap();
    for _ in 0..2 {
        stream
            .write_all(b"GET / HTTP/1.0\r\nConnection: Keep-Alive\r\n\r\n")
            .unwrap();
        let response = read_response(&mut stream, false);
        assert!(response.starts_with("HTTP/1.1 200"), "{response}");
        assert!(response.contains("Connection: keep-alive"), "{response}");
    }
}

#[test]
fn only_a_get_or_head_without_a_body_keeps_its_connection() {
    let root = scratch("keep-alive-only-bodiless");
    let dashboard = Dashboard::start(&root, &["--listen", "127.0.0.1:0"]);
    for raw in [
        "POST / HTTP/1.1\r\nHost: x\r\nContent-Length: 0\r\n\r\n",
        "GET / HTTP/1.1\r\nHost: x\r\nContent-Length: 5\r\n\r\nhello",
        "GET / HTTP/1.1\r\nHost: x\r\nTransfer-Encoding: chunked\r\n\r\n0\r\n\r\n",
        "OPTIONS / HTTP/1.1\r\nHost: x\r\n\r\n",
    ] {
        let mut stream = TcpStream::connect(&dashboard.serving).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(3)))
            .unwrap();
        stream.write_all(raw.as_bytes()).unwrap();
        let mut response = String::new();
        // A body left unread would reset the connection after the answer.
        let _ = stream.read_to_string(&mut response);
        assert!(
            response.contains("Connection: close"),
            "{raw:?}: {response}"
        );
    }
}

#[test]
fn a_head_request_keeps_its_connection_and_is_answered_without_a_body() {
    let root = scratch("keep-alive-head");
    let dashboard = Dashboard::start(&root, &["--listen", "127.0.0.1:0"]);
    let mut stream = TcpStream::connect(&dashboard.serving).unwrap();
    stream
        .write_all(b"HEAD / HTTP/1.1\r\nHost: x\r\n\r\n")
        .unwrap();
    let head = read_response(&mut stream, true);
    assert!(head.starts_with("HTTP/1.1 200"), "{head}");
    stream
        .write_all(b"GET /nowhere HTTP/1.1\r\nHost: x\r\n\r\n")
        .unwrap();
    let next = read_response(&mut stream, false);
    assert!(next.starts_with("HTTP/1.1 404"), "{next}");
}

#[test]
fn conflicting_content_lengths_close_the_connection_without_a_second_answer() {
    let root = scratch("keep-alive-conflicting-lengths");
    let dashboard = Dashboard::start(&root, &["--listen", "127.0.0.1:0"]);
    // Either length could be the one a peer honours, so neither order may win.
    for (first, second) in [(0, 34), (34, 0)] {
        let mut stream = TcpStream::connect(&dashboard.serving).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(3)))
            .unwrap();
        let request = format!(
            "GET / HTTP/1.1\r\nHost: x\r\nContent-Length: {first}\r\nContent-Length: {second}\r\n\r\nGET /nowhere HTTP/1.1\r\nHost: x\r\n\r\n"
        );
        stream.write_all(request.as_bytes()).unwrap();
        let mut response = String::new();
        stream.read_to_string(&mut response).expect("closed");
        let order = format!("{first} then {second}");
        assert_eq!(
            response.matches("HTTP/1.1 ").count(),
            1,
            "{order}: {response}"
        );
        assert!(
            response.contains("Connection: close"),
            "{order}: {response}"
        );
        assert!(!response.contains("404"), "{order}: {response}");
    }
}

#[test]
fn repeated_identical_content_lengths_keep_the_connection() {
    let root = scratch("keep-alive-repeated-lengths");
    let dashboard = Dashboard::start(&root, &["--listen", "127.0.0.1:0"]);
    let mut stream = TcpStream::connect(&dashboard.serving).unwrap();
    stream
        .write_all(b"GET / HTTP/1.1\r\nHost: x\r\nContent-Length: 0\r\nContent-Length: 0\r\n\r\n")
        .unwrap();
    let first = read_response(&mut stream, false);
    assert!(first.starts_with("HTTP/1.1 200"), "{first}");
    assert!(first.contains("Connection: keep-alive"), "{first}");
    stream
        .write_all(b"GET /nowhere HTTP/1.1\r\nHost: x\r\n\r\n")
        .unwrap();
    let next = read_response(&mut stream, false);
    assert!(next.starts_with("HTTP/1.1 404"), "{next}");
}

#[test]
fn two_pipelined_requests_in_one_write_are_both_answered() {
    let root = scratch("keep-alive-pipelined");
    let dashboard = Dashboard::start(&root, &["--listen", "127.0.0.1:0"]);
    let mut stream = TcpStream::connect(&dashboard.serving).unwrap();
    stream
        .write_all(b"GET / HTTP/1.1\r\nHost: x\r\n\r\nGET /nowhere HTTP/1.1\r\nHost: x\r\n\r\n")
        .unwrap();
    let first = read_response(&mut stream, false);
    assert!(first.starts_with("HTTP/1.1 200"), "{first}");
    let second = read_response(&mut stream, false);
    assert!(second.starts_with("HTTP/1.1 404"), "{second}");
}

#[test]
fn connections_over_the_cap_are_refused_with_503_until_others_close() {
    const CAP: usize = 32;
    let root = scratch("cap");
    let dashboard = Dashboard::start(&root, &["--listen", "127.0.0.1:0"]);
    let idle: Vec<TcpStream> = (0..CAP)
        .map(|_| TcpStream::connect(&dashboard.serving).unwrap())
        .collect();
    let refused = dashboard.get("/");
    assert!(refused.starts_with("HTTP/1.1 503"), "{refused}");
    assert!(refused.contains("Connection: close"), "{refused}");
    drop(idle);
    let started = Instant::now();
    loop {
        let response = dashboard.get("/");
        if response.starts_with("HTTP/1.1 200") {
            break;
        }
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "still refused: {response}"
        );
        std::thread::sleep(Duration::from_millis(50));
    }
}

#[test]
fn a_kept_connection_answers_a_request_sent_after_more_than_the_head_deadline() {
    let root = scratch("keep-alive-idle");
    let dashboard = Dashboard::start(&root, &["--listen", "127.0.0.1:0"]);
    let mut stream = TcpStream::connect(&dashboard.serving).unwrap();
    for pause in [Duration::ZERO, Duration::from_secs(6)] {
        std::thread::sleep(pause);
        stream
            .write_all(b"GET / HTTP/1.1\r\nHost: x\r\n\r\n")
            .unwrap();
        let response = read_response(&mut stream, false);
        assert!(response.starts_with("HTTP/1.1 200"), "{response}");
    }
}

#[test]
fn a_kept_connection_trickling_its_next_head_is_disconnected_within_the_head_deadline() {
    let root = scratch("keep-alive-trickle");
    let dashboard = Dashboard::start(&root, &["--listen", "127.0.0.1:0"]);
    let mut stream = TcpStream::connect(&dashboard.serving).unwrap();
    stream
        .write_all(b"GET / HTTP/1.1\r\nHost: x\r\n\r\n")
        .unwrap();
    let response = read_response(&mut stream, false);
    assert!(response.starts_with("HTTP/1.1 200"), "{response}");
    stream
        .set_read_timeout(Some(Duration::from_millis(1000)))
        .unwrap();
    let started = Instant::now();
    stream.write_all(b"GET / HTTP/1.1\r\n").unwrap();
    let mut received = Vec::new();
    let mut buf = [0u8; 256];
    while started.elapsed() < Duration::from_secs(12) {
        // A write after the peer closed may fail; the read below tells what happened.
        let _ = stream.write_all(b"X");
        match stream.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => received.extend_from_slice(&buf[..n]),
            Err(error) if error.kind() == std::io::ErrorKind::ConnectionReset => break,
            Err(_) => {}
        }
    }
    assert!(
        started.elapsed() < Duration::from_secs(8),
        "still connected after {:?}",
        started.elapsed()
    );
    assert!(received.is_empty(), "{received:?}");
}

#[test]
fn a_connection_left_idle_is_closed_after_about_ten_seconds() {
    let root = scratch("keep-alive-idle-closed");
    let dashboard = Dashboard::start(&root, &["--listen", "127.0.0.1:0"]);
    let mut stream = TcpStream::connect(&dashboard.serving).unwrap();
    stream
        .write_all(b"GET / HTTP/1.1\r\nHost: x\r\n\r\n")
        .unwrap();
    let response = read_response(&mut stream, false);
    assert!(response.starts_with("HTTP/1.1 200"), "{response}");
    let answered = Instant::now();
    stream
        .set_read_timeout(Some(Duration::from_secs(20)))
        .unwrap();
    let mut rest = Vec::new();
    stream.read_to_end(&mut rest).expect("closed, not stalled");
    let idle = answered.elapsed();
    assert!(rest.is_empty(), "{rest:?}");
    assert!(
        idle >= Duration::from_secs(9) && idle < Duration::from_secs(15),
        "closed after {idle:?}"
    );
}

#[test]
fn idle_kept_connections_count_toward_the_cap() {
    const CAP: usize = 32;
    let root = scratch("cap-idle");
    let dashboard = Dashboard::start(&root, &["--listen", "127.0.0.1:0"]);
    let kept: Vec<TcpStream> = (0..CAP)
        .map(|_| {
            let mut stream = TcpStream::connect(&dashboard.serving).unwrap();
            stream
                .write_all(b"GET / HTTP/1.1\r\nHost: x\r\n\r\n")
                .unwrap();
            let response = read_response(&mut stream, false);
            assert!(response.starts_with("HTTP/1.1 200"), "{response}");
            stream
        })
        .collect();
    let refused = dashboard.get("/");
    assert!(refused.starts_with("HTTP/1.1 503"), "{refused}");
    assert!(refused.contains("Connection: close"), "{refused}");
    drop(kept);
}

#[test]
fn a_refused_post_on_a_kept_connection_is_answered_before_the_close() {
    let root = scratch("keep-alive-post");
    let dashboard = Dashboard::start(&root, &["--listen", "127.0.0.1:0"]);
    let mut stream = TcpStream::connect(&dashboard.serving).unwrap();
    stream
        .write_all(b"GET / HTTP/1.1\r\nHost: x\r\n\r\n")
        .unwrap();
    let first = read_response(&mut stream, false);
    assert!(first.starts_with("HTTP/1.1 200"), "{first}");
    // The partial body exceeds one 1024-byte read, so some is still unread when the answer closes.
    let mut post = b"POST / HTTP/1.1\r\nHost: x\r\nContent-Length: 4000\r\n\r\n".to_vec();
    post.extend_from_slice(&[b'x'; 2000]);
    stream.write_all(&post).unwrap();
    let mut answer = String::new();
    stream
        .read_to_string(&mut answer)
        .expect("answered, then closed");
    assert!(answer.starts_with("HTTP/1.1 "), "{answer}");
    assert!(answer.contains("Connection: close"), "{answer}");
}

fn tree(dir: &std::path::Path) -> std::collections::BTreeMap<String, Vec<u8>> {
    fn walk(
        dir: &std::path::Path,
        base: &std::path::Path,
        out: &mut std::collections::BTreeMap<String, Vec<u8>>,
    ) {
        for entry in fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            let name = path.strip_prefix(base).unwrap().display().to_string();
            if path.is_dir() {
                out.insert(format!("{name}/"), Vec::new());
                walk(&path, base, out);
            } else {
                out.insert(name, fs::read(&path).unwrap());
            }
        }
    }
    let mut out = std::collections::BTreeMap::new();
    walk(dir, dir, &mut out);
    out
}

/// The names of files that differ between two `tree` snapshots, in either direction.
fn touched(
    before: &std::collections::BTreeMap<String, Vec<u8>>,
    after: &std::collections::BTreeMap<String, Vec<u8>>,
) -> Vec<String> {
    before
        .keys()
        .chain(after.keys())
        .filter(|name| before.get(*name) != after.get(*name))
        .cloned()
        .collect::<std::collections::BTreeSet<_>>()
        .into_iter()
        .collect()
}

#[test]
fn serving_writes_nothing_under_the_state_root() {
    let root = scratch("readonly");
    // The committed fixture, already checked against the writer, carries Children, leftovers
    // and blockers for every page to render.
    fs::copy(
        concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/fixtures/status/status.json"
        ),
        root.join("status.json"),
    )
    .unwrap();
    events_history::write_fixture_history(&root);
    let before = tree(&root);
    assert!(before.contains_key("status.json"));
    assert!(before.contains_key("katabatic.db"));
    let dashboard = Dashboard::start(&root, &["--listen", "127.0.0.1:0"]);
    let page = dashboard.get("/");
    assert!(
        live_block(body_of(&page)).contains("demo"),
        "the app page is not exercised: {page}"
    );
    // With actions on `/` is the same page, and no lock is taken to see it.
    let with_actions = dashboard_with_actions_at(&root);
    let page = with_actions.get("/");
    assert!(
        live_block(body_of(&page)).contains("demo"),
        "the app page with actions on is not exercised: {page}"
    );
    for path in [
        "/",
        "/events",
        "/nowhere",
        "/child/01945f2c-0000-7000-8000-000000000007",
        "/projects?look=nord&theme=dark&tz=60",
        "/events?look=solarized&theme=light",
        "/nowhere?look=dracula",
    ] {
        dashboard.get(path);
    }
    dashboard.request("POST / HTTP/1.1\r\nHost: x\r\n\r\n");
    assert_eq!(tree(&root), before);
}

#[test]
fn an_address_with_no_page_answers_404_with_the_apps_page_to_say_so() {
    let root = scratch("app-no-such-page");
    let dashboard = Dashboard::start(&root, &["--listen", "127.0.0.1:0"]);
    let events = dashboard.get("/events");
    for path in ["/nowhere", "/no/such/page?look=nord", "//evil.example"] {
        let response = dashboard.get(path);
        assert!(response.starts_with("HTTP/1.1 404"), "{path}: {response}");
        assert!(
            response.contains("Content-Security-Policy"),
            "{path}: {response}"
        );
        assert!(
            response.contains("<div id=\"app\"></div>"),
            "{path}: {response}"
        );
        assert!(response.contains("id=\"live\""), "{path}: {response}");
        assert!(
            response.contains("<title>Not found</title>"),
            "{path}: {response}"
        );
        assert!(!response.contains("<main"), "{path}: {response}");
    }
    assert!(events.contains("<title>Events</title>"), "{events}");
}

#[test]
fn it_serves_with_no_status_file_at_all() {
    let root = scratch("empty");
    let dashboard = Dashboard::start(&root, &["--listen", "127.0.0.1:0"]);
    assert!(dashboard.get("/").starts_with("HTTP/1.1 200"));
    assert!(tree(&root).is_empty());
}

fn body_of(response: &str) -> &str {
    response.split_once("\r\n\r\n").unwrap().1
}

/// The JSON the private API answers `path` with, once its head has said it is JSON.
fn api_json(dashboard: &Dashboard, path: &str) -> serde_json::Value {
    let response = dashboard.get(path);
    assert!(response.starts_with("HTTP/1.1 200"), "{response}");
    assert!(
        response.contains("Content-Type: application/json\r\n"),
        "{response}"
    );
    serde_json::from_str(body_of(&response)).unwrap_or_else(|e| panic!("{e}: {response}"))
}

/// Two events a build knows, as written.
fn api_lines() -> Vec<&'static str> {
    vec![
        r#"{"schema":1,"at":"2026-01-03T01:00:00Z","event":"child-started","project":"demo","slot":1,"child":7,"childId":"01945f2c-0000-7000-8000-000000000007","kind":"work","childLog":"/var/lib/katabatic/projects/demo/logs/child-7.log"}"#,
        r#"{"schema":1,"at":"2026-01-03T01:00:01Z","event":"child-ended","project":"demo","slot":1,"child":7,"childId":"01945f2c-0000-7000-8000-000000000007","exit":"exited","code":0,"outcome":"complete","childLog":"/var/lib/katabatic/projects/demo/logs/child-7.log","passLogs":[],"stoppedOnRequest":false}"#,
    ]
}

#[test]
fn the_events_resource_answers_each_event_with_its_id_at_and_kind() {
    let root = scratch("api-events");
    seed_event_lines(
        &root,
        &[("2026-01-03.jsonl".into(), api_lines().join("\n"))],
    );
    let dashboard = Dashboard::start(&root, &["--listen", "127.0.0.1:0"]);

    let events = api_json(&dashboard, "/api/v0/events");

    assert_eq!(events["older"], serde_json::Value::Null);
    // Newest first, as the page lists them.
    let ended = &events["events"][0];
    assert_eq!(ended["kind"], "child-ended");
    assert_eq!(ended["id"], "01945f2c-0000-7000-8000-000000000002");
    assert_eq!(ended["at"], 1_767_402_001);
    assert_eq!(events["events"][1]["kind"], "child-started");
    assert_eq!(events["events"][1]["at"], 1_767_402_000);
    assert_eq!(events["events"].as_array().unwrap().len(), 2);
}

/// What the API answers for `lines` seeded as the whole Events history, newest first.
fn api_events_of(lines: &[&str]) -> Vec<serde_json::Value> {
    let root = scratch("api-lines");
    seed_event_lines(&root, &[("2026-01-03.jsonl".into(), lines.join("\n"))]);
    let dashboard = Dashboard::start(&root, &["--listen", "127.0.0.1:0"]);
    let events = api_json(&dashboard, "/api/v0/events?routine=1");
    events["events"].as_array().unwrap().clone()
}

#[test]
fn a_known_event_carries_its_own_fields_beside_its_kind_id_and_time() {
    let events = api_events_of(&api_lines()[..1]);

    // The event's own `kind` (research, work or recover) cannot share the key the union is tagged by.
    assert_eq!(
        events,
        [serde_json::json!({
            "kind": "child-started",
            "id": "01945f2c-0000-7000-8000-000000000001",
            "at": 1_767_402_000,
            "project": "demo",
            "slot": 1,
            "child": 7,
            "childId": "01945f2c-0000-7000-8000-000000000007",
            "childKind": "work",
            "childLog": "/var/lib/katabatic/projects/demo/logs/child-7.log",
            "pin": "",
            "spindriftVersion": "",
        })]
    );
}

#[test]
fn every_time_an_event_carries_as_text_arrives_as_epoch_seconds() {
    let at = |tail: &str| format!(r#"{{"schema":1,"at":"2026-01-03T01:00:00Z",{tail}}}"#);
    // 2026-01-03T01:00:00Z, and one minute and one hour before it.
    let (now, minute, hour) = (1_767_402_000_i64, 1_767_401_940_i64, 1_767_398_400_i64);
    let cases = [
        (
            at(
                r#""event":"child-adopted","project":"demo","slot":1,"child":7,"childId":"c","kind":"work","childLog":"/l","pin":"p","spindriftVersion":"s","startedAt":"2026-01-03T00:59:00Z""#,
            ),
            serde_json::json!({ "startedAt": minute }),
        ),
        (
            at(
                r#""event":"probe-rate-limited","project":"demo","reset":"2026-01-03T00:00:00Z","output":"/o""#,
            ),
            serde_json::json!({ "reset": hour }),
        ),
        (
            at(
                r#""event":"waiting-out-a-limit","project":"demo","slot":1,"child":7,"issue":"3","reset":"2026-01-03T01:00:00Z""#,
            ),
            serde_json::json!({ "reset": now }),
        ),
        (
            at(
                r#""event":"held","project":"demo","cause":"foreign-claim","issues":[],"history":"h","stampedAt":"2026-01-03T00:59:00Z""#,
            ),
            serde_json::json!({ "stampedAt": minute }),
        ),
        (
            at(
                r#""event":"paused","project":"demo","made":"2026-01-03T00:00:00Z","ends":"2026-01-03T01:00:00Z""#,
            ),
            serde_json::json!({ "made": hour, "ends": now }),
        ),
        (
            at(r#""event":"pause-expired","project":"demo","ends":"2026-01-03T01:00:00Z""#),
            serde_json::json!({ "ends": now }),
        ),
        (
            at(
                r#""event":"events-lost","count":2,"from":"2026-01-03T00:00:00Z","to":"2026-01-03T00:59:00Z""#,
            ),
            serde_json::json!({ "from": hour, "to": minute }),
        ),
    ];
    for (line, expected) in cases {
        let events = api_events_of(&[&line]);
        assert_eq!(events.len(), 1, "{line}");
        for (key, seconds) in expected.as_object().unwrap() {
            assert_eq!(events[0][key], *seconds, "{key} of {line}: {events:?}");
        }
    }
}

#[test]
fn every_issue_an_event_names_arrives_as_a_number() {
    let at = |tail: &str| format!(r#"{{"schema":1,"at":"2026-01-03T01:00:00Z",{tail}}}"#);
    let claimed = at(
        r#""event":"child-claimed","project":"demo","slot":1,"child":7,"issue":"212","recordId":"r""#,
    );
    let ended = at(
        r#""event":"child-ended","project":"demo","slot":1,"child":7,"issue":"213","exit":"exited","code":0,"childLog":"/l","passLogs":[],"stoppedOnRequest":false"#,
    );
    let blocked = at(
        r#""event":"external-blockers-changed","project":"demo","issues":[{"issue":"7","blocker":"other/repo#5","state":"open"}]"#,
    );
    let foreign = at(
        r#""event":"foreign-claims-changed","project":"demo","issues":[{"kind":"work","issue":"9"}]"#,
    );

    let events = api_events_of(&[&claimed, &ended, &blocked, &foreign]);

    assert_eq!(events[3]["issue"], 212);
    assert_eq!(events[2]["issue"], 213);
    assert_eq!(events[1]["issues"][0]["issue"], 7);
    // A blocker is named as the tracker names it, which may be another repository's issue.
    assert_eq!(events[1]["issues"][0]["blocker"], "other/repo#5");
    assert_eq!(
        events[0]["issues"][0],
        serde_json::json!({ "kind": "work", "issue": 9 })
    );
}

#[test]
fn a_pull_request_or_ci_run_arrives_as_its_number_never_as_its_url() {
    let at = |tail: &str| format!(r#"{{"schema":1,"at":"2026-01-03T01:00:00Z",{tail}}}"#);
    let waiting = at(
        r#""event":"waiting-on-ci","project":"demo","slot":1,"child":7,"issue":"3","prUrl":"https://forge.test/o/r/pull/41","runUrl":"https://forge.test/o/r/actions/runs/907""#,
    );
    let ended = at(
        r#""event":"child-ended","project":"demo","slot":1,"child":7,"exit":"exited","code":0,"childLog":"/l","passLogs":[],"stoppedOnRequest":false,"prUrl":"https://forge.test/o/r/pull/41/""#,
    );
    let merged = at(
        r#""event":"pr-merged","project":"demo","issue":"3","late":true,"prUrl":"https://forge.test/o/r/pull/41?x=1#top""#,
    );

    let events = api_events_of(&[&waiting, &ended, &merged]);

    assert_eq!(
        (events[2]["pr"].clone(), events[2]["run"].clone()),
        (41.into(), 907.into())
    );
    assert_eq!(events[1]["pr"], 41);
    assert_eq!(events[0]["pr"], 41);
    for event in &events {
        assert!(
            event.get("prUrl").is_none() && event.get("runUrl").is_none(),
            "{event}"
        );
    }
}

#[test]
fn a_field_that_names_an_identity_or_time_but_does_not_read_as_one_leaves_the_event_unreadable() {
    let at = |tail: &str| format!(r#"{{"schema":1,"at":"2026-01-03T01:00:00Z",{tail}}}"#);
    let lines = [
        // A time that is not RFC 3339, as a Child's own reset may be.
        at(
            r#""event":"waiting-out-a-limit","project":"demo","slot":1,"child":7,"issue":"3","reset":"in five minutes""#,
        ),
        at(r#""event":"pause-expired","project":"demo","ends":"2026-01-03 01:00""#),
        // An issue that is not a number.
        at(r#""event":"late-merge-recorded","project":"demo","issue":"three""#),
        // A pull request URL that does not end in the pull request's number.
        at(
            r#""event":"pr-merged","project":"demo","issue":"3","late":false,"prUrl":"https://forge.test/o/r/pull/latest""#,
        ),
        at(
            r#""event":"waiting-on-ci","project":"demo","slot":1,"child":7,"issue":"3","prUrl":"41","runUrl":null"#,
        ),
    ];

    for line in lines {
        let events = api_events_of(&[&line]);

        assert_eq!(events.len(), 1, "{line}");
        assert_eq!(events[0]["kind"], "unreadable", "{line}: {events:?}");
        assert!(events[0]["event"].is_string(), "{line}");
        // Its fields written out again would carry what `typed` leaves out, such as a URL.
        assert_eq!(events[0]["line"], serde_json::Value::Null, "{line}");
    }
}

#[test]
fn a_value_a_newer_build_wrote_where_this_one_has_cases_leaves_the_event_unreadable() {
    let at = |tail: &str| format!(r#"{{"schema":1,"at":"2026-01-03T01:00:00Z",{tail}}}"#);
    let lines = [
        at(
            r#""event":"request-accepted","request":"r","kind":"teleport","target":"demo","origin":{"via":"cli","user":"u"}"#,
        ),
        at(
            r#""event":"request-accepted","request":"r","kind":"check-now","target":"demo","origin":{"via":"web","url":"https://x.test/r"}"#,
        ),
        at(r#""event":"request-refused","request":"r","reason":"too-sunny""#),
        at(
            r#""event":"paused","project":"demo","ends":"2026-01-03T02:00:00Z","origin":{"via":"web"}"#,
        ),
    ];

    for line in lines {
        let events = api_events_of(&[&line]);

        assert_eq!(events.len(), 1, "{line}");
        assert_eq!(events[0]["kind"], "unreadable", "{line}: {events:?}");
    }
}

#[test]
fn a_hold_of_a_cause_a_newer_build_wrote_arrives_as_a_hold_with_an_unknown_cause() {
    let at = |tail: &str| format!(r#"{{"schema":1,"at":"2026-01-03T01:00:00Z",{tail}}}"#);
    let cases = [
        (
            "held",
            r#""cause":"mood","detail":"https://x.test/h","deep":{"a":[1]}"#,
            Some("mood"),
        ),
        ("hold-ended", r#""cause":"mood""#, Some("mood")),
        ("held", r#""cause":"see https://x.test/<b>h</b>""#, None),
        ("held", r#""cause":7,"detail":"x""#, None),
        ("hold-ended", r#""detail":"x""#, None),
    ];

    for (kind, tail, name) in cases {
        let line = at(&format!(r#""event":"{kind}","project":"demo",{tail}"#));

        let events = api_events_of(&[&line]);

        assert_eq!(
            events,
            [serde_json::json!({
                "kind": kind,
                "id": "01945f2c-0000-7000-8000-000000000001",
                "at": 1_767_402_000,
                "project": "demo",
                "cause": "unknown",
                "name": name,
            })],
            "{line}"
        );
    }
}

#[test]
fn a_request_carries_its_own_kind_as_request_kind() {
    let line = r#"{"schema":1,"at":"2026-01-03T01:00:00Z","event":"request-accepted","request":"r","kind":"check-now","target":"demo","origin":{"via":"dashboard"}}"#;

    let events = api_events_of(&[line]);

    assert_eq!(events[0]["kind"], "request-accepted");
    assert_eq!(events[0]["requestKind"], "check-now");
    assert_eq!(
        events[0]["origin"],
        serde_json::json!({ "via": "dashboard" })
    );
}

#[test]
fn an_event_of_a_kind_this_build_does_not_know_arrives_as_unknown_with_its_line() {
    let line = r#"{"schema":1,"at":"2026-01-03T01:00:01Z","event":"sleeping-on-it","project":"demo","depth":{"layers":3}}"#;

    let events = api_events_of(&[line]);

    assert_eq!(
        events,
        [serde_json::json!({
            "kind": "unknown",
            "id": "01945f2c-0000-7000-8000-000000000001",
            "event": "sleeping-on-it",
            "line": line,
        })]
    );
}

#[test]
fn an_event_of_a_known_kind_whose_fields_do_not_read_arrives_as_unreadable_with_its_line() {
    // `child-ended` needs an `exit`, a `childLog` and the rest.
    let line = r#"{"schema":1,"at":"2026-01-03T01:00:01Z","event":"child-ended","project":"demo"}"#;

    let events = api_events_of(&[line]);

    assert_eq!(
        events,
        [serde_json::json!({
            "kind": "unreadable",
            "id": "01945f2c-0000-7000-8000-000000000001",
            "event": "child-ended",
            "line": line,
        })]
    );
}

#[test]
fn a_line_that_is_not_an_event_this_build_reads_arrives_as_its_line() {
    let root = scratch("api-raw");
    let other_marker = r#"{"schema":2,"at":"2026-01-03T01:00:00Z","event":"child-started"}"#;
    seed_event_lines(&root, &[("2026-01-03.jsonl".into(), other_marker.into())]);
    let id = "01945f2c-0000-7000-8000-000000000009";
    seed_torn_row(&root, id, "2026-01-03T01:00:01Z", "{\"schema\":1,\"at\":");
    let dashboard = Dashboard::start(&root, &["--listen", "127.0.0.1:0"]);

    let events = api_json(&dashboard, "/api/v0/events");

    assert_eq!(
        events["events"],
        serde_json::json!([
            { "kind": "not-json", "id": id, "line": "{\"schema\":1,\"at\":" },
            {
                "kind": "not-built-for",
                "id": "01945f2c-0000-7000-8000-000000000001",
                "line": other_marker,
            },
        ])
    );
}

#[test]
fn an_event_whose_time_does_not_read_arrives_as_unreadable_not_dropped() {
    let line = r#"{"schema":1,"at":"yesterday","event":"child-started","project":"demo","slot":1,"child":7,"kind":"work","childLog":"/l/child-7.log"}"#;

    let events = api_events_of(&[line]);

    assert_eq!(events.len(), 1, "{events:?}");
    assert_eq!(events[0]["kind"], "unreadable");
    assert_eq!(events[0]["event"], "child-started");
    assert_eq!(events[0]["line"], serde_json::Value::Null);
}

#[test]
fn an_unknown_api_path_is_a_json_not_found_and_never_a_page() {
    let root = scratch("api-not-found");
    let dashboard = Dashboard::start(&root, &["--listen", "127.0.0.1:0"]);
    for path in ["/api/v0", "/api/v0/", "/api/v0/nowhere"] {
        let response = dashboard.get(path);
        assert!(response.starts_with("HTTP/1.1 404"), "{path}: {response}");
        assert!(
            response.contains("Content-Type: application/json\r\n"),
            "{path}: {response}"
        );
        assert!(!response.contains("<html"), "{path}: {response}");
        let answer: serde_json::Value = serde_json::from_str(body_of(&response)).unwrap();
        assert_eq!(
            answer,
            serde_json::json!({ "error": "not-found" }),
            "{path}"
        );
    }
}

#[test]
fn the_events_resource_pages_at_the_default_size_and_says_whether_older_events_follow() {
    let lines: Vec<String> = (0..101)
        .map(|n| {
            format!(
                r#"{{"schema":1,"at":"2026-01-03T01:{:02}:{:02}Z","event":"child-not-started","project":"demo","slot":1,"child":{n},"kind":"work","why":"held"}}"#,
                n / 60,
                n % 60
            )
        })
        .collect();
    let lines: Vec<&str> = lines.iter().map(String::as_str).collect();

    let root = scratch("api-older");
    seed_event_lines(&root, &[("2026-01-03.jsonl".into(), lines.join("\n"))]);
    let dashboard = Dashboard::start(&root, &["--listen", "127.0.0.1:0"]);
    let page = api_json(&dashboard, "/api/v0/events");

    assert_eq!(page["events"].as_array().unwrap().len(), 100);
    assert_eq!(page["older"], "01945f2c-0000-7000-8000-000000000002");
}

/// One line of every kind the library writes, with every optional field given, so a field that
/// carries a time or a link shows in the fixture.
const API_GOLDEN_KINDS: &[&str] = &[
    r#""event":"child-started","project":"demo","slot":2,"child":9,"childId":"01945f2c-0000-7000-8000-000000000009","kind":"research","childLog":"/l/child-9.log","pin":"abc","spindriftVersion":"1.2.3","configurationRevision":"rev-1","modelAccount":"acct-a""#,
    r#""event":"child-adopted","project":"demo","slot":2,"child":9,"childId":"01945f2c-0000-7000-8000-000000000009","kind":"work","childLog":"/l/child-9.log","pin":"abc","spindriftVersion":"1.2.3","configurationRevision":"rev-1","modelAccount":"acct-a","issue":"212","startedAt":"2026-01-03T00:30:00Z""#,
    r#""event":"leftover-child-gone","project":"demo","slot":2,"child":9,"childId":"c-9","childLog":"/l/child-9.log","issue":"212""#,
    r#""event":"leftover-child-asked-to-stop","project":"demo","slot":2,"child":9,"childId":"c-9","childLog":"/l/child-9.log","issue":"212""#,
    r#""event":"leftover-child-ended","project":"demo","slot":2,"child":9,"childId":"c-9","childLog":"/l/child-9.log","issue":"212""#,
    r#""event":"child-not-started","project":"demo","slot":2,"child":10,"childId":"c-10","kind":"work","why":"launch-failed","error":"no such image""#,
    r#""event":"child-claimed","project":"demo","slot":2,"child":9,"childId":"c-9","issue":"212","recordId":"rec-1""#,
    r#""event":"image-build-started","project":"demo","slot":2,"child":9,"childId":"c-9""#,
    r#""event":"image-build-finished","project":"demo","slot":2,"child":9,"childId":"c-9""#,
    r#""event":"box-started","project":"demo","slot":2,"child":9,"childId":"c-9","issue":"212","phase":"build","passLog":"/l/pass-1.log""#,
    r#""event":"waiting-out-a-limit","project":"demo","slot":2,"child":9,"childId":"c-9","issue":"212","reset":"2026-01-03T05:00:00Z""#,
    r#""event":"waiting-out-a-limit-ended","project":"demo","slot":2,"child":9,"childId":"c-9","issue":"212","reset":"2026-01-03T05:00:00Z""#,
    r#""event":"waiting-on-ci","project":"demo","slot":2,"child":9,"childId":"c-9","issue":"212","prUrl":"https://forge.test/o/r/pull/41","runUrl":"https://forge.test/o/r/actions/runs/907""#,
    r#""event":"recover-outcome","project":"demo","issue":"212","outcome":"landed""#,
    r#""event":"child-ended","project":"demo","slot":2,"child":9,"childId":"c-9","issue":"212","exit":"exited","code":1,"signal":15,"reason":"no-work","timeLimitSeconds":3600,"outcome":"failed","recover":"landed","note":"stuck","why":"ci-red","settleReason":"timeout","prUrl":"https://forge.test/o/r/pull/41","childLog":"/l/child-9.log","passLogs":["/l/pass-1.log","/l/pass-2.log"],"stoppedOnRequest":true"#,
    r#""event":"report-line-undecodable","project":"demo","slot":2,"child":9,"childId":"c-9","line":"{torn""#,
    r#""event":"turn-expired","project":"demo","slot":2,"child":9,"childId":"c-9""#,
    r#""event":"held","project":"demo","cause":"credentials","need":[["TOKEN","USER"],["KEY"]],"files":[{"path":"/c/token","problem":"unreadable","line":3}]"#,
    r#""event":"held","project":"demo","cause":"foreign-claim","issues":[{"kind":"work","issue":"213"}],"history":"claimed twice","stampedAt":"2026-01-03T00:45:00Z""#,
    r#""event":"hold-ended","project":"demo","cause":"foreign-claim","issues":[{"kind":"work","issue":"213"}]"#,
    r#""event":"held","project":"demo","cause":"mood","detail":"https://x.test/h","deep":{"a":[1]}"#,
    r#""event":"hold-ended","project":"demo","cause":"mood""#,
    r#""event":"box-built","project":"demo","result":"passed","output":"/l/box.log","seconds":95"#,
    r#""event":"foreign-claims-changed","project":"demo","issues":[{"kind":"research","issue":"214"}]"#,
    r#""event":"external-blockers-changed","project":"demo","issues":[{"issue":"215","blocker":"other/repo#5","project":"other","state":"unreadable","error":"tracker said no"}]"#,
    r#""event":"pool-resized","from":2,"to":4"#,
    r#""event":"model-account-limited","acct":"acct-a""#,
    r#""event":"model-account-released","acct":"acct-a""#,
    r#""event":"project-asleep","project":"demo""#,
    r#""event":"project-awake","project":"demo""#,
    r#""event":"backing-off","project":"demo""#,
    r#""event":"backing-off-ended","project":"demo""#,
    r#""event":"demand-changed","project":"demo","research":1,"work":2,"recover":3"#,
    r#""event":"probe-failed","project":"demo","cause":"exit","code":2,"signal":9,"class":"transient","message":"probe died","timeLimitSeconds":60,"output":"/l/probe.log""#,
    r#""event":"probe-rate-limited","project":"demo","reset":"2026-01-03T06:00:00Z","output":"/l/probe.log""#,
    r#""event":"probe-recovered","project":"demo""#,
    r#""event":"sweep-failed","project":"demo","output":"/l/sweep.log""#,
    r#""event":"sweep-recovered","project":"demo""#,
    r#""event":"late-merge-recorded","project":"demo","issue":"212""#,
    r#""event":"pr-merged","project":"demo","slot":2,"child":9,"childId":"c-9","issue":"212","prUrl":"https://forge.test/o/r/pull/41","late":false"#,
    r#""event":"request-accepted","request":"req-1","kind":"check-now","target":"demo","origin":{"via":"cli","user":"sam"}"#,
    r#""event":"request-refused","request":"req-2","kind":"abort","target":"c-9","origin":{"via":"dashboard"},"reason":"no-such-child""#,
    r#""event":"trial-brought-forward","project":"demo","request":"req-1""#,
    r#""event":"paused","project":"demo","made":"2026-01-03T00:55:00Z","origin":{"via":"cli","user":"sam"},"ends":"2026-01-03T09:00:00Z""#,
    r#""event":"resumed","project":"demo""#,
    r#""event":"pause-expired","project":"demo","ends":"2026-01-03T09:00:00Z""#,
    r#""event":"stopping""#,
    r#""event":"began-waiting-to-replace-itself","running":"build-a","applied":"build-b""#,
    r#""event":"replacement-cancelled","running":"build-a","applied":"build-b""#,
    r#""event":"replacement-failed","running":"build-a","applied":"build-b","why":"exec failed""#,
    r#""event":"replaced","old":"build-a","new":"build-b","children":2"#,
    r#""event":"events-lost","count":3,"from":"2026-01-03T00:10:00Z","to":"2026-01-03T00:20:00Z""#,
];

/// A State root whose Events database holds one line of every shape the events resource answers,
/// with ids and times that never change.
fn api_golden_root() -> PathBuf {
    let root = scratch("api-golden");
    // The one Child log a Live peek reads, which is a file; `produce_api` writes its address as `/l`.
    let logs = root.join("logs");
    fs::create_dir_all(&logs).unwrap();
    fs::write(
        logs.join("child-11.log"),
        "reading the issue\nrunning the checks\nall green so far\n",
    )
    .unwrap();
    let mut lines = vec![
        api_lines()[0].to_string(),
        api_lines()[1].to_string(),
        r#"{"schema":1,"at":"2026-01-03T01:00:02Z","event":"sleeping-on-it","project":"demo","depth":{"layers":3}}"#.into(),
        r#"{"schema":1,"at":"2026-01-03T01:00:03Z","event":"child-ended","project":"demo"}"#.into(),
        r#"{"schema":1,"at":"yesterday","event":"child-started","project":"demo","slot":1,"child":8,"kind":"work","childLog":"/l/child-8.log"}"#.into(),
        r#"{"schema":2,"at":"2026-01-03T01:00:05Z","event":"child-started"}"#.into(),
    ];
    for (second, tail) in API_GOLDEN_KINDS.iter().enumerate() {
        lines.push(format!(
            r#"{{"schema":1,"at":"2026-01-03T01:01:{second:02}Z",{tail}}}"#
        ));
    }
    // A Child still running in a Slot, with a Box and a CI wait, as the Live resource shows it. A
    // line is read back into its Child's row only when it carries the id the writer gave it.
    let running =
        r#""project":"demo","slot":1,"child":11,"childId":"01945f2c-0000-7000-8000-00000000000b""#;
    let started = format!(
        r#""event":"child-started","kind":"work","childLog":"{}/child-11.log""#,
        logs.display()
    );
    for (second, tail) in [
        started.as_str(),
        r#""event":"box-started","issue":"212","phase":"fix-pass-1""#,
        r#""event":"waiting-on-ci","issue":"212","prUrl":"https://forge.test/o/r/pull/41","runUrl":"https://forge.test/o/r/actions/runs/907""#,
    ]
    .into_iter()
    .enumerate()
    {
        lines.push(format!(
            r#"{{"schema":1,"id":"01945f2c-0000-7000-8000-0000000000c{second}","at":"2026-01-03T02:00:{second:02}Z",{running},{tail}}}"#
        ));
    }
    seed_event_lines(&root, &[("2026-01-03.jsonl".into(), lines.join("\n"))]);
    seed_torn_row(
        &root,
        "01945f2c-0000-7000-8000-0000000000ff",
        "2026-01-03T01:02:00Z",
        "{\"schema\":1,\"at\":",
    );
    let mut projects = api_live_projects();
    projects.push(api_full_project());
    let mut status = Status {
        children: vec![ChildStatus {
            waiting: Some(WaitingStatus {
                reset: Some("2026-01-03T05:00:00Z".into()),
            }),
            ..child_status(11, "demo", 1, "work", Some("212"))
        }],
        ..status_of_projects(projects)
    };
    status.pool.size = 3;
    status.pool.slots = vec![idle_slot(0), busy_slot(1, "demo", 11), idle_slot(2)];
    status.pool.starting_turn = Some(katabatic::status::StartingTurn {
        child: 12,
        since: "2026-01-02T03:03:00Z".into(),
    });
    status::write(&root, fixed_status_time(), &status).unwrap();
    // What only a newer build writes, which the writer cannot.
    let file = root.join(status::FILE);
    let mut document: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&file).unwrap()).unwrap();
    document["projects"]
        .as_array_mut()
        .unwrap()
        .push(serde_json::json!({
            "name": "odd",
            "enabled": true,
            "held": [{ "cause": "from-the-future", "see": "https://forge.test/x" }, { "cause": 7 }],
            "pause": { "origin": { "via": "pigeon" }, "ends": "2026-01-02T03:04:05Z" },
        }));
    fs::write(&file, document.to_string()).unwrap();
    write_live_pause_files(&root);
    // A pause file this build cannot read whole: an origin it has no case for.
    write_raw_pause_file(
        &root,
        "odd",
        r#"{"schema":1,"made":"2026-01-02T00:00:00Z","origin":{"via":"pigeon"},"ends":"2100-01-01T00:00:00Z"}"#,
    );
    root
}

#[test]
fn the_golden_root_holds_an_event_of_every_kind_the_library_writes() {
    let root = api_golden_root();
    let dashboard = Dashboard::start(&root, &["--listen", "127.0.0.1:0"]);
    let events = api_json(&dashboard, "/api/v0/events?routine=1");
    let _ = fs::remove_dir_all(&root);

    let shown: std::collections::BTreeSet<&str> = events["events"]
        .as_array()
        .unwrap()
        .iter()
        .map(|event| event["kind"].as_str().unwrap())
        .collect();
    let missing: Vec<&&str> = katabatic::events::kinds()
        .iter()
        .filter(|kind| !shown.contains(**kind))
        .collect();
    assert!(missing.is_empty(), "no golden event of kind {missing:?}");
}

/// Every string of `value` that is a fact the API gives, as opposed to a line it quotes as
/// written: the `line` of an event that is not one this build reads.
fn api_facts<'a>(value: &'a serde_json::Value, found: &mut Vec<&'a str>) {
    match value {
        serde_json::Value::String(text) => found.push(text),
        serde_json::Value::Array(items) => items.iter().for_each(|item| api_facts(item, found)),
        serde_json::Value::Object(members) => {
            let quoting = matches!(
                members.get("kind").and_then(|kind| kind.as_str()),
                Some("unknown" | "unreadable" | "not-built-for" | "not-json")
            );
            for (name, member) in members {
                if !(quoting && name == "line") {
                    api_facts(member, found);
                }
            }
        }
        _ => {}
    }
}

fn is_iso_time(text: &str) -> bool {
    text.as_bytes().windows(11).any(|w| {
        let digits = |range: std::ops::Range<usize>| w[range].iter().all(u8::is_ascii_digit);
        digits(0..4)
            && w[4] == b'-'
            && digits(5..7)
            && w[7] == b'-'
            && digits(8..10)
            && w[10] == b'T'
    })
}

#[test]
fn no_fact_in_the_api_fixtures_is_a_url_markup_or_a_time_in_text() {
    let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/dashboard-api");
    let files = golden::files(&fixtures);
    assert!(!files.is_empty());

    for (name, text) in files {
        let answer: serde_json::Value = serde_json::from_str(&text).unwrap();
        let mut facts = Vec::new();
        api_facts(&answer, &mut facts);
        for fact in facts {
            assert!(
                !fact.contains("://") && !fact.contains(['<', '>']) && !is_iso_time(fact),
                "{name} gives {fact:?}"
            );
        }
    }
}

#[test]
fn the_fact_scan_finds_a_url_markup_and_a_time_but_not_a_quoted_line() {
    let answer = serde_json::json!({ "events": [
        { "kind": "child-ended", "prUrl": "https://forge.test/o/r/pull/1" },
        { "kind": "child-ended", "note": "<b>hi</b>" },
        { "kind": "child-ended", "reset": "2026-01-03T01:00:00Z" },
        { "kind": "unreadable", "event": "paused", "line": "{\"ends\":\"2026-01-03T01:00:00Z\"}" },
    ]});
    let mut facts = Vec::new();

    api_facts(&answer, &mut facts);

    assert_eq!(
        facts,
        [
            "child-ended",
            "https://forge.test/o/r/pull/1",
            "child-ended",
            "<b>hi</b>",
            "child-ended",
            "2026-01-03T01:00:00Z",
            "paused",
            "unreadable",
        ]
    );
    assert!(is_iso_time("until 2026-01-03T01:00:00Z"));
    assert!(!is_iso_time("2026-01-03"));
}

/// A State root with two ended Children and their logs, which the golden root cannot give: a
/// log is a file under the State root, so its address cannot be one fixed text there.
fn api_golden_child_root() -> PathBuf {
    let root = scratch("api-golden-child");
    let logs = root.join("logs");
    fs::create_dir_all(&logs).unwrap();
    let path = |name: &str| logs.join(name).to_str().unwrap().to_string();
    fs::write(logs.join("child-1.log"), "{\"type\":\"result\"}\n").unwrap();
    fs::write(
        logs.join("pass-1.log"),
        "{\"type\":\"assistant\",\"message\":{\"content\":[{\"type\":\"text\",\"text\":\"on it\"}]}}\n",
    )
    .unwrap();
    fs::write(logs.join("pass-2.log"), "written as plain text\n").unwrap();
    let first =
        r#""project":"demo","slot":1,"child":1,"childId":"01945f2c-0000-7000-8000-000000000001""#;
    let second =
        r#""project":"demo","slot":2,"child":2,"childId":"01945f2c-0000-7000-8000-000000000002""#;
    let tails = [
        (first, "01:00:00", format!(r#""event":"child-started","kind":"work","childLog":"{}""#, path("child-1.log"))),
        (first, "01:00:01", r#""event":"image-build-started""#.to_string()),
        (first, "01:00:02", r#""event":"image-build-finished""#.to_string()),
        (first, "01:00:03", format!(r#""event":"box-started","issue":"212","phase":"fix-pass-1","passLog":"{}""#, path("pass-1.log"))),
        (first, "01:00:04", format!(r#""event":"box-started","issue":"212","phase":"fix-pass-2","passLog":"{}""#, path("pass-2.log"))),
        (first, "01:00:05", format!(r#""event":"box-started","issue":"212","phase":"fix-pass-3","passLog":"{}""#, path("pass-3.log"))),
        (
            first,
            "01:09:05",
            format!(
                r#""event":"child-ended","exit":"exited","code":0,"outcome":"complete","issue":"212","prUrl":"https://forge.test/o/r/pull/41","note":"merged after a fix","why":"verdict landed","childLog":"{}","passLogs":["{}","{}","{}"],"stoppedOnRequest":false"#,
                path("child-1.log"), path("pass-1.log"), path("pass-2.log"), path("pass-3.log")
            ),
        ),
        (second, "01:10:00", r#""event":"child-started","kind":"work","childLog":"/l/child-2.log""#.to_string()),
        (
            second,
            "01:10:30",
            r#""event":"child-ended","exit":"exited","code":0,"outcome":"stalled-for-good","childLog":"/l/child-2.log","passLogs":[],"stoppedOnRequest":false"#.to_string(),
        ),
    ];
    let lines: Vec<String> = tails
        .iter()
        .enumerate()
        .map(|(number, (child, time, tail))| {
            format!(
                r#"{{"schema":1,"id":"01945f2c-0000-7000-8000-0000000000d{number}","at":"2026-01-03T{time}Z",{child},{tail}}}"#
            )
        })
        .collect();
    seed_event_lines(&root, &[("2026-01-03.jsonl".into(), lines.join("\n"))]);
    root
}

/// The private API's resources, each as its fixture file and its path.
const API_RESOURCES: &[(&str, &str)] = &[
    ("events.json", "/api/v0/events?routine=1"),
    ("live.json", "/api/v0/live"),
    ("projects.json", "/api/v0/projects"),
    (
        "child.running.json",
        "/api/v0/children/01945f2c-0000-7000-8000-00000000000b",
    ),
];

/// What the Dashboard answers for each resource of the private API, one file per resource, as
/// pretty JSON so a change to a resource reads as a change to the fixture.
fn produce_api(root: &PathBuf) -> PathBuf {
    let dashboard = Dashboard::start(root, &["--listen", "127.0.0.1:0"]);
    let produced = scratch("api-produced");
    for (file, path) in API_RESOURCES {
        let mut answer = api_json(&dashboard, path);
        // Each version rests on the build, the files' inodes and times: it is its list's own
        // `ETag`, and only that is given.
        for list in ["events", "projects", "history"] {
            if let Some(version) = answer.pointer_mut(&format!("/versions/{list}")) {
                let tag = etag_of(&dashboard.get(&format!("/api/v0/{list}"))).to_string();
                assert_eq!(*version, tag);
                *version = "\"0000000000000000\"".into();
            }
        }
        // The age is the one fact that depends on the clock the Dashboard reads.
        if let Some(age) = answer.pointer_mut("/status/age") {
            assert!(age.is_u64(), "age is not seconds: {age}");
            *age = 0.into();
        }
        // The half hours are counted from the clock, so only their order and spacing are given.
        if let Some(buckets) = answer
            .pointer_mut("/usage/buckets")
            .and_then(serde_json::Value::as_array_mut)
        {
            let first = buckets[0]["start"].as_i64().unwrap();
            assert_eq!(first % 1800, 0, "{first}");
            for (index, bucket) in buckets.iter_mut().enumerate() {
                let offset = 1800 * index as i64;
                assert_eq!(bucket["start"], first + offset);
                bucket["start"] = offset.into();
            }
        }
        let text = serde_json::to_string_pretty(&answer).unwrap() + "\n";
        // The scratch root is the one part of the golden Child log's address that is the host's.
        let text = text.replace(root.join("logs").to_str().unwrap(), "/l");
        fs::write(produced.join(file), text).unwrap();
    }
    let child_root = api_golden_child_root();
    let children = Dashboard::start(&child_root, &["--listen", "127.0.0.1:0"]);
    // The scratch root is the one part of a log's address that is the host's.
    let scratch_address = format!("/log{}", child_root.to_str().unwrap());
    for (file, id) in [
        ("child.ended.json", child_id_of(1)),
        ("child.failed.json", child_id_of(2)),
    ] {
        let answer = api_json(&children, &format!("/api/v0/children/{id}"));
        let text = serde_json::to_string_pretty(&answer).unwrap() + "\n";
        fs::write(
            produced.join(file),
            text.replace(&scratch_address, "/log/state"),
        )
        .unwrap();
    }
    let _ = fs::remove_dir_all(&child_root);
    let history_root = api_golden_history_root();
    let histories = Dashboard::start(&history_root, &["--listen", "127.0.0.1:0"]);
    let before = format!("/api/v0/history?size=2&before={}", child_id_of(2));
    let empty_root = scratch("api-golden-history-empty");
    seed_events(
        &empty_root,
        &[(
            "2026-01-03T01:00:00Z",
            Event::Resumed {
                project: "demo".into(),
            },
        )],
    );
    let empty = Dashboard::start(&empty_root, &["--listen", "127.0.0.1:0"]);
    for (file, dashboard, path) in [
        (
            "history.json",
            &histories,
            "/api/v0/history?project=demo&size=2",
        ),
        ("history.all.json", &histories, "/api/v0/history"),
        (
            "history.failed.json",
            &histories,
            "/api/v0/history?failed=1",
        ),
        ("history.paged.json", &histories, before.as_str()),
        ("history.empty.json", &empty, "/api/v0/history"),
    ] {
        let mut answer = api_json(dashboard, path);
        // A Project's event is keyed by an identity the writer made fresh.
        for row in answer["rows"].as_array_mut().unwrap() {
            if row["row"] == "event" {
                row["event"]["id"] = "01945f2c-0000-7000-8000-0000000000e0".into();
            }
        }
        let text = serde_json::to_string_pretty(&answer).unwrap() + "\n";
        fs::write(produced.join(file), text).unwrap();
    }
    produce_actions(&produced);
    produced
}

/// What every Request id is made to read in a fixture: the real ones are fresh UUIDs.
const FIXTURE_REQUEST_ID: &str = "01945f2c-0000-7000-8000-0000000000aa";

/// An answer of the Dashboard to an action, checked for its status and the build header and
/// read as JSON.
fn action_answer(response: &str, status: &str) -> serde_json::Value {
    assert!(
        response.starts_with(&format!("HTTP/1.1 {status}")),
        "{response}"
    );
    assert!(
        header_of(response, "X-Katabatic-Build").is_some(),
        "{response}"
    );
    serde_json::from_str(body_of(response)).unwrap_or_else(|e| panic!("{e}: {response}"))
}

/// The fixtures of the actions and of what becomes of a Request, each made by really asking a
/// Dashboard, with the one id and the clock-dependent times of a pause fixed.
fn produce_actions(produced: &Path) {
    let write = |name: &str, answer: &serde_json::Value| {
        let text = serde_json::to_string_pretty(answer).unwrap() + "\n";
        fs::write(produced.join(format!("{name}.json")), text).unwrap();
    };
    let refusal = |name: &str, response: &str, status: &str, word: &str| {
        let answer = action_answer(response, status);
        assert_eq!(answer["error"], word, "{response}");
        write(&format!("actionError.{name}"), &answer);
    };

    let root = scratch("api-actions-golden");
    let lock = katabatic::lock::acquire(&root).unwrap();
    let dashboard = dashboard_with_a_running_child(&root, true);
    let token = app_page_token(&dashboard).expect("no katabatic-token meta element");
    let headers = json_headers(&dashboard, &token);
    let child = format!("{{\"child\":\"{}\"}}", child_id_of(7));
    for (action, body) in [
        ("abort", child.as_str()),
        ("check-now", "{\"project\":\"demo\"}"),
        ("try-again", "{\"project\":\"demo\"}"),
    ] {
        let path = format!("/api/v0/{action}");
        let mut answer = action_answer(&post_json(&dashboard, &path, &headers, body), "202");
        assert!(answer["id"].is_string(), "{answer}");
        answer["id"] = FIXTURE_REQUEST_ID.into();
        write(&format!("accepted.{action}"), &answer);
    }
    let abort = |headers: &str, body: &str| post_json(&dashboard, "/api/v0/abort", headers, body);
    let foreign = format!("Origin: http://evil.example\r\nX-Katabatic-Token: {token}\r\n");
    refusal(
        "other-origin",
        &abort(&foreign, &child),
        "403",
        "other-origin",
    );
    let no_token = same_origin(&dashboard);
    refusal("no-token", &abort(&no_token, &child), "403", "no-token");
    let stale = json_headers(&dashboard, &format!("{token}0"));
    refusal("stale-page", &abort(&stale, &child), "403", "stale-page");
    refusal("bad-body", &abort(&headers, "[1]"), "400", "bad-body");
    let big = format!("{{\"child\":\"{}\"}}", "x".repeat(5000));
    refusal("too-large", &abort(&headers, &big), "413", "too-large");
    let form = post_to(&dashboard, "/api/v0/abort", &headers, "child=x");
    refusal("not-json", &form, "415", "not-json");
    let unsized_body = dashboard.request(&format!(
        "POST /api/v0/abort HTTP/1.1\r\nHost: {}\r\n{headers}Content-Type: application/json\r\nConnection: close\r\n\r\n",
        dashboard.serving
    ));
    refusal("no-length", &unsized_body, "400", "no-length");
    drop(lock);

    // Katabatic is not running, so it cannot be asked to abort.
    let root = scratch("api-actions-golden-stopped");
    let stopped = dashboard_with_a_running_child(&root, true);
    let token = app_page_token(&stopped).unwrap();
    let response = post_json(
        &stopped,
        "/api/v0/abort",
        &json_headers(&stopped, &token),
        &child,
    );
    refusal("not-running", &response, "409", "not-running");

    let root = scratch("api-actions-golden-untold");
    make_the_lock_unopenable(&root);
    let untold = dashboard_with_a_running_child(&root, true);
    let token = app_page_token(&untold).unwrap();
    let response = post_json(
        &untold,
        "/api/v0/abort",
        &json_headers(&untold, &token),
        &child,
    );
    refusal("cannot-tell", &response, "500", "cannot-tell");

    let root = scratch("api-actions-golden-off");
    let off = dashboard_with_a_running_child(&root, false);
    let headers = format!("{}X-Katabatic-Token: anything\r\n", same_origin(&off));
    let response = post_json(&off, "/api/v0/abort", &headers, &child);
    refusal("actions-off", &response, "403", "actions-off");

    let (root, dashboard) = dashboard_with_an_applied_build("api-actions-golden-pause", true);
    let token = app_page_token(&dashboard).unwrap();
    let headers = json_headers(&dashboard, &token);
    let demo = "{\"project\":\"demo\"}";
    let mut paused = action_answer(
        &post_json(&dashboard, "/api/v0/pause", &headers, demo),
        "200",
    );
    let made = paused["pause"]["made"].as_u64().expect("no made time");
    assert_eq!(paused["pause"]["ends"], made + LONGEST, "{paused}");
    let made = 1_767_225_600_u64;
    paused["pause"]["made"] = made.into();
    paused["pause"]["ends"] = (made + LONGEST).into();
    write("projectState.pause", &paused);
    let resumed = action_answer(
        &post_json(&dashboard, "/api/v0/resume", &headers, demo),
        "200",
    );
    write("projectState.resume", &resumed);
    let undeclared = post_json(
        &dashboard,
        "/api/v0/pause",
        &headers,
        "{\"project\":\"nobody\"}",
    );
    let refused = action_answer(&undeclared, "400");
    assert_eq!(refused["refused"], "undeclared", "{undeclared}");
    write("pauseRefused.undeclared", &refused);
    // A file where the Projects' directory should be, so nothing under it can be written.
    let projects = root.join("projects");
    let _ = fs::remove_dir_all(&projects);
    fs::write(&projects, "not a directory").unwrap();
    let unwritable = post_json(&dashboard, "/api/v0/pause", &headers, demo);
    refusal("cannot-write", &unwritable, "500", "cannot-write");

    let root = scratch("api-actions-golden-unapplied");
    let unapplied = dashboard_with_projects_at(
        &root,
        "api-actions-golden-unapplied",
        project_actions_projects(),
        true,
    );
    let token = app_page_token(&unapplied).unwrap();
    let response = post_json(
        &unapplied,
        "/api/v0/pause",
        &json_headers(&unapplied, &token),
        demo,
    );
    refusal("no-description", &response, "409", "no-description");

    let root = request_answer_root(
        "api-actions-golden-answers",
        &[
            r#"{"schema":1,"at":"2026-01-03T01:00:00Z","event":"request-accepted","request":"req-1","kind":"check-now","target":"demo","origin":{"via":"cli","user":"sam"}}"#,
            r#"{"schema":1,"at":"2026-01-03T01:00:01Z","event":"request-refused","request":"req-2","kind":"abort","target":"c-9","origin":{"via":"dashboard"},"reason":"no-such-child"}"#,
            r#"{"schema":1,"at":"2026-01-03T01:00:02Z","event":"request-refused","request":"req-3","kind":"check-now","target":"demo","origin":{"via":"cli","user":"sam"},"reason":"too-sunny"}"#,
        ],
    );
    let answers = Dashboard::start(&root, &["--listen", "127.0.0.1:0"]);
    for (name, id) in [
        ("pending", "req-0"),
        ("accepted", "req-1"),
        ("refused", "req-2"),
        ("unknown", "req-3"),
    ] {
        let answer = api_json(&answers, &format!("/api/v0/requests/{id}"));
        write(&format!("requestAnswer.{name}"), &answer);
    }
}

#[test]
fn the_private_api_matches_its_fixtures() {
    let root = api_golden_root();
    let produced = produce_api(&root);
    let result = golden::check("dashboard-api", &produced);
    let _ = fs::remove_dir_all(&root);
    let _ = fs::remove_dir_all(&produced);
    if let Err(message) = result {
        panic!("{message}");
    }
}

#[test]
fn the_private_api_serves_its_own_openapi_document() {
    let root = api_golden_root();
    let dashboard = Dashboard::start(&root, &["--listen", "127.0.0.1:0"]);
    let document = api_json(&dashboard, "/api/v0/openapi.json");
    let _ = fs::remove_dir_all(&root);

    assert!(
        document["openapi"].as_str().unwrap().starts_with("3.1."),
        "{document}"
    );
    let description = document["info"]["description"].as_str().unwrap();
    assert!(description.contains("private"), "{description}");
    assert!(
        description.contains("not a Published surface"),
        "{description}"
    );
    assert!(document.get("servers").is_none(), "{document}");

    let paths = document["paths"].as_object().unwrap();
    for (_, path) in API_RESOURCES {
        let path = path.split('?').next().unwrap();
        // A Child is asked for by its identity, which the document names as a parameter.
        let path = if path.starts_with("/api/v0/children/") {
            "/api/v0/children/{id}"
        } else {
            path
        };
        assert!(paths.contains_key(path), "{path} is not in the document");
    }
    assert!(paths.contains_key("/api/v0/openapi.json"), "{paths:?}");
    for (path, schema) in [
        ("/api/v0/live", "Live"),
        ("/api/v0/events", "Events"),
        ("/api/v0/projects", "Projects"),
        ("/api/v0/children/{id}", "Child"),
        ("/api/v0/history", "History"),
    ] {
        assert_eq!(
            paths[path]["get"]["responses"]["200"]["content"]["application/json"]["schema"]["$ref"],
            format!("#/components/schemas/{schema}")
        );
        assert!(document["components"]["schemas"][schema].is_object());
    }
}

#[test]
fn the_openapi_document_describes_the_etag_the_build_header_and_the_versions() {
    let root = api_golden_root();
    let dashboard = Dashboard::start(&root, &["--listen", "127.0.0.1:0"]);
    let document = api_json(&dashboard, "/api/v0/openapi.json");
    let _ = fs::remove_dir_all(&root);

    let build = "#/components/headers/XKatabaticBuild";
    for path in [
        "/api/v0/live",
        "/api/v0/events",
        "/api/v0/projects",
        "/api/v0/children/{id}",
        "/api/v0/history",
    ] {
        let get = &document["paths"][path]["get"];
        let conditional: Vec<_> = get["parameters"]
            .as_array()
            .map(Vec::as_slice)
            .unwrap_or_default()
            .iter()
            .filter(|parameter| parameter["in"] == "header")
            .collect();
        assert_eq!(conditional.len(), 1, "{path}: {conditional:?}");
        assert_eq!(conditional[0]["name"], "If-None-Match", "{path}");
        for status in ["200", "304"] {
            let headers = &get["responses"][status]["headers"];
            assert_eq!(
                headers["ETag"]["$ref"], "#/components/headers/ETag",
                "{path} {status}"
            );
            assert_eq!(
                headers["X-Katabatic-Build"]["$ref"], build,
                "{path} {status}"
            );
        }
        assert!(
            get["responses"]["304"].get("content").is_none(),
            "{path}: a 304 has no body"
        );
    }
    let events = &document["paths"]["/api/v0/events"]["get"]["responses"]["503"];
    assert_eq!(events["headers"]["X-Katabatic-Build"]["$ref"], build);
    let openapi = &document["paths"]["/api/v0/openapi.json"]["get"]["responses"]["200"];
    assert_eq!(openapi["headers"]["X-Katabatic-Build"]["$ref"], build);
    assert!(openapi["headers"].get("ETag").is_none(), "{openapi}");
    let not_found = &document["components"]["responses"]["NotFound"];
    assert_eq!(not_found["headers"]["X-Katabatic-Build"]["$ref"], build);

    let header = &document["components"]["headers"]["ETag"];
    assert!(
        header["description"].as_str().unwrap().contains("strong"),
        "{header}"
    );
    let versions = &document["components"]["schemas"]["Live"]["properties"]["versions"];
    assert_eq!(versions["additionalProperties"], false, "{versions}");
    assert_eq!(
        versions["required"],
        serde_json::json!(["events", "projects", "history"])
    );
    assert_eq!(versions["properties"]["events"]["type"], "string");
    assert_eq!(versions["properties"]["projects"]["type"], "string");
    assert_eq!(versions["properties"]["history"]["type"], "string");
    assert!(
        document["components"]["schemas"]["Live"]["required"]
            .as_array()
            .unwrap()
            .iter()
            .any(|name| name == "versions")
    );
}

#[test]
fn the_openapi_document_describes_the_events_query_and_the_errors() {
    let root = api_golden_root();
    let dashboard = Dashboard::start(&root, &["--listen", "127.0.0.1:0"]);
    let document = api_json(&dashboard, "/api/v0/openapi.json");
    let _ = fs::remove_dir_all(&root);

    let events = &document["paths"]["/api/v0/events"]["get"];
    let mut names: Vec<&str> = events["parameters"]
        .as_array()
        .expect("the events parameters")
        .iter()
        .filter(|parameter| parameter["in"] != "header")
        .map(|parameter| {
            assert_eq!(parameter["in"], "query", "{parameter}");
            parameter["name"].as_str().unwrap()
        })
        .collect();
    names.sort_unstable();
    assert_eq!(names, ["before", "kind", "project", "routine", "size"]);
    let live = &document["paths"]["/api/v0/live"]["get"];
    // The only parameter of the Live view is the conditional-request header.
    assert_eq!(live["parameters"].as_array().unwrap().len(), 1, "{live}");
    assert!(live["responses"]["503"].is_null(), "{live}");

    assert_eq!(
        events["responses"]["503"]["content"]["application/json"]["schema"]["$ref"],
        "#/components/schemas/NotAvailable"
    );
    let not_found = &document["components"]["responses"]["NotFound"];
    assert_eq!(
        not_found["content"]["application/json"]["schema"]["$ref"],
        "#/components/schemas/Error"
    );
    let error = &document["components"]["schemas"]["Error"];
    assert_eq!(error["additionalProperties"], false, "{error}");
    assert_eq!(error["properties"]["error"]["const"], "not-found");
}

#[test]
fn the_openapi_document_describes_each_action_and_the_token_it_needs() {
    let root = api_golden_root();
    let dashboard = Dashboard::start(&root, &["--listen", "127.0.0.1:0"]);
    let document = api_json(&dashboard, "/api/v0/openapi.json");
    let _ = fs::remove_dir_all(&root);

    let build = "#/components/headers/XKatabaticBuild";
    let schema = |name: &str| format!("#/components/schemas/{name}");
    for (path, body, status, answer) in [
        ("/api/v0/abort", "AbortBody", "202", "Accepted"),
        ("/api/v0/check-now", "ProjectBody", "202", "Accepted"),
        ("/api/v0/try-again", "ProjectBody", "202", "Accepted"),
        ("/api/v0/pause", "PauseBody", "200", "ProjectState"),
        ("/api/v0/resume", "ProjectBody", "200", "ProjectState"),
    ] {
        let post = &document["paths"][path]["post"];
        let token: Vec<_> = post["parameters"]
            .as_array()
            .unwrap_or_else(|| panic!("{path}: {post}"))
            .iter()
            .filter(|parameter| parameter["$ref"] == "#/components/parameters/XKatabaticToken")
            .collect();
        assert_eq!(token.len(), 1, "{path}: {post}");
        assert_eq!(post["requestBody"]["required"], true, "{path}");
        assert_eq!(
            post["requestBody"]["content"]["application/json"]["schema"]["$ref"],
            schema(body),
            "{path}"
        );
        let success = &post["responses"][status];
        assert_eq!(
            success["content"]["application/json"]["schema"]["$ref"],
            schema(answer),
            "{path}"
        );
        assert_eq!(
            success["headers"]["X-Katabatic-Build"]["$ref"], build,
            "{path}"
        );
        for failure in ["400", "403", "409", "413", "415", "500"] {
            assert!(post["responses"][failure].is_object(), "{path} {failure}");
        }
        assert!(document["paths"][path].get("get").is_none(), "{path}");
    }
    let token = &document["components"]["parameters"]["XKatabaticToken"];
    assert_eq!(token["name"], "X-Katabatic-Token", "{token}");
    assert_eq!(token["in"], "header", "{token}");
    assert_eq!(token["required"], true, "{token}");

    for name in [
        "ActionError",
        "PauseRefused",
        "AbortBody",
        "ProjectBody",
        "PauseBody",
        "Accepted",
    ] {
        let closed = &document["components"]["schemas"][name];
        assert_eq!(closed["additionalProperties"], false, "{name}: {closed}");
    }
    let schemas = &document["components"]["schemas"];
    assert_eq!(
        schemas["PauseBody"]["required"],
        serde_json::json!(["project"])
    );
    assert_eq!(
        schemas["PauseBody"]["properties"]["length"]["type"],
        serde_json::json!(["string", "null"])
    );
    assert_eq!(
        schemas["Accepted"]["properties"]["maxAge"]["type"],
        "integer"
    );
    assert!(
        schemas["Accepted"]["required"]
            .as_array()
            .unwrap()
            .iter()
            .any(|name| name == "maxAge")
    );
    assert!(
        schemas["PauseRefused"]["properties"]["refused"]["enum"]
            .as_array()
            .unwrap()
            .iter()
            .any(|word| word == "not-a-length")
    );
    let words = &document["components"]["schemas"]["ActionError"]["properties"]["error"]["enum"];
    for word in [
        "actions-off",
        "other-origin",
        "not-json",
        "no-token",
        "stale-page",
        "no-length",
        "too-large",
        "bad-body",
        "not-running",
        "cannot-tell",
        "cannot-write",
        "no-description",
    ] {
        assert!(
            words.as_array().unwrap().iter().any(|w| w == word),
            "{word}"
        );
    }
    let state = &document["components"]["schemas"]["ProjectState"];
    assert_eq!(
        state["properties"]["pause"]["oneOf"][0]["$ref"],
        schema("Pause")
    );
}

#[test]
fn the_openapi_document_describes_a_requests_answer() {
    let root = api_golden_root();
    let dashboard = Dashboard::start(&root, &["--listen", "127.0.0.1:0"]);
    let document = api_json(&dashboard, "/api/v0/openapi.json");
    let _ = fs::remove_dir_all(&root);

    let get = &document["paths"]["/api/v0/requests/{id}"]["get"];
    let parameters = get["parameters"].as_array().expect("the parameters");
    let id = parameters
        .iter()
        .find(|parameter| parameter["in"] == "path")
        .expect("the path parameter");
    assert_eq!(id["name"], "id", "{id}");
    assert_eq!(id["required"], true, "{id}");
    assert!(
        parameters
            .iter()
            .any(|parameter| parameter["name"] == "If-None-Match" && parameter["in"] == "header"),
        "{parameters:?}"
    );
    let build = "#/components/headers/XKatabaticBuild";
    for status in ["200", "304"] {
        let headers = &get["responses"][status]["headers"];
        assert_eq!(
            headers["ETag"]["$ref"], "#/components/headers/ETag",
            "{status}"
        );
        assert_eq!(headers["X-Katabatic-Build"]["$ref"], build, "{status}");
    }
    assert_eq!(
        get["responses"]["200"]["content"]["application/json"]["schema"]["$ref"],
        "#/components/schemas/RequestAnswer"
    );
    assert!(get["responses"]["304"].get("content").is_none());
    assert_eq!(
        get["responses"]["503"]["content"]["application/json"]["schema"]["$ref"],
        "#/components/schemas/NotAvailable"
    );
    assert_eq!(
        get["responses"]["404"]["$ref"],
        "#/components/responses/NotFound"
    );
    let answer = &document["components"]["schemas"]["RequestAnswer"];
    assert_eq!(answer["oneOf"].as_array().unwrap().len(), 4, "{answer}");
    for variant in answer["oneOf"].as_array().unwrap() {
        assert_eq!(variant["additionalProperties"], false, "{variant}");
    }
}

#[test]
fn the_openapi_document_describes_the_method_not_allowed_answer() {
    let root = api_golden_root();
    let dashboard = Dashboard::start(&root, &["--listen", "127.0.0.1:0"]);
    let document = api_json(&dashboard, "/api/v0/openapi.json");
    let _ = fs::remove_dir_all(&root);

    let refused = &document["components"]["responses"]["MethodNotAllowed"];
    assert_eq!(
        refused["headers"]["X-Katabatic-Build"]["$ref"],
        "#/components/headers/XKatabaticBuild"
    );
    assert_eq!(refused["headers"]["Allow"]["schema"]["const"], "GET, HEAD");
    assert_eq!(
        refused["content"]["application/json"]["schema"]["$ref"],
        "#/components/schemas/MethodNotAllowedError"
    );
    let error = &document["components"]["schemas"]["MethodNotAllowedError"];
    assert_eq!(error["additionalProperties"], false, "{error}");
    assert_eq!(error["properties"]["error"]["const"], "method-not-allowed");
}

#[test]
fn a_stale_api_fixture_fails_in_both_directions() {
    let root = api_golden_root();
    let produced = produce_api(&root);

    // The resource changed from what is committed.
    let events = produced.join("events.json");
    let changed = fs::read_to_string(&events)
        .unwrap()
        .replace("\"size\": 100", "\"size\": 99");
    fs::write(&events, changed).unwrap();
    let stale = golden::check("dashboard-api", &produced).unwrap_err();

    // A resource the API answers that has no fixture, and a fixture its resource no longer has.
    fs::write(produced.join("projects.json"), "{}\n").unwrap();
    fs::remove_file(&events).unwrap();
    let both = golden::check("dashboard-api", &produced).unwrap_err();
    let _ = fs::remove_dir_all(&root);
    let _ = fs::remove_dir_all(&produced);

    assert!(
        stale.starts_with("tests/fixtures/dashboard-api/events.json is out of step"),
        "{stale}"
    );
    assert!(
        both.contains("dashboard-api/projects.json is out of step"),
        "{both}"
    );
    assert!(both.ends_with("Delete it."), "{both}");
}

/// 2026-01-02T03:04:05Z, for tests that do not care when the status was written.
fn fixed_status_time() -> SystemTime {
    UNIX_EPOCH + Duration::from_secs(1_767_323_045)
}

fn seconds_ago(seconds: u64) -> SystemTime {
    SystemTime::now() - Duration::from_secs(seconds)
}

fn idle_slot(slot: u64) -> Slot {
    Slot {
        slot,
        state: SlotState::Idle,
        project: None,
        child: None,
    }
}

fn idle_slots(count: u64) -> Vec<Slot> {
    (0..count).map(idle_slot).collect()
}

fn busy_slot(slot: u64, project: &str, child: u64) -> Slot {
    Slot {
        slot,
        state: SlotState::Busy,
        project: Some(project.to_string()),
        child: Some(child),
    }
}

/// A Status with a pool of `size` holding `slots`, and nothing else running.
fn status_with(size: u64, slots: Vec<Slot>) -> Status {
    Status {
        katabatic: Katabatic {
            spindrift_version: "1.4.2".to_string(),
            configuration_revision: None,
            build: "/nix/store/x-katabatic".to_string(),
            applied: Applied {
                build: "/nix/store/x-katabatic".to_string(),
                at: "2026-01-02T03:00:00Z".to_string(),
            },
            replacement: None,
            log_removal: None,
        },
        pool: Pool {
            size,
            slots,
            starting_turn: None,
        },
        children: Vec::new(),
        leftovers: Vec::new(),
        projects: Vec::new(),
    }
}

/// A Child running `kind` in `slot`; `issue` is `None` while it is still claiming.
fn child_status(
    child: u64,
    project: &str,
    slot: u64,
    kind: &str,
    issue: Option<&str>,
) -> ChildStatus {
    ChildStatus {
        child,
        project: project.to_string(),
        slot,
        kind: kind.to_string(),
        issue: issue.map(str::to_string),
        started: "2026-01-02T03:00:00Z".to_string(),
        claimed: issue.map(|_| "2026-01-02T03:01:00Z".to_string()),
        pin: "0123456789abcdef0123456789abcdef01234567".to_string(),
        spindrift_version: "1.4.2".to_string(),
        configuration_revision: None,
        waiting: None,
    }
}

fn leftover_status(child: u64, project: &str, slot: u64, issue: Option<&str>) -> LeftoverStatus {
    LeftoverStatus {
        child,
        project: project.to_string(),
        slot,
        issue: issue.map(str::to_string),
        state: LeftoverState::AskedToStop,
    }
}

/// A Dashboard over `root` with actions on.
fn dashboard_with_actions_at(root: &PathBuf) -> Dashboard {
    let description = description_with_actions("actions-on", "127.0.0.1:0", true, false);
    Dashboard::start(root, &["--description", description.to_str().unwrap()])
}

/// A Dashboard over `root` that answers `path` as today's page does: `/` is today's Ledger only
/// with actions on (with them off it is the app's), so the Ledger's own tests serve it that way,
/// with Katabatic running so the actions' "not running" notes stay out of what they read.
fn dashboard_serving(root: &PathBuf, path: &str) -> Dashboard {
    if path == "/" || path.starts_with("/?") {
        let lock = katabatic::lock::acquire(root).unwrap();
        let mut dashboard = dashboard_with_actions_at(root);
        dashboard._lock = Some(lock);
        dashboard
    } else {
        Dashboard::start(root, &["--listen", "127.0.0.1:0"])
    }
}

fn page_of(dashboard: &Dashboard, path: &str) -> String {
    let response = dashboard.get(path);
    assert!(response.starts_with("HTTP/1.1 200"), "{response}");
    body_of(&response).to_string()
}

/// An enabled Project with nothing running, held or asked of it; a test sets what it reads by
/// struct update.
fn project_status(name: &str) -> ProjectStatus {
    ProjectStatus {
        name: name.to_string(),
        enabled: true,
        tracker: None,
        asleep: false,
        awake_window: None,
        weight: None,
        cap: None,
        held: Vec::new(),
        probe_failed: false,
        probe_interval_seconds: None,
        sweep_failing: false,
        last_sweep: None,
        backing_off: None,
        pause: None,
        running: 0,
        older_build_children: Vec::new(),
        demand: BTreeMap::new(),
        external_blockers: Vec::new(),
        held_on_route: 0,
        pin: None,
        spindrift_version: None,
    }
}

/// A Status of one idle Slot and `projects`.
fn status_of_projects(projects: Vec<ProjectStatus>) -> Status {
    Status {
        projects,
        ..status_with(1, idle_slots(1))
    }
}

/// `YYYY-MM-DDTHH:MM:SSZ` for a time `ago` seconds before now (negative for after).
fn rfc3339_ago(ago: i64) -> String {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64;
    let secs = now - ago;
    let (days, rest) = (secs.div_euclid(86_400), secs.rem_euclid(86_400));
    // Civil date from days since the epoch (Howard Hinnant's algorithm).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}Z",
        rest / 3_600,
        rest % 3_600 / 60,
        rest % 60
    )
}

/// Records each non-blank line of `files`, Events-file name and text, through the database's own
/// `insert` on the writer's own `open`, in file-name order and then line order, so a later line is
/// a newer row. These are lines the typed `Writer` cannot build (unknown fields and kinds, another
/// schema marker, a time that is no time), but they still go through the database's own insert. A
/// line with no text `at` panics: the database refuses it, and it is not defaulted.
fn seed_event_lines(root: &Path, files: &[(String, String)]) {
    let mut database =
        katabatic::events_database::open(&root.join(katabatic::events_database::FILE_NAME))
            .unwrap();
    let mut files: Vec<_> = files.iter().collect();
    files.sort_by_key(|(name, _)| name.as_str());
    let tx = database.transaction().unwrap();
    let mut id = 0;
    for (_, text) in files {
        for line in text.lines().filter(|line| !line.trim().is_empty()) {
            id += 1;
            let id = format!("01945f2c-0000-7000-8000-{id:012x}");
            katabatic::events_database::insert(&tx, &id, line).unwrap();
        }
    }
    tx.commit().unwrap();
}

/// Inserts one row whose `event` is `text`, standing in for a corrupted `event`, which the writer
/// never stores.
fn seed_torn_row(root: &Path, id: &str, at: &str, text: &str) {
    let database =
        katabatic::events_database::open(&root.join(katabatic::events_database::FILE_NAME))
            .unwrap();
    database
        .execute(
            "INSERT INTO events (id, at, kind, event) VALUES (?1, ?2, '', ?3)",
            rusqlite::params![id, at, text],
        )
        .unwrap();
}

fn event_line(at: &str, event: &str) -> String {
    format!("{{\"schema\":1,\"at\":\"{at}\",\"event\":\"{event}\"}}\n")
}

/// The page at `path` of a Dashboard serving a State root seeded with `events`.
fn seeded_page(events: &[(&str, Event)], path: &str) -> String {
    let root = scratch("drill-in");
    seed_events(&root, events);
    let dashboard = Dashboard::start(&root, &["--listen", "127.0.0.1:0"]);
    dashboard.get(path)
}

/// The page at `path` of a Dashboard serving a State root holding the fixture history.
fn fixture_history_page(path: &str) -> String {
    let root = scratch("drill-in");
    events_history::write_fixture_history(&root);
    let dashboard = Dashboard::start(&root, &["--listen", "127.0.0.1:0"]);
    dashboard.get(path)
}

#[test]
fn everything_a_childs_page_takes_from_the_events_reaches_it_only_as_escaped_json() {
    let mut ended = child_ended_event("demo", 1, "<c>", Some("<o>"), &[]);
    let Event::ChildEnded {
        issue,
        note,
        why,
        pr_url,
        ..
    } = &mut ended
    else {
        unreachable!("not a ChildEnded event")
    };
    *issue = Some("<i>".into());
    *note = Some("<n>".into());
    *why = Some("<w>".into());
    *pr_url = Some("<pr>".into());
    let events = [
        ("2026-01-02T03:00:00Z", child_started("<demo>", 1, 1, "<k>")),
        ("2026-01-02T03:00:05Z", box_started_event("demo", 1, "<l>")),
        ("2026-01-02T03:01:00Z", ended),
    ];
    let response = seeded_page(&events, &format!("/child/{}", child_id_of(1)));
    assert!(response.starts_with("HTTP/1.1 200"), "{response}");
    let body = body_of(&response);
    for raw in [
        "<k>", "<i>", "<o>", "<n>", "<w>", "<pr>", "<c>", "<l>", "<demo>",
    ] {
        assert!(!body.contains(raw), "{raw}: {body}");
    }
    for escaped in ["\\u003cn>", "\\u003cw>", "\\u003cdemo>"] {
        assert!(body.contains(escaped), "{escaped}: {body}");
    }
}
#[test]
fn a_malformed_or_unknown_child_identity_is_not_found() {
    for path in [
        "/child/01945f2c-0000-7000-8000-000000000099",
        "/child/demo",
        "/child/demo/7/2026-01-02T03:04:05Z",
        "/child/01945f2c-0000-7000-8000-000000000007/more",
        "/child/01945f2c-0000-7000-8000-000000000007%20",
        "/child/%30",
        "/child/",
        // Its row is `not-started`: that Child never started, so it has no page.
        "/child/01945f2c-0000-7000-8000-000000000008",
    ] {
        let response = fixture_history_page(path);
        assert!(response.starts_with("HTTP/1.1 404"), "{path}: {response}");
        assert!(
            body_of(&response).contains("<div id=\"app\"></div>"),
            "{path}: {response}"
        );
    }
}
#[test]
fn a_child_with_no_start_has_no_drill_in() {
    let events = [(
        "2026-01-02T03:04:05Z",
        Event::ChildClaimed {
            project: "demo".into(),
            slot: 1,
            child: 1,
            child_id: Some(child_id_of(1)),
            issue: "12".into(),
            record_id: None,
        },
    )];
    let response = seeded_page(&events, &format!("/child/{}", child_id_of(1)));
    assert!(response.starts_with("HTTP/1.1 404"), "{response}");
}

/// A State root whose database names a Child log and a Pass log that exist, next to a file it
/// does not name. Returns the root and the three paths.
fn root_with_logs() -> (PathBuf, PathBuf, PathBuf, PathBuf) {
    let root = scratch("logs");
    let dir = root.join("projects/demo");
    fs::create_dir_all(&dir).unwrap();
    let (child_log, pass_log, secret) = (
        dir.join("katabatic-child-1-0.log"),
        dir.join("katabatic-pass-1.log"),
        dir.join("secret.log"),
    );
    fs::write(&child_log, "child log text\n").unwrap();
    fs::write(&pass_log, "pass log text\n").unwrap();
    fs::write(&secret, "secret text\n").unwrap();
    let (child_text, pass_text) = (child_log.to_str().unwrap(), pass_log.to_str().unwrap());
    seed_events(
        &root,
        &[
            (
                "2026-01-02T03:00:00Z",
                child_started_with_log("demo", 1, child_text),
            ),
            (
                "2026-01-02T03:00:05Z",
                box_started_event("demo", 1, pass_text),
            ),
            (
                "2026-01-02T03:01:00Z",
                child_ended_event("demo", 1, child_text, Some("complete"), &[pass_text]),
            ),
        ],
    );
    (root, child_log, pass_log, secret)
}

#[test]
fn a_child_log_the_database_names_is_served_as_plain_text() {
    let (root, child_log, _, _) = root_with_logs();
    let dashboard = Dashboard::start(&root, &["--listen", "127.0.0.1:0"]);
    let response = dashboard.get(&format!("/log{}", child_log.display()));
    assert!(response.starts_with("HTTP/1.1 200"), "{response}");
    assert!(
        response.contains("Content-Type: text/plain; charset=utf-8"),
        "{response}"
    );
    assert_eq!(body_of(&response), "child log text\n");
}

#[test]
fn every_page_works_with_no_events_directory_and_ignores_one() {
    let (root, child_log, _, _) = root_with_logs();
    assert!(!root.join("events").exists());
    let paths = [
        "/".to_string(),
        "/projects".to_string(),
        "/api/v0/events".to_string(),
        "/api/v0/events?routine=1".to_string(),
        format!("/child/{}", child_id_of(1)),
        format!("/log{}", child_log.display()),
    ];
    let pages_of = |root: &PathBuf| -> Vec<String> {
        let dashboard = Dashboard::start(root, &["--listen", "127.0.0.1:0"]);
        paths
            .iter()
            .map(|path| {
                let response = dashboard.get(path);
                assert!(response.starts_with("HTTP/1.1 200"), "{path}: {response}");
                body_of(&response).to_string()
            })
            .collect()
    };
    let without = pages_of(&root);
    assert_eq!(without[5], "child log text\n");
    assert!(without[2].contains("demo"), "{}", without[2]);
    assert!(
        without[4].contains(&format!("\"address\":\"/log{}\"", child_log.display())),
        "{}",
        without[4]
    );
    assert!(!root.join("events").exists());

    let day = plant_events_file(&root);
    let planted = tree(&root.join("events"));
    let with = pages_of(&root);
    for (path, page) in paths.iter().zip(&with) {
        assert!(!page.contains(BOGUS_EVENT), "{path}: {page}");
        assert!(!page.contains("bogus-project"), "{path}: {page}");
    }
    assert_eq!(with[2..], without[2..]);
    assert_eq!(tree(&root.join("events")), planted);
    assert!(day.is_file());
}

#[test]
fn with_the_database_missing_no_log_is_served_and_the_page_says_why() {
    let (root, child_log, _, _) = root_with_logs();
    for suffix in ["", "-wal", "-shm"] {
        let _ = fs::remove_file(root.join(format!("katabatic.db{suffix}")));
    }
    let dashboard = Dashboard::start(&root, &["--listen", "127.0.0.1:0"]);
    let response = dashboard.get(&format!("/log{}", child_log.display()));
    assert!(response.starts_with("HTTP/1.1 503"), "{response}");
    let body = body_of(&response);
    assert!(!body.contains("child log text"), "{response}");
    assert!(
        body.contains("No Events database in this State root"),
        "{response}"
    );

    let other = dashboard.get("/no/such/page");
    assert!(other.starts_with("HTTP/1.1 404"), "{other}");
    assert!(body_of(&other).contains("<div id=\"app\">"), "{other}");
}

#[test]
fn with_the_database_missing_a_path_only_resembling_log_is_not_found() {
    let (root, _, _, _) = root_with_logs();
    for suffix in ["", "-wal", "-shm"] {
        let _ = fs::remove_file(root.join(format!("katabatic.db{suffix}")));
    }
    let dashboard = Dashboard::start(&root, &["--listen", "127.0.0.1:0"]);
    let response = dashboard.get("/logfoo");
    assert!(response.starts_with("HTTP/1.1 404"), "{response}");
    assert!(
        body_of(&response).contains("<div id=\"app\">"),
        "{response}"
    );
}

#[test]
fn with_views_the_database_cannot_query_no_log_is_served_and_the_page_says_why() {
    let (root, child_log, _, _) = root_with_logs();
    for suffix in ["", "-wal", "-shm"] {
        let _ = fs::remove_file(root.join(format!("katabatic.db{suffix}")));
    }
    let db = rusqlite::Connection::open(root.join("katabatic.db")).unwrap();
    db.execute_batch(
        "CREATE VIEW events_v1 AS SELECT 1 AS id;
         CREATE VIEW children_v1 AS SELECT 1 AS id;",
    )
    .unwrap();
    drop(db);
    let dashboard = Dashboard::start(&root, &["--listen", "127.0.0.1:0"]);
    let response = dashboard.get(&format!("/log{}", child_log.display()));
    assert!(response.starts_with("HTTP/1.1 503"), "{response}");
    let body = body_of(&response);
    assert!(!body.contains("child log text"), "{response}");
    assert!(
        body.contains("The Events database cannot be read"),
        "{response}"
    );
}

#[test]
fn an_offset_range_answers_the_rest_of_the_log_as_partial_content() {
    let (root, child_log, _, _) = root_with_logs();
    let dashboard = Dashboard::start(&root, &["--listen", "127.0.0.1:0"]);
    let response = dashboard.request(&format!(
        "GET /log{} HTTP/1.1\r\nHost: localhost\r\nrange: bytes=6-\r\nConnection: close\r\n\r\n",
        child_log.display()
    ));
    assert!(response.starts_with("HTTP/1.1 206"), "{response}");
    assert!(
        response.contains("Content-Range: bytes 6-14/15\r\n"),
        "{response}"
    );
    assert!(response.contains("Content-Length: 9\r\n"), "{response}");
    assert_eq!(body_of(&response), "log text\n");
}

/// A readable range request for the Pass log in `root_with_logs`, whose text is `log`.
fn readable_range_response(log: &str, range: &str) -> String {
    let (root, _, pass_log, _) = root_with_logs();
    fs::write(&pass_log, log).unwrap();
    let dashboard = Dashboard::start(&root, &["--listen", "127.0.0.1:0"]);
    dashboard.request(&format!(
        "GET /log{} HTTP/1.1\r\nHost: localhost\r\nlog-view: readable\r\nRange: {range}\r\nConnection: close\r\n\r\n",
        pass_log.display()
    ))
}

#[test]
fn a_readable_offset_range_answers_the_rows_of_its_whole_lines() {
    let before = format!(
        "{}\n",
        serde_json::json!({"type":"result","subtype":"success"})
    );
    let first = format!(
        "{}\n",
        serde_json::json!({"type":"assistant","message":{"content":[{"type":"text","text":"on it"}]}})
    );
    let second = format!(
        "{}\n",
        serde_json::json!({"type":"system","subtype":"init","model":"opus"})
    );
    let partial = "{\"type\":\"assis";
    let log = format!("{before}{first}{second}{partial}");
    let start = before.len();
    let end = start + first.len() + second.len() - 1;
    let response = readable_range_response(&log, &format!("bytes={start}-"));
    assert!(response.starts_with("HTTP/1.1 206"), "{response}");
    assert!(
        response.contains(&format!(
            "Content-Range: bytes {start}-{end}/{}\r\n",
            log.len()
        )),
        "{response}"
    );
    assert!(
        response.contains("Content-Type: text/html; charset=utf-8\r\n"),
        "{response}"
    );
    assert_eq!(
        body_of(&response),
        "<li data-kind=\"speech\">on it</li>\n<li data-kind=\"system\">system init · opus</li>\n"
    );
}

#[test]
fn a_readable_suffix_range_starts_at_the_next_whole_line() {
    let cut = "{\"type\":\"system\",\"subtype\":\"init\",\"model\":\"opus\"}\n";
    let first = format!(
        "{}\n",
        serde_json::json!({"type":"assistant","message":{"content":[{"type":"text","text":"one"}]}})
    );
    let second = format!(
        "{}\n",
        serde_json::json!({"type":"assistant","message":{"content":[{"type":"text","text":"two"}]}})
    );
    let partial = "{\"type\":\"assis";
    let log = format!("{cut}{first}{second}{partial}");
    // The suffix begins 5 bytes before the end of the first line, so that line is dropped.
    let suffix = log.len() - (cut.len() - 5);
    let start = cut.len();
    let end = start + first.len() + second.len() - 1;
    let response = readable_range_response(&log, &format!("bytes=-{suffix}"));
    assert!(response.starts_with("HTTP/1.1 206"), "{response}");
    assert!(
        response.contains(&format!(
            "Content-Range: bytes {start}-{end}/{}\r\n",
            log.len()
        )),
        "{response}"
    );
    assert_eq!(
        body_of(&response),
        "<li data-kind=\"speech\">one</li>\n<li data-kind=\"speech\">two</li>\n",
        "{response}"
    );
}

#[test]
fn a_readable_suffix_range_longer_than_the_log_keeps_its_first_line() {
    let first = format!(
        "{}\n",
        serde_json::json!({"type":"assistant","message":{"content":[{"type":"text","text":"one"}]}})
    );
    let second = format!(
        "{}\n",
        serde_json::json!({"type":"assistant","message":{"content":[{"type":"text","text":"two"}]}})
    );
    let partial = "{\"type\":\"assis";
    let log = format!("{first}{second}{partial}");
    let end = first.len() + second.len() - 1;
    let response = readable_range_response(&log, "bytes=-65536");
    assert!(response.starts_with("HTTP/1.1 206"), "{response}");
    assert!(
        response.contains(&format!("Content-Range: bytes 0-{end}/{}\r\n", log.len())),
        "{response}"
    );
    assert_eq!(
        body_of(&response),
        "<li data-kind=\"speech\">one</li>\n<li data-kind=\"speech\">two</li>\n",
        "{response}"
    );
}

#[test]
fn a_readable_range_holding_no_whole_line_or_starting_past_the_length_is_not_satisfiable() {
    let log = "first line\nunfinished";
    let length = log.len();
    let after_newline = "first line\n".len();
    for range in [
        format!("bytes={after_newline}-"),
        format!("bytes=-{}", length - after_newline + 3),
        format!("bytes=-{}", length - after_newline),
        format!("bytes={length}-"),
        format!("bytes={}-", length + 10),
    ] {
        let response = readable_range_response(log, &range);
        assert!(response.starts_with("HTTP/1.1 416"), "{range}: {response}");
        assert!(
            response.contains(&format!("Content-Range: bytes */{length}\r\n")),
            "{range}: {response}"
        );
        assert_eq!(body_of(&response), "", "{range}: {response}");
    }
}

#[test]
fn a_readable_request_without_an_understood_range_is_answered_as_a_plain_one() {
    let log = "first line\nsecond line\n";
    for range in ["bytes=0-10", "bytes=-0", "lines=0-", "bytes=0-1,3-4"] {
        let response = readable_range_response(log, range);
        assert!(response.starts_with("HTTP/1.1 200"), "{range}: {response}");
        assert!(
            response.contains("Content-Type: text/plain; charset=utf-8\r\n"),
            "{range}: {response}"
        );
        assert!(!response.contains("Content-Range"), "{range}: {response}");
        assert_eq!(body_of(&response), log, "{range}: {response}");
    }
}

/// A request for the Pass log in `root_with_logs`, whose text is `log`, with `headers` added.
fn pass_log_response_with(log: &str, headers: &str) -> String {
    let (root, _, pass_log, _) = root_with_logs();
    fs::write(&pass_log, log).unwrap();
    let dashboard = Dashboard::start(&root, &["--listen", "127.0.0.1:0"]);
    dashboard.request(&format!(
        "GET /log{} HTTP/1.1\r\nHost: localhost\r\n{headers}Connection: close\r\n\r\n",
        pass_log.display()
    ))
}

#[test]
fn a_log_view_other_than_readable_leaves_the_range_raw() {
    let json = serde_json::json!({"type":"assistant","message":{"content":[{"type":"text","text":"on it"}]}});
    let log = format!("{json}\n");
    let response = pass_log_response_with(&log, "Log-View: raw\r\nRange: bytes=0-\r\n");
    assert!(response.starts_with("HTTP/1.1 206"), "{response}");
    assert!(
        response.contains("Content-Type: text/plain; charset=utf-8\r\n"),
        "{response}"
    );
    assert!(!response.contains("<li"), "{response}");
    assert_eq!(body_of(&response), log, "{response}");
}

#[test]
fn a_readable_request_with_no_range_answers_the_raw_file_as_written() {
    let json = serde_json::json!({"type":"assistant","message":{"content":[{"type":"text","text":"on it"}]}});
    let log = format!("{json}\n");
    let response = pass_log_response_with(&log, "Log-View: readable\r\n");
    assert!(response.starts_with("HTTP/1.1 200"), "{response}");
    assert!(!response.contains("Content-Range"), "{response}");
    assert!(!response.contains("<li"), "{response}");
    assert_eq!(body_of(&response), log, "{response}");
}

#[test]
fn a_ranged_answer_varies_on_log_view() {
    let log = "first line\nsecond line\n";
    let readable = readable_range_response(log, "bytes=0-");
    assert!(readable.starts_with("HTTP/1.1 206"), "{readable}");
    assert!(readable.contains("Vary: Log-View\r\n"), "{readable}");
    let raw = pass_log_response_with(log, "Range: bytes=0-\r\n");
    assert!(raw.starts_with("HTTP/1.1 206"), "{raw}");
    assert!(raw.contains("Vary: Log-View\r\n"), "{raw}");
    let past = readable_range_response(log, "bytes=99-");
    assert!(past.starts_with("HTTP/1.1 416"), "{past}");
    assert!(past.contains("Vary: Log-View\r\n"), "{past}");
    let whole = pass_log_response_with(log, "");
    assert!(!whole.contains("Vary"), "{whole}");
}

#[test]
fn a_readable_request_for_a_log_no_event_names_is_not_found() {
    let (root, child_log, _, _) = root_with_logs();
    let dashboard = Dashboard::start(&root, &["--listen", "127.0.0.1:0"]);
    let response = dashboard.request(&format!(
        "GET /log{}.other HTTP/1.1\r\nHost: localhost\r\nlog-view: readable\r\nRange: bytes=0-\r\nConnection: close\r\n\r\n",
        child_log.display()
    ));
    assert!(response.starts_with("HTTP/1.1 404"), "{response}");
}

#[test]
fn a_readable_range_escapes_its_rows_and_shows_non_json_lines_as_written() {
    let json = serde_json::json!({"type":"assistant","message":{"content":[{"type":"text","text":"<script>&"}]}});
    let response = readable_range_response(&format!("{json}\nnot <json>\n"), "bytes=0-");
    assert_eq!(
        body_of(&response),
        "<li data-kind=\"speech\">&lt;script&gt;&amp;</li>\n<li data-kind=\"written\">not &lt;json&gt;</li>\n",
        "{response}"
    );
    let response = readable_range_response("plain <b>\nmore\n", "bytes=0-");
    assert!(response.starts_with("HTTP/1.1 206"), "{response}");
    assert_eq!(
        body_of(&response),
        "<li data-kind=\"written\">plain &lt;b&gt;</li>\n<li data-kind=\"written\">more</li>\n",
        "{response}"
    );
}

#[test]
fn a_range_starting_at_the_length_is_not_satisfiable() {
    let (root, child_log, _, _) = root_with_logs();
    let dashboard = Dashboard::start(&root, &["--listen", "127.0.0.1:0"]);
    let response = dashboard.request(&format!(
        "GET /log{} HTTP/1.1\nHost: localhost\nRANGE: bytes=15-\nConnection: close\n\n",
        child_log.display()
    ));
    assert!(response.starts_with("HTTP/1.1 416"), "{response}");
    assert!(
        response.contains("Content-Range: bytes */15\r\n"),
        "{response}"
    );
    assert_eq!(body_of(&response), "");
}

#[test]
fn a_range_starting_past_the_length_is_not_satisfiable() {
    let (root, child_log, _, _) = root_with_logs();
    let dashboard = Dashboard::start(&root, &["--listen", "127.0.0.1:0"]);
    let response = dashboard.request(&format!(
        "GET /log{} HTTP/1.1\r\nHost: localhost\r\nRange: bytes=9999-\r\nConnection: close\r\n\r\n",
        child_log.display()
    ));
    assert!(response.starts_with("HTTP/1.1 416"), "{response}");
    assert!(
        response.contains("Content-Range: bytes */15\r\n"),
        "{response}"
    );
}

#[test]
fn a_range_start_too_large_for_u64_is_not_satisfiable() {
    let (root, child_log, _, _) = root_with_logs();
    let dashboard = Dashboard::start(&root, &["--listen", "127.0.0.1:0"]);
    let response = dashboard.request(&format!(
        "GET /log{} HTTP/1.1\r\nHost: localhost\r\nRange: bytes=99999999999999999999-\r\nConnection: close\r\n\r\n",
        child_log.display()
    ));
    assert!(response.starts_with("HTTP/1.1 416"), "{response}");
    assert!(
        response.contains("Content-Range: bytes */15\r\n"),
        "{response}"
    );
}

#[test]
fn the_range_unit_is_matched_without_regard_to_case() {
    let (root, child_log, _, _) = root_with_logs();
    let dashboard = Dashboard::start(&root, &["--listen", "127.0.0.1:0"]);
    let response = dashboard.request(&format!(
        "GET /log{} HTTP/1.1\r\nHost: localhost\r\nRange: Bytes=6-\r\nConnection: close\r\n\r\n",
        child_log.display()
    ));
    assert!(response.starts_with("HTTP/1.1 206"), "{response}");
    assert!(
        response.contains("Content-Range: bytes 6-14/15\r\n"),
        "{response}"
    );
    assert_eq!(body_of(&response), "log text\n");
}

#[test]
fn a_range_line_after_the_end_of_the_head_is_not_a_header() {
    let (root, child_log, _, _) = root_with_logs();
    let dashboard = Dashboard::start(&root, &["--listen", "127.0.0.1:0"]);
    let response = dashboard.request(&format!(
        "GET /log{} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\nRange: bytes=6-\r\n\r\n",
        child_log.display()
    ));
    assert!(response.starts_with("HTTP/1.1 200"), "{response}");
    assert!(!response.contains("Content-Range"), "{response}");
    assert_eq!(body_of(&response), "child log text\n");
}

#[test]
fn a_range_of_zero_onward_on_an_empty_log_is_not_satisfiable() {
    let (root, child_log, _, _) = root_with_logs();
    fs::write(&child_log, "").unwrap();
    let dashboard = Dashboard::start(&root, &["--listen", "127.0.0.1:0"]);
    let response = dashboard.request(&format!(
        "GET /log{} HTTP/1.1\r\nHost: localhost\r\nRange: bytes=0-\r\nConnection: close\r\n\r\n",
        child_log.display()
    ));
    assert!(response.starts_with("HTTP/1.1 416"), "{response}");
    assert!(
        response.contains("Content-Range: bytes */0\r\n"),
        "{response}"
    );
}

#[test]
fn a_suffix_range_answers_the_last_bytes_as_partial_content() {
    let (root, child_log, _, _) = root_with_logs();
    let dashboard = Dashboard::start(&root, &["--listen", "127.0.0.1:0"]);
    let response = dashboard.request(&format!(
        "GET /log{} HTTP/1.1\r\nHost: localhost\r\nRange: bytes=-5\r\nConnection: close\r\n\r\n",
        child_log.display()
    ));
    assert!(response.starts_with("HTTP/1.1 206"), "{response}");
    assert!(
        response.contains("Content-Range: bytes 10-14/15\r\n"),
        "{response}"
    );
    assert!(response.contains("Content-Length: 5\r\n"), "{response}");
    assert_eq!(body_of(&response), "text\n");
}

#[test]
fn a_suffix_range_longer_than_the_log_answers_the_whole_log_as_partial_content() {
    let (root, child_log, _, _) = root_with_logs();
    let dashboard = Dashboard::start(&root, &["--listen", "127.0.0.1:0"]);
    let response = dashboard.request(&format!(
        "GET /log{} HTTP/1.1\r\nHost: localhost\r\nRange: bytes=-9999\r\nConnection: close\r\n\r\n",
        child_log.display()
    ));
    assert!(response.starts_with("HTTP/1.1 206"), "{response}");
    assert!(
        response.contains("Content-Range: bytes 0-14/15\r\n"),
        "{response}"
    );
    assert_eq!(body_of(&response), "child log text\n");
}

#[test]
fn a_suffix_range_on_an_empty_log_is_not_satisfiable() {
    let (root, child_log, _, _) = root_with_logs();
    fs::write(&child_log, "").unwrap();
    let dashboard = Dashboard::start(&root, &["--listen", "127.0.0.1:0"]);
    let response = dashboard.request(&format!(
        "GET /log{} HTTP/1.1\r\nHost: localhost\r\nRange: bytes=-5\r\nConnection: close\r\n\r\n",
        child_log.display()
    ));
    assert!(response.starts_with("HTTP/1.1 416"), "{response}");
    assert!(
        response.contains("Content-Range: bytes */0\r\n"),
        "{response}"
    );
}

#[test]
fn a_range_form_not_understood_is_ignored_and_the_whole_log_served() {
    let (root, child_log, _, _) = root_with_logs();
    let dashboard = Dashboard::start(&root, &["--listen", "127.0.0.1:0"]);
    for value in [
        "bytes=0-4",
        "bytes=0-,5-",
        "items=0-",
        "bytes=abc-",
        "bytes=-0",
        "bytes=-",
        "bytes=",
    ] {
        let response = dashboard.request(&format!(
            "GET /log{} HTTP/1.1\r\nHost: localhost\r\nRange: {value}\r\nConnection: close\r\n\r\n",
            child_log.display()
        ));
        assert!(response.starts_with("HTTP/1.1 200"), "{value}: {response}");
        assert!(!response.contains("Content-Range"), "{value}: {response}");
        assert_eq!(body_of(&response), "child log text\n", "{value}");
    }
}

#[test]
fn a_range_on_a_path_no_event_names_is_still_refused() {
    let (root, _, _, secret) = root_with_logs();
    let dashboard = Dashboard::start(&root, &["--listen", "127.0.0.1:0"]);
    for value in ["bytes=0-", "bytes=-5"] {
        let response = dashboard.request(&format!(
            "GET /log{} HTTP/1.1\r\nHost: localhost\r\nRange: {value}\r\nConnection: close\r\n\r\n",
            secret.display()
        ));
        assert!(response.starts_with("HTTP/1.1 404"), "{value}: {response}");
        assert!(!response.contains("secret text"), "{value}: {response}");
    }
}

#[test]
fn a_head_request_with_a_range_answers_the_headers_without_the_body() {
    let (root, child_log, _, _) = root_with_logs();
    let dashboard = Dashboard::start(&root, &["--listen", "127.0.0.1:0"]);
    let response = dashboard.request(&format!(
        "HEAD /log{} HTTP/1.1\r\nHost: localhost\r\nRange: bytes=6-\r\nConnection: close\r\n\r\n",
        child_log.display()
    ));
    assert!(response.starts_with("HTTP/1.1 206"), "{response}");
    assert!(
        response.contains("Content-Range: bytes 6-14/15\r\n"),
        "{response}"
    );
    assert!(response.contains("Content-Length: 9\r\n"), "{response}");
    assert_eq!(body_of(&response), "");
}

#[test]
fn a_pass_log_the_database_names_is_served() {
    let (root, _, pass_log, _) = root_with_logs();
    let dashboard = Dashboard::start(&root, &["--listen", "127.0.0.1:0"]);
    let response = dashboard.get(&format!("/log{}", pass_log.display()));
    assert!(response.starts_with("HTTP/1.1 200"), "{response}");
    assert_eq!(body_of(&response), "pass log text\n");
}

#[test]
fn a_file_the_database_does_not_name_is_refused() {
    let (root, child_log, _, secret) = root_with_logs();
    let dashboard = Dashboard::start(&root, &["--listen", "127.0.0.1:0"]);
    let response = dashboard.get(&format!("/log{}", secret.display()));
    assert!(response.starts_with("HTTP/1.1 404"), "{response}");
    assert!(!response.contains("secret text"), "{response}");
    let named = format!("/log{}", child_log.display());
    for prefix in [&named[..named.len() - 1], "/log", "/log/"] {
        let response = dashboard.get(prefix);
        assert!(response.starts_with("HTTP/1.1 404"), "{prefix}: {response}");
    }
}

#[test]
fn a_malformed_event_row_does_not_stop_the_named_logs_being_served() {
    let (root, child_log, _, _) = root_with_logs();
    let db = rusqlite::Connection::open(root.join("katabatic.db")).unwrap();
    db.execute(
        "INSERT INTO events (id, at, kind, event) \
         VALUES ('broken', '2026-01-02T04:00:00Z', 'x', 'not json')",
        [],
    )
    .unwrap();
    drop(db);
    let dashboard = Dashboard::start(&root, &["--listen", "127.0.0.1:0"]);
    let response = dashboard.get(&format!("/log{}", child_log.display()));
    assert!(response.starts_with("HTTP/1.1 200"), "{response}");
    assert_eq!(body_of(&response), "child log text\n");
}

/// A State root whose database names a Box build's output and a sweep's kept output, with no
/// Events files. Returns the root and the two files.
fn root_with_event_outputs() -> (PathBuf, PathBuf, PathBuf) {
    let root = scratch("logs-outputs");
    let (build, sweep) = (root.join("build-output.log"), root.join("sweep-output.log"));
    fs::write(&build, "build output\n").unwrap();
    fs::write(&sweep, "sweep output\n").unwrap();
    seed_events(
        &root,
        &[
            (
                "2026-01-02T03:00:00Z",
                Event::BoxBuilt {
                    project: "demo".into(),
                    result: "failed".into(),
                    output: build.to_str().unwrap().into(),
                    seconds: 3,
                },
            ),
            (
                "2026-01-02T03:01:00Z",
                Event::SweepFailed {
                    project: "demo".into(),
                    output: Some(sweep.to_str().unwrap().into()),
                },
            ),
        ],
    );
    (root, build, sweep)
}

#[test]
fn an_event_output_the_database_names_is_served_with_byte_ranges() {
    let (root, build, sweep) = root_with_event_outputs();
    let dashboard = Dashboard::start(&root, &["--listen", "127.0.0.1:0"]);
    for (file, text) in [(&build, "build output\n"), (&sweep, "sweep output\n")] {
        let response = dashboard.get(&format!("/log{}", file.display()));
        assert!(response.starts_with("HTTP/1.1 200"), "{response}");
        assert_eq!(body_of(&response), text);
        let response = dashboard.request(&format!(
            "GET /log{} HTTP/1.1\r\nHost: localhost\r\nRange: bytes=-7\r\nConnection: close\r\n\r\n",
            file.display()
        ));
        assert!(response.starts_with("HTTP/1.1 206"), "{response}");
        assert_eq!(body_of(&response), &text[text.len() - 7..]);
    }
}

#[test]
fn a_named_log_that_log_removal_deleted_is_pruned_with_only_the_database() {
    let root = scratch("pruned-by-database");
    let log = root.join("katabatic-child-1-0.log");
    fs::write(&log, "child log text\n").unwrap();
    seed_events(
        &root,
        &[(
            "2000-01-01T00:00:00Z",
            child_started_with_log("demo", 1, log.to_str().unwrap()),
        )],
    );
    fs::remove_file(&log).unwrap();
    status::write(&root, fixed_status_time(), &status_with_removal(Some(1))).unwrap();
    let dashboard = Dashboard::start(&root, &["--listen", "127.0.0.1:0"]);
    let child = api_json(&dashboard, &format!("/api/v0/children/{}", child_id_of(1)));
    assert_eq!(child["logs"]["child"]["state"], "pruned");
    let response = dashboard.get(&format!("/log{}", log.display()));
    assert!(response.starts_with("HTTP/1.1 404"), "{response}");
}
#[test]
fn a_traversal_from_a_named_path_is_refused() {
    let (root, child_log, _, _) = root_with_logs();
    let dashboard = Dashboard::start(&root, &["--listen", "127.0.0.1:0"]);
    let named = format!("/log{}", child_log.display());
    for path in [
        format!("{named}/../secret.log"),
        format!("{named}/%2e%2e/secret.log"),
        format!("{named}/..%2fsecret.log"),
        format!("{}/../secret.log", named.rsplit_once('/').unwrap().0),
        format!(
            "{}/%2e%2e/demo/secret.log",
            named.rsplit_once('/').unwrap().0
        ),
        format!(
            "{}/./katabatic-child-1-0.log",
            named.rsplit_once('/').unwrap().0
        ),
        format!("{named}/"),
        format!("{named}%00"),
        format!("{named}%2F"),
        named.replace("katabatic-child", "katabatic%2Dchild"),
        named.replacen("/log/", "/log//", 1),
    ] {
        let response = dashboard.get(&path);
        assert!(response.starts_with("HTTP/1.1 404"), "{path}: {response}");
        assert!(!response.contains("secret text"), "{path}: {response}");
        assert!(!response.contains("child log text"), "{path}: {response}");
    }
}

/// The raw bytes `raw` is answered with.
fn raw_bytes(dashboard: &Dashboard, raw: &str) -> Vec<u8> {
    let mut stream = TcpStream::connect(&dashboard.serving).unwrap();
    stream.write_all(raw.as_bytes()).unwrap();
    let mut response = Vec::new();
    stream.read_to_end(&mut response).unwrap();
    response
}

#[test]
fn a_log_is_served_byte_for_byte_and_head_sends_no_body() {
    let (root, child_log, _, _) = root_with_logs();
    let bytes: &[u8] = b"caf\xe9 \xff\xfe\nnext\n";
    fs::write(&child_log, bytes).unwrap();
    let dashboard = Dashboard::start(&root, &["--listen", "127.0.0.1:0"]);
    let target = format!("/log{}", child_log.display());
    let get = raw_bytes(
        &dashboard,
        &format!("GET {target} HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n"),
    );
    let split = get.windows(4).position(|w| w == b"\r\n\r\n").unwrap() + 4;
    assert_eq!(&get[split..], bytes);
    let head = String::from_utf8_lossy(&get[..split]).into_owned();
    assert!(
        head.contains(&format!("Content-Length: {}", bytes.len())),
        "{head}"
    );
    assert!(head.contains("X-Content-Type-Options: nosniff"), "{head}");
    let head_only = raw_bytes(
        &dashboard,
        &format!("HEAD {target} HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n"),
    );
    assert!(head_only.starts_with(b"HTTP/1.1 200"));
    assert!(head_only.ends_with(b"\r\n\r\n"), "{head_only:?}");
    assert!(
        String::from_utf8_lossy(&head_only).contains(&format!("Content-Length: {}", bytes.len()))
    );
}

#[test]
fn a_named_path_that_is_not_a_regular_file_is_refused() {
    let (root, child_log, _, _) = root_with_logs();
    fs::remove_file(&child_log).unwrap();
    fs::create_dir(&child_log).unwrap();
    let dashboard = Dashboard::start(&root, &["--listen", "127.0.0.1:0"]);
    let response = dashboard.get(&format!("/log{}", child_log.display()));
    assert!(response.starts_with("HTTP/1.1 404"), "{response}");
    fs::remove_dir(&child_log).unwrap();
    let response = dashboard.get(&format!("/log{}", child_log.display()));
    assert!(response.starts_with("HTTP/1.1 404"), "{response}");
}

#[test]
fn a_named_fifo_is_refused_rather_than_blocking_the_connection() {
    let (root, child_log, _, _) = root_with_logs();
    fs::remove_file(&child_log).unwrap();
    let made = Command::new("mkfifo").arg(&child_log).status().unwrap();
    assert!(made.success());
    let dashboard = Dashboard::start(&root, &["--listen", "127.0.0.1:0"]);
    let mut stream = TcpStream::connect(&dashboard.serving).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    let raw = format!(
        "GET /log{} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n",
        child_log.display()
    );
    stream.write_all(raw.as_bytes()).unwrap();
    let mut response = String::new();
    stream.read_to_string(&mut response).unwrap();
    assert!(response.starts_with("HTTP/1.1 404"), "{response}");
}

#[test]
fn a_named_path_is_served_by_its_encoded_form() {
    let root = scratch("logs-encoded");
    let dir = root.join("odd dir");
    fs::create_dir_all(&dir).unwrap();
    let log = dir.join("a&b%c.log");
    fs::write(&log, "odd name\n").unwrap();
    seed_events(
        &root,
        &[(
            "2026-01-02T03:00:00Z",
            child_started_with_log("demo", 1, log.to_str().unwrap()),
        )],
    );
    let dashboard = Dashboard::start(&root, &["--listen", "127.0.0.1:0"]);
    let encoded = format!("/log{}/odd%20dir/a%26b%25c.log", root.display());
    let response = dashboard.get(&encoded);
    assert_eq!(body_of(&response), "odd name\n", "{response}");
    let child = api_json(&dashboard, &format!("/api/v0/children/{}", child_id_of(1)));
    assert_eq!(child["logs"]["child"]["address"], encoded);
}
/// The state the Child resource gives a log of Child 1, whose events at `at` name an absent
/// Child log and an absent Pass log: the Child log for `tab` 0, Pass log `tab` otherwise.
/// `status` is what the writer writes, or none for no file.
fn absent_log_state(at: &str, status: Option<&Status>, tab: usize) -> String {
    let root = scratch("absent-logs");
    seed_events(
        &root,
        &[
            (at, child_started_with_log("demo", 1, "/gone/child.log")),
            (at, box_started_event("demo", 1, "/gone/pass.log")),
        ],
    );
    if let Some(status) = status {
        status::write(&root, fixed_status_time(), status).unwrap();
    }
    let dashboard = Dashboard::start(&root, &["--listen", "127.0.0.1:0"]);
    let child = api_json(&dashboard, &format!("/api/v0/children/{}", child_id_of(1)));
    let log = match tab {
        0 => &child["logs"]["child"],
        pass => &child["logs"]["passes"][pass - 1],
    };
    log["state"].as_str().unwrap().to_string()
}

/// A Status whose Katabatic removes logs after `days`, or never when `None`.
fn status_with_removal(days: Option<u64>) -> Status {
    let mut status = status_with(1, idle_slots(1));
    status.katabatic.log_removal = days.map(|days| LogRemoval { days });
    status
}

#[test]
fn an_absent_child_log_is_pruned_when_removal_is_enabled_and_the_event_is_old() {
    let at = "2000-01-01T00:00:00Z";
    assert_eq!(
        absent_log_state(at, Some(&status_with_removal(Some(1))), 0),
        "pruned"
    );
}

#[test]
fn an_absent_log_is_missing_when_removal_is_disabled() {
    let state = absent_log_state("2000-01-01T00:00:00Z", Some(&status_with_removal(None)), 0);
    assert_eq!(state, "missing");
}

#[test]
fn an_absent_log_is_missing_when_the_event_is_not_old_enough() {
    let state = absent_log_state(
        "2999-01-01T00:00:00Z",
        Some(&status_with_removal(Some(1))),
        0,
    );
    assert_eq!(state, "missing");
}

#[test]
fn an_absent_pass_log_is_missing_even_when_removal_is_enabled_and_the_event_is_old() {
    let state = absent_log_state(
        "2000-01-01T00:00:00Z",
        Some(&status_with_removal(Some(1))),
        1,
    );
    assert_eq!(state, "missing");
}

#[test]
fn an_absent_log_is_missing_when_there_is_no_status_file() {
    assert_eq!(absent_log_state("2000-01-01T00:00:00Z", None, 0), "missing");
}
/// `YYYY-MM-DDTHH:MM:SSZ` for `seconds` since the Unix epoch.
fn rfc3339_utc(seconds: u64) -> String {
    let days = i64::try_from(seconds / 86_400).unwrap();
    let rest = seconds % 86_400;
    // Civil date from days since 1970-01-01, counting March as the first month.
    let shifted = days + 719_468;
    let era = shifted.div_euclid(146_097);
    let day_of_era = shifted.rem_euclid(146_097);
    let year_of_era =
        (day_of_era - day_of_era / 1_460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let month_index = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * month_index + 2) / 5 + 1;
    let month = if month_index < 10 {
        month_index + 3
    } else {
        month_index - 9
    };
    let year = year_of_era + era * 400 + i64::from(month <= 2);
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}Z",
        rest / 3_600,
        rest % 3_600 / 60,
        rest % 60
    )
}

#[test]
fn an_absent_log_is_pruned_only_once_the_event_is_older_than_the_removal_days() {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs();
    let status = status_with_removal(Some(1));
    let just_inside = absent_log_state(&rfc3339_utc(now - 86_400 + 120), Some(&status), 0);
    assert_eq!(just_inside, "missing");
    let just_outside = absent_log_state(&rfc3339_utc(now - 86_400 - 120), Some(&status), 0);
    assert_eq!(just_outside, "pruned");
}
#[test]
fn an_asked_to_stop_event_of_a_restarted_number_keeps_the_log_missing_not_pruned() {
    let root = scratch("asked-to-stop-restarted");
    seed_events(
        &root,
        &[
            (
                "2000-01-01T00:00:00Z",
                child_started_with_log("demo", 1, "/gone/child.log"),
            ),
            (
                "2000-01-02T00:00:00Z",
                with_child_id(
                    child_started_with_log("demo", 1, "/gone/other.log"),
                    "01945f2c-0000-7000-8000-0000000000a1",
                ),
            ),
            (
                "2999-01-01T00:00:00Z",
                Event::LeftoverChildAskedToStop {
                    project: "demo".into(),
                    slot: 0,
                    child: 1,
                    child_id: Some(child_id_of(1)),
                    child_log: "/gone/child.log".into(),
                    issue: None,
                },
            ),
        ],
    );
    status::write(&root, fixed_status_time(), &status_with_removal(Some(1))).unwrap();
    let dashboard = Dashboard::start(&root, &["--listen", "127.0.0.1:0"]);
    let child = api_json(&dashboard, &format!("/api/v0/children/{}", child_id_of(1)));
    assert_eq!(child["logs"]["child"]["state"], "missing");
    assert_eq!(child["result"], serde_json::Value::Null, "{child}");
}
#[test]
fn an_asked_to_stop_freshens_the_log_time_of_a_child_started_long_ago() {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs();
    let root = scratch("asked-to-stop-recently");
    seed_events(
        &root,
        &[
            (
                "2000-01-01T00:00:00Z".to_string(),
                child_started_with_log("demo", 1, "/gone/child.log"),
            ),
            (
                rfc3339_utc(now - 60),
                Event::LeftoverChildAskedToStop {
                    project: "demo".into(),
                    slot: 0,
                    child: 1,
                    child_id: Some(child_id_of(1)),
                    child_log: "/gone/child.log".into(),
                    issue: None,
                },
            ),
        ],
    );
    status::write(&root, fixed_status_time(), &status_with_removal(Some(1))).unwrap();
    let dashboard = Dashboard::start(&root, &["--listen", "127.0.0.1:0"]);
    let child = api_json(&dashboard, &format!("/api/v0/children/{}", child_id_of(1)));
    assert_eq!(child["logs"]["child"]["state"], "missing");
}
/// A description like the fixture's, naming `listen` as the Dashboard's address.
fn description_listening_on(label: &str, listen: &str) -> PathBuf {
    let fixture = fs::read_to_string(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/fixtures/description.json"
    ))
    .unwrap();
    let original = "\"listenAddress\": \"127.0.0.1:8098\"";
    assert!(fixture.contains(original));
    let path = scratch(label).join("description.json");
    fs::write(
        &path,
        fixture.replace(original, &format!("\"listenAddress\": \"{listen}\"")),
    )
    .unwrap();
    path
}

fn free_loopback_address() -> String {
    let [address] = free_loopback_addresses();
    address
}

/// `N` distinct free addresses: all are bound before any is released, so none repeats.
fn free_loopback_addresses<const N: usize>() -> [String; N] {
    let held: Vec<_> = (0..N)
        .map(|_| std::net::TcpListener::bind("127.0.0.1:0").unwrap())
        .collect();
    let addresses: Vec<String> = held
        .iter()
        .map(|listener| listener.local_addr().unwrap().to_string())
        .collect();
    addresses.try_into().unwrap()
}

#[test]
fn a_description_supplies_the_listen_address() {
    let listen = free_loopback_address();
    let description = description_listening_on("described", &listen);
    let dashboard = Dashboard::start(
        &scratch("described-root"),
        &["--description", description.to_str().unwrap()],
    );
    assert_eq!(dashboard.serving, listen);
    let response = dashboard.get("/");
    assert!(response.starts_with("HTTP/1.1 200"), "{response}");
}

#[test]
fn an_explicit_listen_beats_the_description() {
    let described = free_loopback_address();
    let description = description_listening_on("beaten", &described);
    let dashboard = Dashboard::start(
        &scratch("beaten-root"),
        &[
            "--listen",
            "127.0.0.1:0",
            "--description",
            description.to_str().unwrap(),
        ],
    );
    assert_ne!(dashboard.serving, described);
    assert!(dashboard.serving.starts_with("127.0.0.1:"));
}

fn refused(args: &[&str]) -> (Option<i32>, String) {
    let output = Command::new(env!("CARGO_BIN_EXE_katabatic-dashboard"))
        .arg("--state-root")
        .arg(scratch("refused-root"))
        .args(args)
        .output()
        .unwrap();
    (
        output.status.code(),
        String::from_utf8(output.stderr).unwrap(),
    )
}

#[test]
fn an_unreadable_description_exits_1_even_with_a_listen_address() {
    let missing = scratch("unreadable").join("description.json");
    for extra in [&[][..], &["--listen", "127.0.0.1:0"][..]] {
        let mut args = vec!["--description", missing.to_str().unwrap()];
        args.extend(extra);
        let (code, stderr) = refused(&args);
        assert_eq!(code, Some(1), "{stderr}");
        assert!(stderr.starts_with("katabatic-dashboard: "), "{stderr}");
        assert!(
            stderr.contains("description.json") || stderr.contains("unreadable"),
            "{stderr}"
        );
    }
}

#[test]
fn a_malformed_listen_address_in_the_description_is_refused_naming_the_setting() {
    let description = description_listening_on("malformed", "nonsense");
    let (code, stderr) = refused(&["--description", description.to_str().unwrap()]);
    assert_eq!(code, Some(1), "{stderr}");
    assert!(stderr.contains("dashboard.listenAddress"), "{stderr}");
}

/// A description like the fixture's, with the Dashboard's actions settings and address as given.
fn description_with_actions(label: &str, listen: &str, enable: bool, proxy: bool) -> PathBuf {
    let path = description_listening_on(label, listen);
    let text = fs::read_to_string(&path).unwrap();
    let original = "\"behindAuthenticatingProxy\": true,\n        \"enable\": true";
    assert!(text.contains(original));
    fs::write(
        &path,
        text.replace(
            original,
            &format!("\"behindAuthenticatingProxy\": {proxy},\n        \"enable\": {enable}"),
        ),
    )
    .unwrap();
    path
}

#[test]
fn actions_at_a_non_loopback_address_without_a_proxy_are_refused_saying_why() {
    let description = description_with_actions("actions-open", "0.0.0.0:0", true, false);
    let (code, stderr) = refused(&["--description", description.to_str().unwrap()]);
    assert_eq!(code, Some(1), "{stderr}");
    assert!(stderr.contains("dashboard.actions.enable"), "{stderr}");
    assert!(
        stderr.contains("dashboard.actions.behindAuthenticatingProxy"),
        "{stderr}"
    );
    assert!(stderr.contains("unauthenticated write access"), "{stderr}");
}

#[test]
fn actions_at_a_non_loopback_address_start_behind_an_authenticating_proxy() {
    let description = description_with_actions("actions-proxied", "0.0.0.0:0", true, true);
    let dashboard = Dashboard::start(
        &scratch("actions-proxied-root"),
        &["--description", description.to_str().unwrap()],
    );
    let response = dashboard.get("/");
    assert!(response.starts_with("HTTP/1.1 200"), "{response}");
}

#[test]
fn a_non_loopback_address_starts_with_actions_off() {
    let description = description_with_actions("actions-off", "0.0.0.0:0", false, false);
    let dashboard = Dashboard::start(
        &scratch("actions-off-root"),
        &["--description", description.to_str().unwrap()],
    );
    let response = dashboard.get("/");
    assert!(response.starts_with("HTTP/1.1 200"), "{response}");
}

/// A Dashboard started through the Applied-build link, as the service starts it, its output
/// read on threads so that a wait for a line is bounded.
struct Followed {
    child: Child,
    lines: std::sync::mpsc::Receiver<String>,
    errors: std::sync::mpsc::Receiver<String>,
    seen: Vec<String>,
}

impl Followed {
    fn start(state_root: &std::path::Path, extra: &[&str]) -> Followed {
        Followed::run(
            &state_root.join("applied/bin/katabatic-dashboard"),
            state_root,
            extra,
        )
    }

    fn run(program: &std::path::Path, state_root: &std::path::Path, extra: &[&str]) -> Followed {
        let mut child = Command::new(program)
            .arg("--state-root")
            .arg(state_root)
            .args(extra)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let (sent, lines) = std::sync::mpsc::channel();
        let stdout = child.stdout.take().unwrap();
        std::thread::spawn(move || {
            for line in BufReader::new(stdout).lines().map_while(Result::ok) {
                if sent.send(line).is_err() {
                    return;
                }
            }
        });
        let (sent, errors) = std::sync::mpsc::channel();
        let stderr = child.stderr.take().unwrap();
        std::thread::spawn(move || {
            for line in BufReader::new(stderr).lines().map_while(Result::ok) {
                if sent.send(line).is_err() {
                    return;
                }
            }
        });
        Followed {
            child,
            lines,
            errors,
            seen: Vec::new(),
        }
    }

    /// The next stdout line containing `wanted`, within `within`.
    fn line_with(&mut self, wanted: &str, within: Duration) -> String {
        let deadline = Instant::now() + within;
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            match self.lines.recv_timeout(left) {
                Ok(line) if line.contains(wanted) => return line,
                Ok(line) => self.seen.push(line),
                Err(_) => panic!("no stdout line with {wanted:?}; saw {:?}", self.seen),
            }
        }
    }

    fn error_with(&mut self, wanted: &str, within: Duration) -> String {
        let deadline = Instant::now() + within;
        let mut seen = Vec::new();
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            match self.errors.recv_timeout(left) {
                Ok(line) if line.contains(wanted) => return line,
                Ok(line) => seen.push(line),
                Err(_) => panic!("no stderr line with {wanted:?}; saw {seen:?}"),
            }
        }
    }
}

impl Drop for Followed {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn get_at(address: &str) -> std::io::Result<String> {
    let mut stream = TcpStream::connect(address)?;
    stream.set_read_timeout(Some(Duration::from_secs(5)))?;
    stream.write_all(b"GET / HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n")?;
    let mut response = String::new();
    stream.read_to_string(&mut response)?;
    Ok(response)
}

/// A build directory like the Nix build's: a description whose Dashboard listens on `listen`
/// and whose link check interval is one second, and a `bin/katabatic-dashboard` that notes
/// each run in `ran` before running the program on that description; with `wrapped` false there
/// is no wrapper.
fn dashboard_build(label: &str, listen: &str, wrapped: bool) -> PathBuf {
    let description = description_listening_on(label, listen);
    let build = description.parent().unwrap().to_path_buf();
    let text = fs::read_to_string(&description).unwrap();
    let slow = "\"checkInterval\": 3\n";
    assert_eq!(text.matches(slow).count(), 1);
    fs::write(&description, text.replace(slow, "\"checkInterval\": 1\n")).unwrap();
    if wrapped {
        fs::create_dir_all(build.join("bin")).unwrap();
        let source = build.join("wrapper");
        fs::write(
            &source,
            format!(
                "#!/bin/sh\necho \"$$\" >> '{}'\nexec '{}' --description '{}' \"$@\"\n",
                build.join("ran").display(),
                env!("CARGO_BIN_EXE_katabatic-dashboard"),
                description.display()
            ),
        )
        .unwrap();
        // `install` writes the executable in its own process: a concurrent test's fork would
        // otherwise inherit our write fd, and exec of a file open for writing fails ETXTBSY.
        let installed = Command::new("install")
            .args(["-m", "755"])
            .arg(&source)
            .arg(build.join("bin/katabatic-dashboard"))
            .status()
            .unwrap();
        assert!(installed.success());
    }
    build
}

/// Points the State root's link at `build`, in one rename, as Nix does.
fn apply(state_root: &std::path::Path, build: &std::path::Path) {
    let link = state_root.join("applied");
    let staging = state_root.join("applied.new");
    let _ = fs::remove_file(&staging);
    std::os::unix::fs::symlink(build, &staging).unwrap();
    fs::rename(&staging, &link).unwrap();
}

#[test]
fn the_link_moving_replaces_the_dashboard_in_place_with_the_new_builds() {
    let listen = free_loopback_address();
    let old = dashboard_build("follow-old", &listen, true);
    let new = dashboard_build("follow-new", &listen, true);
    let root = scratch("follow-root");
    apply(&root, &old);
    let mut dashboard = Followed::start(&root, &[]);
    dashboard.line_with(&format!("serving {listen}"), Duration::from_secs(5));
    assert!(get_at(&listen).unwrap().starts_with("HTTP/1.1 200"));

    apply(&root, &new);
    let replacing = dashboard.line_with("replacing itself", Duration::from_secs(10));
    assert!(
        replacing.contains(new.canonicalize().unwrap().to_str().unwrap()),
        "{replacing}"
    );
    dashboard.line_with(&format!("serving {listen}"), Duration::from_secs(5));
    let new_ran = fs::read_to_string(new.join("ran")).unwrap();
    let old_ran = fs::read_to_string(old.join("ran")).unwrap();
    assert_eq!(new_ran.trim(), dashboard.child.id().to_string());
    assert_eq!(old_ran.trim(), dashboard.child.id().to_string());
    assert!(get_at(&listen).unwrap().starts_with("HTTP/1.1 200"));
}

#[test]
fn requests_across_the_replacement_are_all_answered_but_at_most_one() {
    use std::sync::atomic::AtomicBool;
    let listen = free_loopback_address();
    let old = dashboard_build("across-old", &listen, true);
    let new = dashboard_build("across-new", &listen, true);
    let root = scratch("across-root");
    apply(&root, &old);
    let mut dashboard = Followed::start(&root, &[]);
    dashboard.line_with("serving", Duration::from_secs(5));

    let stop = std::sync::Arc::new(AtomicBool::new(false));
    let asking = {
        let (stop, listen) = (stop.clone(), listen.clone());
        std::thread::spawn(move || {
            let (mut answered, mut failed) = (0, 0);
            while !stop.load(Ordering::Relaxed) {
                match get_at(&listen) {
                    Ok(response) if response.starts_with("HTTP/1.1 200") => answered += 1,
                    _ => failed += 1,
                }
            }
            (answered, failed)
        })
    };
    apply(&root, &new);
    dashboard.line_with("replacing itself", Duration::from_secs(10));
    dashboard.line_with("serving", Duration::from_secs(5));
    std::thread::sleep(Duration::from_millis(300));
    stop.store(true, Ordering::Relaxed);
    let (answered, failed) = asking.join().unwrap();
    assert!(answered > 10, "{answered} answered");
    assert!(failed <= 1, "{failed} failed, {answered} answered");
}

#[test]
fn a_new_build_with_another_listen_address_serves_there() {
    let [first, second] = free_loopback_addresses();
    let old = dashboard_build("moved-old", &first, true);
    let new = dashboard_build("moved-new", &second, true);
    let root = scratch("moved-root");
    apply(&root, &old);
    let mut dashboard = Followed::start(&root, &[]);
    dashboard.line_with(&format!("serving {first}"), Duration::from_secs(5));

    apply(&root, &new);
    dashboard.line_with(&format!("serving {second}"), Duration::from_secs(10));
    assert!(get_at(&second).unwrap().starts_with("HTTP/1.1 200"));
    assert!(get_at(&first).is_err(), "the old address is still open");
}

#[test]
fn an_explicit_listen_is_passed_on_to_the_new_build() {
    let [explicit, described] = free_loopback_addresses();
    let old = dashboard_build("passed-old", &described, true);
    let new = dashboard_build("passed-new", &described, true);
    let root = scratch("passed-root");
    apply(&root, &old);
    let mut dashboard = Followed::start(&root, &["--listen", &explicit]);
    dashboard.line_with(&format!("serving {explicit}"), Duration::from_secs(5));

    apply(&root, &new);
    dashboard.line_with("replacing itself", Duration::from_secs(10));
    dashboard.line_with(&format!("serving {explicit}"), Duration::from_secs(10));
    assert!(get_at(&explicit).unwrap().starts_with("HTTP/1.1 200"));
    assert!(get_at(&described).is_err(), "the described address is open");
    assert!(new.join("ran").exists());
}

#[test]
fn a_port_zero_listen_keeps_its_port_across_a_replacement() {
    let described = free_loopback_address();
    let old = dashboard_build("zero-old", &described, true);
    let new = dashboard_build("zero-new", &described, true);
    let root = scratch("zero-root");
    apply(&root, &old);
    let mut dashboard = Followed::start(&root, &["--listen", "127.0.0.1:0"]);
    let first = dashboard.line_with("serving ", Duration::from_secs(5));
    let serving = first.rsplit("serving ").next().unwrap().to_string();

    apply(&root, &new);
    dashboard.line_with("replacing itself", Duration::from_secs(10));
    dashboard.line_with(&format!("serving {serving}"), Duration::from_secs(10));
    assert!(get_at(&serving).unwrap().starts_with("HTTP/1.1 200"));
}

#[test]
fn a_listener_that_is_not_open_is_refused() {
    let (code, stderr) = refused(&["--listen", "127.0.0.1:0", "--listener", "999"]);
    assert_eq!(code, Some(1), "{stderr}");
    assert!(
        stderr.contains("cannot use the inherited listener"),
        "{stderr}"
    );
}

#[test]
fn a_listener_that_is_not_a_socket_is_refused_and_left_open() {
    // Standard error itself: were it closed on refusal, the refusal would not be seen.
    let (code, stderr) = refused(&["--listen", "127.0.0.1:0", "--listener", "2"]);
    assert_eq!(code, Some(1), "{stderr}");
    assert!(
        stderr.contains("cannot use the inherited listener"),
        "{stderr}"
    );
}

#[test]
fn a_new_build_that_cannot_run_leaves_the_old_one_serving_and_is_not_retried() {
    let listen = free_loopback_address();
    let old = dashboard_build("broken-old", &listen, true);
    let broken = dashboard_build("broken-new", &listen, false);
    let root = scratch("broken-root");
    apply(&root, &old);
    let mut dashboard = Followed::start(&root, &[]);
    dashboard.line_with("serving", Duration::from_secs(5));

    apply(&root, &broken);
    let failure = dashboard.error_with("cannot replace itself", Duration::from_secs(10));
    assert!(
        failure.contains(broken.canonicalize().unwrap().to_str().unwrap()),
        "{failure}"
    );
    assert!(get_at(&listen).unwrap().starts_with("HTTP/1.1 200"));
    // Two more checks of the link come and go without another try.
    std::thread::sleep(Duration::from_millis(2200));
    assert!(dashboard.errors.try_recv().is_err());
    assert!(get_at(&listen).unwrap().starts_with("HTTP/1.1 200"));
    assert_eq!(
        fs::read_to_string(old.join("ran")).unwrap().lines().count(),
        1
    );
}

#[test]
fn it_serves_whether_or_not_another_process_holds_the_state_root_lock() {
    let listen = free_loopback_address();
    let build = dashboard_build("locked", &listen, true);
    let root = scratch("locked-root");
    apply(&root, &build);
    let lock = katabatic::lock::acquire(&root).unwrap();
    let mut dashboard = Followed::start(&root, &[]);
    dashboard.line_with("serving", Duration::from_secs(5));
    assert!(get_at(&listen).unwrap().starts_with("HTTP/1.1 200"));
    drop(lock);
    assert!(get_at(&listen).unwrap().starts_with("HTTP/1.1 200"));
    let lock = katabatic::lock::acquire(&root).expect("the Dashboard holds no lock");
    assert!(get_at(&listen).unwrap().starts_with("HTTP/1.1 200"));
    drop(lock);
}

#[test]
fn a_dashboard_started_from_a_build_the_link_has_left_moves_on_at_once() {
    let listen = free_loopback_address();
    let stale = dashboard_build("stale-old", &listen, true);
    let current = dashboard_build("stale-new", &listen, true);
    let root = scratch("stale-root");
    apply(&root, &current);
    let mut dashboard = Followed::run(&stale.join("bin/katabatic-dashboard"), &root, &[]);
    let replacing = dashboard.line_with("replacing itself", Duration::from_secs(5));
    assert!(
        replacing.contains(current.canonicalize().unwrap().to_str().unwrap()),
        "{replacing}"
    );
    dashboard.line_with("serving", Duration::from_secs(5));
    assert!(current.join("ran").exists());
    assert!(get_at(&listen).unwrap().starts_with("HTTP/1.1 200"));
}

#[test]
fn the_method_not_allowed_page_carries_the_header_too() {
    let root = scratch("405-header");
    let dashboard = Dashboard::start(&root, &["--listen", "127.0.0.1:0"]);
    let response = dashboard
        .request("POST /projects?look=catppuccin-mocha&theme=dark HTTP/1.1\r\nHost: x\r\n\r\n");
    assert!(response.starts_with("HTTP/1.1 405"), "{response}");
    assert!(
        response.contains("<html lang=\"en\" data-theme=\"dark\" data-look=\"catppuccin-mocha\">"),
        "{response}"
    );
    assert!(response.contains("aria-label=\"Look\""), "{response}");
}

/// The page at `path` for `status` as the real writer wrote it, served beside `events`.
fn seeded_page_of_status(status: &Status, events: &[(&str, Event)], path: &str) -> String {
    let root = scratch("ledger-events");
    status::write(&root, fixed_status_time(), status).unwrap();
    seed_events(&root, events);
    page_of(&dashboard_serving(&root, path), path)
}

fn seeded_root_page_of_status(status: &Status, events: &[(&str, Event)]) -> String {
    seeded_page_of_status(status, events, "/")
}

/// A Status of one busy Child, demo #10 running work in slot 0.
fn demo_running_status() -> Status {
    Status {
        children: vec![child_status(1, "demo", 0, "work", Some("10"))],
        ..status_with(1, vec![busy_slot(0, "demo", 1)])
    }
}

fn tracked_project(name: &str, tracker: &str) -> ProjectStatus {
    ProjectStatus {
        tracker: Some(TrackerStatus {
            name: tracker.to_string(),
            scope: "owner/repo".to_string(),
        }),
        ..project_status(name)
    }
}

/// A Status of one leftover, demo #17 asked to stop and holding slot 0 under id 3.
fn leftover_demo_status() -> Status {
    Status {
        leftovers: vec![leftover_status(3, "demo", 0, Some("17"))],
        ..status_with(1, vec![busy_slot(0, "demo", 3)])
    }
}

/// A `box-started` event of slot 1 for issue 9, in `phase` when there is one.
fn box_started_in(project: &str, child: u64, phase: Option<&str>) -> Event {
    let mut event = box_started_event(project, child, &format!("/logs/{project}-{child}-pass.log"));
    let Event::BoxStarted { phase: slot, .. } = &mut event else {
        unreachable!("not a BoxStarted event")
    };
    *slot = phase.map(Into::into);
    event
}

/// A `waiting-on-ci` event of Child `child`, with `run_url` once a run is known.
fn waiting_on_ci_in(child: u64, pr_url: &str, run_url: Option<&str>) -> Event {
    Event::WaitingOnCi {
        project: "demo".into(),
        slot: 1,
        child,
        child_id: Some(child_id_of(child)),
        issue: "10".into(),
        pr_url: pr_url.into(),
        run_url: run_url.map(Into::into),
    }
}

fn waiting_child(
    pr_url: &str,
    run_url: Option<&str>,
    later: Vec<(&str, Event)>,
) -> serde_json::Value {
    let mut events = vec![
        ("2026-01-02T03:00:00Z", child_started("demo", 0, 1, "work")),
        ("2026-01-02T03:05:00Z", waiting_on_ci_in(1, pr_url, run_url)),
    ];
    events.extend(later);
    seeded_child(&events, &child_id_of(1))
}

#[test]
fn the_child_resource_gives_a_waiting_child_its_pull_request_and_run() {
    let child = waiting_child(
        "https://forge.test/pull/7",
        Some("https://forge.test/runs/9"),
        vec![],
    );
    assert_eq!(child["ciWait"], serde_json::json!({ "pr": 7, "run": 9 }));
}

#[test]
fn the_child_resource_gives_the_pull_request_while_no_run_is_known_and_no_number_from_a_url_that_has_none()
 {
    let child = waiting_child("https://forge.test/pull/7", None, vec![]);
    assert_eq!(child["ciWait"], serde_json::json!({ "pr": 7, "run": null }));
    let inert = waiting_child("javascript:alert(1)", Some("ftp://x.test/<b>"), vec![]);
    assert_eq!(
        inert["ciWait"],
        serde_json::json!({ "pr": null, "run": null })
    );
}

#[test]
fn the_child_resource_has_no_ci_wait_after_a_later_box_started_or_the_end() {
    let after_box = waiting_child(
        "https://forge.test/pull/7",
        None,
        vec![(
            "2026-01-02T03:06:00Z",
            box_started_in("demo", 1, Some("fix-pass-1")),
        )],
    );
    assert_eq!(after_box["ciWait"], serde_json::Value::Null);
    let ended = waiting_child(
        "https://forge.test/pull/7",
        None,
        vec![(
            "2026-01-02T03:06:00Z",
            child_ended_event("demo", 1, "/logs/a.log", None, &[]),
        )],
    );
    assert_eq!(ended["ciWait"], serde_json::Value::Null);
}
/// The page for one busy Child whose started event names the Child log at `path`.
fn page_with_child_log_at(path: &Path) -> String {
    let at = rfc3339_ago(600);
    let started = (
        at.as_str(),
        with_child_log(child_started("demo", 0, 1, "work"), path.to_str().unwrap()),
    );
    seeded_root_page_of_status(&demo_running_status(), &[started])
}

/// The page for one busy Child whose Child log holds `log` (nothing written when it is `None`).
fn page_with_child_log(log: Option<&[u8]>) -> String {
    let path = scratch("peek").join("child.log");
    if let Some(log) = log {
        fs::write(&path, log).unwrap();
    }
    page_with_child_log_at(&path)
}

// A claimed Child that has not started yet has no Child log, so it has nothing to peek at.
#[test]
fn a_blank_child_log_has_no_peek() {
    for log in [&b"\n"[..], b"\n\n", b"  \n\n"] {
        let page = page_with_child_log(Some(log));
        assert!(!page.contains("class=\"peek\""), "{page}");
    }
}

/// The Unix time `back` seconds before now.
fn ago(back: u64) -> u64 {
    seconds_now() - back
}

fn seconds_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs()
}

/// The History resource's answer to `query` from `dashboard`.
fn api_history(dashboard: &Dashboard, query: &str) -> serde_json::Value {
    api_json(dashboard, &format!("/api/v0/history?{query}"))
}

/// The issue numbers of the Children an answer of the History resource lists, in order.
fn api_history_numbers(history: &serde_json::Value) -> Vec<u32> {
    history["rows"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|row| row["row"] == "child")
        .map(|row| row["issue"].as_str().unwrap().parse().unwrap())
        .collect()
}

/// The issue numbers of every answer of the History resource from `first`'s query, following
/// `older` to the end.
fn paged_api_history_numbers(dashboard: &Dashboard, first: &str) -> Vec<Vec<u32>> {
    let mut pages = Vec::new();
    let mut query = Some(first.to_string());
    while let Some(next) = query {
        let history = api_history(dashboard, &next);
        pages.push(api_history_numbers(&history));
        query = history["older"]
            .as_str()
            .map(|older| format!("{first}&before={older}"));
        assert!(pages.len() < 50, "`older` never ends");
    }
    pages
}

/// A Dashboard over `root` with the actions off.
fn plain_dashboard(root: &PathBuf) -> Dashboard {
    Dashboard::start(root, &["--listen", "127.0.0.1:0"])
}

/// A State root whose Events database the writer fills with `events`, each as of its Unix time.
fn root_with_events(events: &[(u64, Event)]) -> PathBuf {
    let root = scratch("history");
    seed_events_at(
        &root,
        events
            .iter()
            .map(|(at, event)| (UNIX_EPOCH + Duration::from_secs(*at), event)),
    );
    root
}
fn history_started(at: u64, project: &str, child: u32, kind: &str) -> (u64, Event) {
    let started = child_started(project, 1, u64::from(child), kind);
    (
        at,
        with_child_log(started, &format!("/logs/{project}-{child}.log")),
    )
}

fn history_ended(at: u64, project: &str, child: u32, issue: u32, outcome: &str) -> (u64, Event) {
    let mut event = child_ended_event(
        project,
        u64::from(child),
        &format!("/logs/{project}-{child}.log"),
        Some(outcome),
        &[],
    );
    let Event::ChildEnded { issue: slot, .. } = &mut event else {
        unreachable!("not a ChildEnded event")
    };
    *slot = Some(issue.to_string());
    (at, event)
}

/// `count` Children of `demo`, numbered from 1000, each ended ten seconds after the one before.
fn demo_children(count: u32) -> Vec<(u64, Event)> {
    let mut lines = Vec::new();
    for child in 0..count {
        let back = 100_000 - u64::from(child) * 10;
        lines.push(history_started(ago(back + 5), "demo", child, "work"));
        lines.push(history_ended(
            ago(back),
            "demo",
            child,
            1000 + child,
            "complete",
        ));
    }
    lines
}

#[test]
fn the_history_shows_a_hundred_children_and_an_older_cursor_to_the_next_hundred() {
    let root = root_with_events(&demo_children(250));
    let dashboard = plain_dashboard(&root);
    assert_eq!(
        paged_api_history_numbers(&dashboard, "size=100"),
        [
            (1150..1250).rev().collect::<Vec<_>>(),
            (1050..1150).rev().collect::<Vec<_>>(),
            (1000..1050).rev().collect::<Vec<_>>(),
        ]
    );
    let first = api_history(&dashboard, "");
    assert_eq!(api_history_numbers(&first).len(), 100, "{first}");
}

#[test]
fn paging_the_history_neither_repeats_nor_skips_children_that_ended_together() {
    let now = seconds_now();
    let plain = |child: u32, back: u64| {
        [
            history_started(now - 2000 + u64::from(child), "demo", child, "work"),
            history_ended(now - back, "demo", child, 100 + child, "complete"),
        ]
    };
    let gone = |child: u32, back: u64| {
        let started = history_started(now - 2000 + u64::from(child), "demo", child, "work");
        let gone = Event::LeftoverChildGone {
            project: "demo".into(),
            slot: 1,
            child: u64::from(child),
            child_id: Some(child_id_of(u64::from(child))),
            child_log: format!("/logs/demo-{child}.log"),
            issue: Some((100 + child).to_string()),
        };
        [started, (now - back, gone)]
    };
    // Ties on the end, across plain and leftover-closed Children, and across page boundaries.
    let mut events: Vec<(u64, Event)> =
        [(1, 100), (2, 100), (3, 100), (10, 100), (4, 200), (5, 200)]
            .into_iter()
            .flat_map(|(child, back)| plain(child, back))
            .chain(
                [(6, 100), (7, 100), (8, 150)]
                    .into_iter()
                    .flat_map(|(child, back)| gone(child, back)),
            )
            .chain(plain(9, 300))
            .collect();
    events.sort_by_key(|(at, _)| *at);
    let root = root_with_events(&events);
    let dashboard = plain_dashboard(&root);
    let everything = paged_api_history_numbers(&dashboard, "size=1000").concat();
    assert_eq!(
        everything,
        [101, 102, 103, 106, 107, 110, 108, 104, 105, 109],
        "the newest ended first, ties by identity"
    );
    for size in 1..=4 {
        let pages = paged_api_history_numbers(&dashboard, &format!("size={size}"));
        assert!(
            pages[..pages.len() - 1]
                .iter()
                .all(|page| page.len() == size)
        );
        assert_eq!(pages.concat(), everything, "size={size}");
    }
}

#[test]
fn the_history_page_size_is_held_to_a_thousand_and_a_bad_one_means_a_hundred() {
    let root = root_with_events(&demo_children(1100));
    let dashboard = plain_dashboard(&root);
    let shown = |query: &str| api_history_numbers(&api_history(&dashboard, query)).len();
    assert_eq!(shown("size=5000"), 1000);
    assert_eq!(shown("size=99999999999999999999999"), 1000);
    assert_eq!(shown("size=7"), 7);
    for bad in ["0", "", "-5", "ten", "7.5"] {
        assert_eq!(shown(&format!("size={bad}")), 100, "size={bad}");
    }
}

#[test]
fn a_malformed_or_unknown_history_before_is_ignored_and_the_first_page_shows() {
    let mut events = demo_children(150);
    // Running, so no row of History though its identity is a Child's.
    events.push(history_started(ago(5), "demo", 900, "work"));
    let root = root_with_events(&events);
    let db = rusqlite::Connection::open(root.join("katabatic.db")).unwrap();
    let event_id: String = db
        .query_row("SELECT id FROM events LIMIT 1", [], |row| row.get(0))
        .unwrap();
    drop(db);
    let dashboard = plain_dashboard(&root);
    let first = api_history_numbers(&api_history(&dashboard, ""));
    assert_eq!(first.len(), 100);
    for bad in [
        "",
        "junk",
        "01945F2C-0000-7000-8000-000000000003",
        "01945f2c-0000-7000-8000-00000000000g",
        "01945f2c-0000-4000-8000-000000000003",
        // Well formed, but no Child has it, or one that is not in History, or an event has it.
        "01945f2c-0000-7000-8000-000000000fff",
        &child_id_of(900),
        &event_id,
    ] {
        let page = api_history(&dashboard, &format!("before={bad}"));
        assert_eq!(api_history_numbers(&page), first, "before={bad}");
    }
}

/// `count` Children of `demo` numbered from 0, each started six hours after the one before from
/// the start of 2026-01-01 UTC, so four to a day, and ended a minute later. Child `n` is issue
/// 1000 + `n` and its Child log is `demo-n.log` under `logs`.
fn children_four_to_a_day(count: u32, logs: &Path) -> Vec<(u64, Event)> {
    let mut events = Vec::new();
    for child in 0..count {
        let start = 1_767_225_600 + u64::from(child) * 6 * 3600;
        let log = logs.join(format!("demo-{child}.log"));
        let (at, started) = history_started(start, "demo", child, "work");
        events.push((at, with_child_log(started, log.to_str().unwrap())));
        events.push(history_ended(
            start + 60,
            "demo",
            child,
            1000 + child,
            "complete",
        ));
    }
    events
}

/// A Status with a Project, so the Headline and Projects sections both have something to show.
fn a_status_with_a_project() -> Status {
    status_of_projects(vec![project_status("demo")])
}

/// The text inside the first `<section aria-label="Open Child">`, if the page has one.
fn open_child_section(page: &str) -> Option<&str> {
    let start = page.find("<section aria-label=\"Open Child\" data-part=\"open-child\">")?;
    let rest = &page[start..];
    Some(&rest[..rest.find("</section>")?])
}

#[test]
fn an_open_key_that_names_no_child_opens_nothing_and_the_page_still_answers() {
    let at = "2026-01-02T03:00:00Z";
    let status = idle_status();
    let events = [(at, child_started("demo", 0, 1, "work"))];
    for open in [
        format!("demo/2/{at}"),
        format!("other/1/{at}"),
        "demo/1/2026-01-02T03:00:01Z".to_string(),
        format!("demo/1/{}", at.replace(':', "%3A")),
        format!("demo/1/{at}/extra"),
        "demo/1".to_string(),
        String::new(),
    ] {
        let page = seeded_page_of_status(&status, &events, &format!("/?open={open}"));
        assert!(open_child_section(&page).is_none(), "{open}: {page}");
    }
}

// A claimed Child that has not started yet has no Child log.
fn idle_status() -> Status {
    status_with(1, idle_slots(1))
}

/// Settles a `child-ended` event on a `verdict` reason, with `why` as the verdict text.
fn settle_as_verdict(event: &mut Event, why: &str) {
    let Event::ChildEnded {
        settle_reason,
        why: why_field,
        ..
    } = event
    else {
        unreachable!("not a ChildEnded event")
    };
    *settle_reason = Some("verdict".into());
    *why_field = Some(why.into());
}

/// A description like the fixture's, its `dashboard.look` set to `look` or, for `None`, absent
/// as in a description written before the setting existed.
fn description_with_look(label: &str, look: Option<&str>) -> PathBuf {
    let mut description: serde_json::Value = serde_json::from_str(
        &fs::read_to_string(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/fixtures/description.json"
        ))
        .unwrap(),
    )
    .unwrap();
    let dashboard = description["host"]["dashboard"].as_object_mut().unwrap();
    match look {
        Some(look) => dashboard.insert("look".into(), serde_json::json!(look)),
        None => dashboard.remove("look"),
    };
    let path = scratch(label).join("description.json");
    fs::write(&path, serde_json::to_string(&description).unwrap()).unwrap();
    path
}

/// A Child's own image build event of slot 1, with no issue.
fn image_build_event(started: bool, project: &str, child: u64) -> Event {
    let (project, child_id) = (project.to_string(), Some(child_id_of(child)));
    if started {
        Event::ImageBuildStarted {
            project,
            slot: 1,
            child,
            child_id,
        }
    } else {
        Event::ImageBuildFinished {
            project,
            slot: 1,
            child,
            child_id,
        }
    }
}

#[test]
fn the_child_resource_lists_its_own_image_build_events_apart_from_the_box_build() {
    let events = [
        ("2026-01-02T03:00:00Z", child_started("demo", 1, 1, "work")),
        ("2026-01-02T03:00:10Z", image_build_event(true, "demo", 1)),
        ("2026-01-02T03:00:20Z", image_build_event(false, "demo", 1)),
        ("2026-01-02T03:00:30Z", image_build_event(true, "demo", 2)),
    ];

    let child = seeded_child(&events, &child_id_of(1));

    let builds = child["imageBuilds"].as_array().unwrap();
    assert_eq!(builds.len(), 2, "{builds:?}");
    assert_eq!(builds[0]["kind"], "image-build-started", "{builds:?}");
    assert_eq!(builds[0]["at"], 1_767_322_810, "{builds:?}");
    assert_eq!(builds[1]["kind"], "image-build-finished", "{builds:?}");
    assert_eq!(builds[1]["at"], 1_767_322_820, "{builds:?}");
}

#[test]
fn the_child_resource_without_an_image_build_has_an_empty_list() {
    let events = [("2026-01-02T03:00:00Z", child_started("demo", 1, 1, "work"))];
    let child = seeded_child(&events, &child_id_of(1));
    assert_eq!(child["imageBuilds"], serde_json::json!([]));
}

#[test]
fn the_child_resource_gives_an_image_build_event_this_build_cannot_read_as_not_an_event() {
    let root = scratch("image-build-unreadable");
    seed_events(
        &root,
        &[("2026-01-02T03:00:00Z", child_started("demo", 1, 1, "work"))],
    );
    seed_event_lines(
        &root,
        &[(
            "events".to_string(),
            r#"{"schema":2,"at":"2026-01-02T03:00:10Z","event":"image-build-started","project":"demo","slot":1,"child":1,"childId":"01945f2c-0000-7000-8000-000000000001"}"#.to_string(),
        )],
    );
    let dashboard = Dashboard::start(&root, &["--listen", "127.0.0.1:0"]);
    let child = api_json(&dashboard, &format!("/api/v0/children/{}", child_id_of(1)));
    assert_eq!(child["project"], "demo");
    let builds = child["imageBuilds"].as_array().unwrap();
    assert!(
        builds
            .iter()
            .all(|build| build["kind"] != "image-build-started" || build.get("at").is_none()),
        "{builds:?}"
    );
}
#[test]
fn the_default_look_is_the_look_of_every_page() {
    let description = description_with_look("default-look-other", Some("dracula"));
    let root = scratch("default-look-other-root");
    let dashboard = Dashboard::start(
        &root,
        &[
            "--listen",
            "127.0.0.1:0",
            "--description",
            description.to_str().unwrap(),
        ],
    );
    let path = "/";
    let response = dashboard.get(path);
    assert!(
        response.contains("<html lang=\"en\" data-look=\"dracula\" data-default-look=\"dracula\""),
        "{path}: {response}"
    );
    let response = dashboard.request("POST /events HTTP/1.1\r\nHost: x\r\n\r\n");
    assert!(response.starts_with("HTTP/1.1 405"), "{response}");
    assert!(
        response.contains("<html lang=\"en\" data-look=\"dracula\">"),
        "{response}"
    );
}

#[test]
fn an_unknown_default_look_in_the_description_is_refused_naming_the_setting() {
    let description = description_with_look("unknown-default", Some("sepia"));
    let (code, stderr) = refused(&["--description", description.to_str().unwrap()]);
    assert_eq!(code, Some(1), "{stderr}");
    assert!(stderr.contains("dashboard.look"), "{stderr}");
    assert!(stderr.contains("sepia"), "{stderr}");
}

/// The Child resource of Child 7 over a State root `prepare` has set up, with the State root left
/// as it was found; with the page of its address, which is the app's whatever the answer.
fn child_resource_over(label: &str, prepare: impl FnOnce(&Path)) -> String {
    let root = scratch(label);
    prepare(&root);
    let before = tree(&root);
    let dashboard = Dashboard::start(&root, &["--listen", "127.0.0.1:0"]);
    let path = format!("/child/{}", child_id_of(7));
    let page = dashboard.get(&path);
    assert!(page.starts_with("HTTP/1.1 200"), "{page}");
    assert!(page.contains("<div id=\"app\"></div>"), "{page}");
    assert!(child_block(body_of(&page)).is_none(), "{page}");
    let response = dashboard.get(&format!("/api/v0/children/{}", child_id_of(7)));
    assert_eq!(tree(&root), before, "serving wrote under the State root");
    assert!(response.starts_with("HTTP/1.1 503"), "{response}");
    body_of(&response).to_string()
}

#[test]
fn the_child_resource_with_no_events_database_says_so() {
    let body = child_resource_over("no-database", |_| {});
    assert_eq!(body, "{\"unavailable\":\"missing\"}");
}

#[test]
fn the_child_resource_over_a_database_that_cannot_be_opened_says_why() {
    let body = child_resource_over("unopenable", |root| {
        fs::write(
            root.join("katabatic.db"),
            "this is not a database".repeat(100),
        )
        .unwrap();
    });
    assert_eq!(body, "{\"unavailable\":\"unopenable\"}");
}

#[test]
fn the_child_resource_over_a_database_that_fails_a_read_says_it_cannot_be_read() {
    let body = child_resource_over("unreadable", |root| {
        let db = rusqlite::Connection::open(root.join("katabatic.db")).unwrap();
        db.execute_batch(
            "CREATE VIEW events_v1 AS SELECT 1 AS x; CREATE VIEW children_v1 AS SELECT 1 AS x;",
        )
        .unwrap();
    });
    assert_eq!(body, "{\"unavailable\":\"unreadable\"}");
}

#[test]
fn the_child_resource_over_a_database_without_its_views_names_the_case() {
    let body = child_resource_over("no-views", |root| {
        let db = rusqlite::Connection::open(root.join("katabatic.db")).unwrap();
        db.execute_batch("CREATE TABLE unrelated (x)").unwrap();
    });
    assert_eq!(body, "{\"unavailable\":\"no-views\"}");
}
#[test]
fn serving_beside_a_live_writer_reads_its_wal_and_writes_nothing() {
    let root = scratch("live-writer");
    let mut writer = Writer::new(&root, Vec::new()).unwrap();
    let at = parse_rfc3339("2026-01-02T03:00:00Z").unwrap();
    writer
        .write(at, &child_started("demo", 1, 7, "work"))
        .unwrap();
    let before = tree(&root);
    assert!(
        !before["katabatic.db-wal"].is_empty() && before.contains_key("katabatic.db-shm"),
        "the rows are not in a live WAL: {:?}",
        before.keys().collect::<Vec<_>>()
    );
    let dashboard = Dashboard::start(&root, &["--listen", "127.0.0.1:0"]);
    let page = dashboard.get(&format!("/child/{}", child_id_of(7)));
    assert!(page.starts_with("HTTP/1.1 200"), "{page}");
    assert!(page.contains("demo"), "the WAL row is not read: {page}");
    assert_eq!(touched(&before, &tree(&root)), Vec::<String>::new());
    drop(writer);
}

#[test]
fn serving_a_wal_without_its_shm_creates_no_shm() {
    let live = scratch("crashed-writer");
    let mut writer = Writer::new(&live, Vec::new()).unwrap();
    let at = parse_rfc3339("2026-01-02T03:00:00Z").unwrap();
    writer
        .write(at, &child_started("demo", 1, 7, "work"))
        .unwrap();
    let root = scratch("crashed-copy");
    for name in ["katabatic.db", "katabatic.db-wal"] {
        fs::copy(live.join(name), root.join(name)).unwrap();
    }
    drop(writer);
    let before = tree(&root);
    let dashboard = Dashboard::start(&root, &["--listen", "127.0.0.1:0"]);
    for path in ["/", &format!("/child/{}", child_id_of(7))] {
        let page = dashboard.get(path);
        assert!(page.starts_with("HTTP/1.1 200"), "{page}");
    }
    assert_eq!(touched(&before, &tree(&root)), Vec::<String>::new());
}

#[test]
fn the_history_reads_no_events_file() {
    let root = root_with_events(&[
        history_started(ago(20), "demo", 1, "work"),
        history_ended(ago(10), "demo", 1, 7, "complete"),
    ]);
    plant_events_file(&root);
    let history = api_history(&plain_dashboard(&root), "");
    assert!(!history.to_string().contains(BOGUS_EVENT), "{history}");
    assert_eq!(api_history_numbers(&history), [7], "{history}");
    assert_eq!(history["rows"].as_array().unwrap().len(), 1, "{history}");
}

/// A status document with one busy Slot, a Child of `demo` whose durable id is
/// `child_id_of(7)`, served by a Dashboard started with the actions setting as given, under
/// `root`; returns the Dashboard.
fn dashboard_with_a_running_child(root: &PathBuf, actions: bool) -> Dashboard {
    dashboard_with_a_running_child_behind(root, actions, false)
}

fn dashboard_with_a_running_child_behind(root: &PathBuf, actions: bool, proxy: bool) -> Dashboard {
    let status = Status {
        children: vec![child_status(7, "demo", 0, "work", Some("42"))],
        ..status_with(1, vec![busy_slot(0, "demo", 7)])
    };
    status::write(root, fixed_status_time(), &status).unwrap();
    seed_events(
        root,
        &[("2026-01-02T03:04:05Z", child_started("demo", 0, 7, "work"))],
    );
    let description = description_with_actions("abort-button", "127.0.0.1:0", actions, proxy);
    Dashboard::start(root, &["--description", description.to_str().unwrap()])
}

#[test]
fn with_actions_off_no_page_has_a_form_or_a_token() {
    let root = scratch("abort-button-off");
    let _lock = katabatic::lock::acquire(&root).unwrap();
    let dashboard = dashboard_with_a_running_child(&root, false);
    let id = child_id_of(7);
    for path in [
        "/".to_string(),
        format!("/?open={id}"),
        "/projects".to_string(),
        "/events".to_string(),
        format!("/child/{id}"),
    ] {
        let response = dashboard.get(&path);
        assert!(response.starts_with("HTTP/1.1 200"), "{path}: {response}");
        let page = body_of(&response);
        for action in ["<form", "method=\"post\"", "name=\"token\"", "/abort"] {
            assert!(!page.contains(action), "{path} has {action}: {page}");
        }
    }
}

/// The token a browser would send back: the one in the app page's meta element.
fn page_token(dashboard: &Dashboard) -> String {
    app_page_token(dashboard).expect("no katabatic-token meta element")
}

/// A POST to `/abort` with the given extra header lines (each ending in CRLF) and form body.
fn post_abort(dashboard: &Dashboard, headers: &str, body: &str) -> String {
    post_to(dashboard, "/abort", headers, body)
}

fn post_to(dashboard: &Dashboard, path: &str, headers: &str, body: &str) -> String {
    dashboard.request(&format!(
        "POST {path} HTTP/1.1\r\nHost: {}\r\n{headers}Content-Type: application/x-www-form-urlencoded\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        dashboard.serving,
        body.len()
    ))
}

fn header_of<'a>(response: &'a str, name: &str) -> Option<&'a str> {
    let head = response.split("\r\n\r\n").next().unwrap();
    head.lines().find_map(|line| {
        let (key, value) = line.split_once(':')?;
        key.eq_ignore_ascii_case(name).then(|| value.trim())
    })
}

fn same_origin(dashboard: &Dashboard) -> String {
    format!("Origin: http://{}\r\n", dashboard.serving)
}

fn abort_body(token: &str) -> String {
    format!("child={}&token={token}", child_id_of(7))
}

fn nothing_requested(root: &Path) {
    let entries = fs::read_dir(katabatic::requests::path(root))
        .map(|entries| entries.count())
        .unwrap_or(0);
    assert_eq!(entries, 0, "a Request was written");
}

#[test]
fn an_accepted_abort_post_answers_with_the_requests_id_and_writes_it() {
    let root = scratch("abort-post-accepted");
    let _lock = katabatic::lock::acquire(&root).unwrap();
    let dashboard = dashboard_with_a_running_child(&root, true);
    let token = page_token(&dashboard);
    let response = post_abort(&dashboard, &same_origin(&dashboard), &abort_body(&token));
    assert!(response.starts_with("HTTP/1.1 303"), "{response}");
    let id = header_of(&response, "X-Katabatic-Request").unwrap_or_else(|| panic!("{response}"));
    assert_eq!(
        header_of(&response, "Location"),
        Some(format!("/?request={id}&abort={}", child_id_of(7)).as_str()),
        "{response}"
    );
    assert!(body_of(&response).contains(id), "{response}");
    let taken = katabatic::requests::take_up(&root).unwrap();
    assert_eq!(taken.requests.len(), 1, "{taken:?}");
    let request = &taken.requests[0];
    assert_eq!(request.id, id);
    assert_eq!(request.kind, katabatic::requests::Kind::Abort);
    assert_eq!(request.target, child_id_of(7));
    assert_eq!(request.origin, katabatic::requests::Origin::Dashboard);
}

/// A POST of a JSON `body` to `path`, with `headers` (each ending in CRLF) and a JSON Content-Type.
fn post_json(dashboard: &Dashboard, path: &str, headers: &str, body: &str) -> String {
    dashboard.request(&format!(
        "POST {path} HTTP/1.1\r\nHost: {}\r\n{headers}Content-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        dashboard.serving,
        body.len()
    ))
}

fn json_headers(dashboard: &Dashboard, token: &str) -> String {
    format!("{}X-Katabatic-Token: {token}\r\n", same_origin(dashboard))
}

#[test]
fn an_accepted_json_abort_answers_202_with_the_requests_id_and_writes_it() {
    let root = scratch("api-abort-accepted");
    let _lock = katabatic::lock::acquire(&root).unwrap();
    let dashboard = dashboard_with_a_running_child(&root, true);
    let token = page_token(&dashboard);
    let response = post_json(
        &dashboard,
        "/api/v0/abort",
        &json_headers(&dashboard, &token),
        &format!("{{\"child\":\"{}\"}}", child_id_of(7)),
    );
    assert!(response.starts_with("HTTP/1.1 202"), "{response}");
    assert!(
        header_of(&response, "X-Katabatic-Build").is_some(),
        "{response}"
    );
    let answer: serde_json::Value = serde_json::from_str(body_of(&response)).unwrap();
    let id = answer["id"]
        .as_str()
        .unwrap_or_else(|| panic!("{response}"));
    let taken = katabatic::requests::take_up(&root).unwrap();
    assert_eq!(taken.requests.len(), 1, "{taken:?}");
    assert_eq!(taken.requests[0].id, id);
    assert_eq!(taken.requests[0].kind, katabatic::requests::Kind::Abort);
    assert_eq!(taken.requests[0].target, child_id_of(7));
}

#[test]
fn accepted_json_check_now_and_try_again_answer_202_and_write_their_requests() {
    let root = scratch("api-project-accepted");
    let _lock = katabatic::lock::acquire(&root).unwrap();
    let dashboard = dashboard_with_a_running_child(&root, true);
    let token = page_token(&dashboard);
    for (path, kind) in [
        ("check-now", katabatic::requests::Kind::CheckNow),
        ("try-again", katabatic::requests::Kind::TryAgain),
    ] {
        let response = post_json(
            &dashboard,
            &format!("/api/v0/{path}"),
            &json_headers(&dashboard, &token),
            "{\"project\":\"demo\"}",
        );
        assert!(response.starts_with("HTTP/1.1 202"), "{path}: {response}");
        let answer: serde_json::Value = serde_json::from_str(body_of(&response)).unwrap();
        let taken = katabatic::requests::take_up(&root).unwrap();
        assert_eq!(taken.requests.len(), 1, "{path}: {taken:?}");
        assert_eq!(taken.requests[0].id, answer["id"].as_str().unwrap());
        assert_eq!(taken.requests[0].kind, kind);
        assert_eq!(taken.requests[0].target, "demo");
    }
}

/// The error word and status of an API answer, and that it names the build.
fn api_refusal(response: &str) -> (String, String) {
    assert!(
        header_of(response, "X-Katabatic-Build").is_some(),
        "{response}"
    );
    let status = response.lines().next().unwrap()["HTTP/1.1 ".len()..].to_string();
    let answer: serde_json::Value = serde_json::from_str(body_of(response)).unwrap();
    (status, answer["error"].as_str().unwrap().to_string())
}

#[test]
fn a_refused_json_action_names_why_and_writes_nothing() {
    let root = scratch("api-action-refused");
    let _lock = katabatic::lock::acquire(&root).unwrap();
    let dashboard = dashboard_with_a_running_child(&root, true);
    let token = page_token(&dashboard);
    let good = format!("{{\"child\":\"{}\"}}", child_id_of(7));
    let origin = same_origin(&dashboard);
    let with_token = json_headers(&dashboard, &token);
    let big = format!("{{\"child\":\"{}\"}}", "x".repeat(5000));
    let cases: Vec<(&str, String, &str, &str, &str)> = vec![
        (
            "other origin",
            format!("Origin: http://evil.example\r\nX-Katabatic-Token: {token}\r\n"),
            &good,
            "403 Forbidden",
            "other-origin",
        ),
        (
            "no origin",
            format!("X-Katabatic-Token: {token}\r\n"),
            &good,
            "403 Forbidden",
            "other-origin",
        ),
        (
            "no token",
            origin.clone(),
            &good,
            "403 Forbidden",
            "no-token",
        ),
        (
            "stale token",
            format!("{origin}X-Katabatic-Token: {token}0\r\n"),
            &good,
            "403 Forbidden",
            "stale-page",
        ),
        (
            "not an object",
            with_token.clone(),
            "[1]",
            "400 Bad Request",
            "bad-body",
        ),
        (
            "not JSON",
            with_token.clone(),
            "child=x",
            "400 Bad Request",
            "bad-body",
        ),
        (
            "empty target",
            with_token.clone(),
            "{\"child\":\"\"}",
            "400 Bad Request",
            "bad-body",
        ),
        (
            "wrong field",
            with_token.clone(),
            "{\"project\":\"demo\"}",
            "400 Bad Request",
            "bad-body",
        ),
        (
            "number target",
            with_token.clone(),
            "{\"child\":7}",
            "400 Bad Request",
            "bad-body",
        ),
        (
            "too large",
            with_token.clone(),
            &big,
            "413 Content Too Large",
            "too-large",
        ),
    ];
    for (name, headers, body, status, word) in &cases {
        let response = post_json(&dashboard, "/api/v0/abort", headers, body);
        assert_eq!(
            api_refusal(&response),
            (status.to_string(), word.to_string()),
            "{name}: {response}"
        );
    }
    // A form is not JSON, whatever else is right.
    let response = post_to(
        &dashboard,
        "/api/v0/abort",
        &with_token,
        &format!("child={}", child_id_of(7)),
    );
    assert_eq!(
        api_refusal(&response),
        ("415 Unsupported Media Type".into(), "not-json".into()),
        "{response}"
    );
    for content_type in ["Application/JSON; charset=utf-8", "application/json"] {
        let raw = format!(
            "POST /api/v0/abort HTTP/1.1\r\nHost: {}\r\n{with_token}Content-Type: {content_type}\r\nConnection: close\r\n\r\n",
            dashboard.serving
        );
        let response = dashboard.request(&raw);
        assert_eq!(
            api_refusal(&response),
            ("400 Bad Request".into(), "no-length".into()),
            "{content_type}: {response}"
        );
    }
    nothing_requested(&root);
}

#[test]
fn a_json_action_with_actions_off_or_katabatic_stopped_is_refused_and_writes_nothing() {
    let root = scratch("api-action-off");
    let lock = katabatic::lock::acquire(&root).unwrap();
    let off = dashboard_with_a_running_child(&root, false);
    let headers = format!("{}X-Katabatic-Token: anything\r\n", same_origin(&off));
    for action in ["abort", "check-now", "try-again", "pause", "resume"] {
        let response = post_json(&off, &format!("/api/v0/{action}"), &headers, "{}");
        assert_eq!(
            api_refusal(&response),
            ("403 Forbidden".into(), "actions-off".into()),
            "{action}: {response}"
        );
    }
    nothing_requested(&root);
    drop(lock);

    let root = scratch("api-action-stopped");
    let on = dashboard_with_a_running_child(&root, true);
    let token = page_token(&on);
    let response = post_json(
        &on,
        "/api/v0/abort",
        &json_headers(&on, &token),
        &format!("{{\"child\":\"{}\"}}", child_id_of(7)),
    );
    assert_eq!(
        api_refusal(&response),
        ("409 Conflict".into(), "not-running".into()),
        "{response}"
    );
    nothing_requested(&root);
}

#[test]
fn a_json_action_to_a_host_that_is_not_loopback_is_refused_and_writes_nothing() {
    let root = scratch("api-abort-rebinding");
    let _lock = katabatic::lock::acquire(&root).unwrap();
    let dashboard = dashboard_with_a_running_child(&root, true);
    let token = page_token(&dashboard);
    let body = format!("{{\"child\":\"{}\"}}", child_id_of(7));
    // A rebound domain makes a foreign page same-origin with a Host naming that domain.
    let response = dashboard.request(&format!(
        "POST /api/v0/abort HTTP/1.1\r\nHost: rebound.example:80\r\nOrigin: http://rebound.example\r\nX-Katabatic-Token: {token}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    ));
    assert_eq!(
        api_refusal(&response),
        ("403 Forbidden".into(), "other-origin".into()),
        "{response}"
    );
    nothing_requested(&root);
}

#[test]
fn behind_an_authenticating_proxy_a_json_abort_may_name_any_host() {
    let root = scratch("api-abort-proxied");
    let _lock = katabatic::lock::acquire(&root).unwrap();
    let dashboard = dashboard_with_a_running_child_behind(&root, true, true);
    let token = page_token(&dashboard);
    let body = format!("{{\"child\":\"{}\"}}", child_id_of(7));
    let response = dashboard.request(&format!(
        "POST /api/v0/abort HTTP/1.1\r\nHost: ops.example:8443\r\nOrigin: https://ops.example:8443\r\nX-Katabatic-Token: {token}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    ));
    assert!(response.starts_with("HTTP/1.1 202"), "{response}");
    let answer: serde_json::Value = serde_json::from_str(body_of(&response)).unwrap();
    assert!(answer["id"].is_string(), "{response}");
    let taken = katabatic::requests::take_up(&root).unwrap();
    assert_eq!(taken.requests.len(), 1, "{taken:?}");
    assert_eq!(taken.requests[0].id, answer["id"].as_str().unwrap());
    assert_eq!(taken.requests[0].target, child_id_of(7));
}

/// A lock file that loops back on itself, so opening it fails with ELOOP rather than NotFound.
fn make_the_lock_unopenable(root: &Path) {
    let lock = root.join(katabatic::lock::FILE);
    std::os::unix::fs::symlink(&lock, &lock).unwrap();
}

#[test]
fn a_json_request_when_katabatic_cannot_be_told_running_answers_500_cannot_tell() {
    let root = scratch("api-request-cannot-tell");
    make_the_lock_unopenable(&root);
    let dashboard = dashboard_with_a_running_child(&root, true);
    let token = page_token(&dashboard);
    let child = format!("{{\"child\":\"{}\"}}", child_id_of(7));
    for (path, body) in [
        ("abort", child.as_str()),
        ("check-now", "{\"project\":\"demo\"}"),
        ("try-again", "{\"project\":\"demo\"}"),
    ] {
        let response = post_json(
            &dashboard,
            &format!("/api/v0/{path}"),
            &json_headers(&dashboard, &token),
            body,
        );
        assert_eq!(
            api_refusal(&response),
            ("500 Internal Server Error".into(), "cannot-tell".into()),
            "{path}: {response}"
        );
    }
    nothing_requested(&root);
}

#[test]
fn a_json_request_that_cannot_be_written_answers_500_cannot_write() {
    let root = scratch("api-request-cannot-write");
    let _lock = katabatic::lock::acquire(&root).unwrap();
    let dashboard = dashboard_with_a_running_child(&root, true);
    let token = page_token(&dashboard);
    // A file where the Requests directory should be, so no Request can be written under it.
    fs::write(katabatic::requests::path(&root), "not a directory").unwrap();
    let child = format!("{{\"child\":\"{}\"}}", child_id_of(7));
    for (path, body) in [
        ("abort", child.as_str()),
        ("check-now", "{\"project\":\"demo\"}"),
        ("try-again", "{\"project\":\"demo\"}"),
    ] {
        let response = post_json(
            &dashboard,
            &format!("/api/v0/{path}"),
            &json_headers(&dashboard, &token),
            body,
        );
        assert_eq!(
            api_refusal(&response),
            ("500 Internal Server Error".into(), "cannot-write".into()),
            "{path}: {response}"
        );
    }
}

#[test]
fn a_json_pause_or_resume_of_a_disabled_project_is_refused_with_the_fact_and_writes_nothing() {
    let (root, dashboard) = dashboard_with_an_applied_build("api-pause-disabled", true);
    let applied = root.join("applied/description.json");
    let mut description: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&applied).unwrap()).unwrap();
    description["projects"]["off"] = serde_json::json!({ "enabled": false });
    fs::write(&applied, description.to_string()).unwrap();
    let token = page_token(&dashboard);
    for path in ["/api/v0/pause", "/api/v0/resume"] {
        let response = post_json(
            &dashboard,
            path,
            &json_headers(&dashboard, &token),
            "{\"project\":\"off\"}",
        );
        assert_eq!(
            api_refusal(&response),
            ("400 Bad Request".into(), "refused".into()),
            "{path}: {response}"
        );
        let answer: serde_json::Value = serde_json::from_str(body_of(&response)).unwrap();
        assert_eq!(answer["refused"], "disabled", "{path}: {response}");
    }
    assert_eq!(katabatic::pauses::read(&root, "off"), None);
}

#[test]
fn an_abort_post_from_a_foreign_origin_is_refused_and_writes_nothing() {
    let root = scratch("abort-post-foreign");
    let _lock = katabatic::lock::acquire(&root).unwrap();
    let dashboard = dashboard_with_a_running_child(&root, true);
    let token = page_token(&dashboard);
    for origin in [
        "http://evil.example",
        "http://evil.example:80",
        "https://127.0.0.1",
        "null",
    ] {
        let response = post_abort(
            &dashboard,
            &format!("Origin: {origin}\r\n"),
            &abort_body(&token),
        );
        assert!(response.starts_with("HTTP/1.1 403"), "{origin}: {response}");
        assert!(header_of(&response, "X-Katabatic-Request").is_none());
    }
    nothing_requested(&root);
}

#[test]
fn an_abort_post_with_only_a_same_host_referer_is_accepted_and_a_foreign_one_is_not() {
    let root = scratch("abort-post-referer");
    let _lock = katabatic::lock::acquire(&root).unwrap();
    let dashboard = dashboard_with_a_running_child(&root, true);
    let token = page_token(&dashboard);
    let foreign = post_abort(
        &dashboard,
        "Referer: http://evil.example/page\r\n",
        &abort_body(&token),
    );
    assert!(foreign.starts_with("HTTP/1.1 403"), "{foreign}");
    nothing_requested(&root);
    let own = post_abort(
        &dashboard,
        &format!("Referer: http://{}/?look=nord\r\n", dashboard.serving),
        &abort_body(&token),
    );
    assert!(own.starts_with("HTTP/1.1 303"), "{own}");
    assert_eq!(
        katabatic::requests::take_up(&root).unwrap().requests.len(),
        1
    );
}

#[test]
fn an_abort_post_naming_neither_origin_nor_referer_is_refused_and_writes_nothing() {
    let root = scratch("abort-post-no-origin");
    let _lock = katabatic::lock::acquire(&root).unwrap();
    let dashboard = dashboard_with_a_running_child(&root, true);
    let token = page_token(&dashboard);
    let response = post_abort(&dashboard, "", &abort_body(&token));
    assert!(response.starts_with("HTTP/1.1 403"), "{response}");
    nothing_requested(&root);
}

#[test]
fn an_abort_post_to_a_host_that_is_not_loopback_is_refused() {
    let root = scratch("abort-post-rebinding");
    let _lock = katabatic::lock::acquire(&root).unwrap();
    let dashboard = dashboard_with_a_running_child(&root, true);
    let token = page_token(&dashboard);
    // A rebound domain makes a foreign page same-origin with a Host naming that domain.
    let response = dashboard.request(&format!(
        "POST /abort HTTP/1.1\r\nHost: rebound.example:80\r\nOrigin: http://rebound.example\r\nContent-Length: {}\r\n\r\n{}",
        abort_body(&token).len(),
        abort_body(&token)
    ));
    assert!(response.starts_with("HTTP/1.1 403"), "{response}");
    nothing_requested(&root);
}

#[test]
fn behind_an_authenticating_proxy_an_abort_post_may_name_any_host() {
    let root = scratch("abort-post-proxied");
    let _lock = katabatic::lock::acquire(&root).unwrap();
    let dashboard = dashboard_with_a_running_child_behind(&root, true, true);
    let body = abort_body(&page_token(&dashboard));
    let response = dashboard.request(&format!(
        "POST /abort HTTP/1.1\r\nHost: ops.example:8443\r\nOrigin: https://ops.example:8443\r\nContent-Length: {}\r\n\r\n{body}",
        body.len()
    ));
    assert!(response.starts_with("HTTP/1.1 303"), "{response}");
}

#[test]
fn an_abort_post_without_a_token_is_refused_and_writes_nothing() {
    let root = scratch("abort-post-no-token");
    let _lock = katabatic::lock::acquire(&root).unwrap();
    let dashboard = dashboard_with_a_running_child(&root, true);
    for body in [format!("child={}", child_id_of(7)), abort_body("")] {
        let response = post_abort(&dashboard, &same_origin(&dashboard), &body);
        assert!(response.starts_with("HTTP/1.1 403"), "{body}: {response}");
    }
    nothing_requested(&root);
}

#[test]
fn an_abort_post_with_a_wrong_token_is_refused_and_writes_nothing() {
    let root = scratch("abort-post-wrong-token");
    let _lock = katabatic::lock::acquire(&root).unwrap();
    let dashboard = dashboard_with_a_running_child(&root, true);
    let token = page_token(&dashboard);
    let other = token.replace(&token[..1], if token.starts_with('0') { "1" } else { "0" });
    for wrong in [other, token[..63].to_string(), format!("{token}0")] {
        let response = post_abort(&dashboard, &same_origin(&dashboard), &abort_body(&wrong));
        assert!(response.starts_with("HTTP/1.1 403"), "{wrong}: {response}");
    }
    nothing_requested(&root);
}

#[test]
fn with_katabatic_not_running_an_abort_post_is_refused_as_the_command_would_and_writes_nothing() {
    let root = scratch("abort-post-stopped");
    let dashboard = dashboard_with_a_running_child(&root, true);
    let token = page_token(&dashboard);
    let response = post_abort(&dashboard, &same_origin(&dashboard), &abort_body(&token));
    assert!(response.starts_with("HTTP/1.1 409"), "{response}");
    assert!(
        body_of(&response).contains(&format!(
            "Katabatic is not running with the State root {}",
            root.display()
        )),
        "{response}"
    );
    nothing_requested(&root);
}

#[test]
fn with_actions_off_an_abort_post_is_refused_and_writes_nothing() {
    let root = scratch("abort-post-off");
    let _lock = katabatic::lock::acquire(&root).unwrap();
    let dashboard = dashboard_with_a_running_child(&root, false);
    let response = post_abort(
        &dashboard,
        &same_origin(&dashboard),
        &format!("child={}&token=", child_id_of(7)),
    );
    assert!(response.starts_with("HTTP/1.1 405"), "{response}");
    nothing_requested(&root);
}

#[test]
fn an_abort_post_with_no_child_or_too_large_a_body_is_refused_and_writes_nothing() {
    let root = scratch("abort-post-malformed");
    let _lock = katabatic::lock::acquire(&root).unwrap();
    let dashboard = dashboard_with_a_running_child(&root, true);
    let token = page_token(&dashboard);
    let none = post_abort(
        &dashboard,
        &same_origin(&dashboard),
        &format!("token={token}"),
    );
    assert!(none.starts_with("HTTP/1.1 400"), "{none}");
    let empty = post_abort(
        &dashboard,
        &same_origin(&dashboard),
        &format!("child=&token={token}"),
    );
    assert!(empty.starts_with("HTTP/1.1 400"), "{empty}");
    let large = post_abort(
        &dashboard,
        &same_origin(&dashboard),
        &format!("child={}&token={token}", "a".repeat(5000)),
    );
    assert!(large.starts_with("HTTP/1.1 413"), "{large}");
    nothing_requested(&root);
}

#[test]
fn an_abort_post_whose_body_arrives_after_its_head_is_read_whole() {
    let root = scratch("abort-post-split");
    let _lock = katabatic::lock::acquire(&root).unwrap();
    let dashboard = dashboard_with_a_running_child(&root, true);
    let body = abort_body(&page_token(&dashboard));
    let mut stream = TcpStream::connect(&dashboard.serving).unwrap();
    stream
        .write_all(
            format!(
                "POST /abort HTTP/1.1\r\nHost: {}\r\n{}Content-Length: {}\r\n\r\n",
                dashboard.serving,
                same_origin(&dashboard),
                body.len()
            )
            .as_bytes(),
        )
        .unwrap();
    std::thread::sleep(Duration::from_millis(100));
    stream.write_all(body.as_bytes()).unwrap();
    let mut response = String::new();
    stream.read_to_string(&mut response).unwrap();
    assert!(response.starts_with("HTTP/1.1 303"), "{response}");
}

#[test]
fn an_abort_post_whose_content_length_is_not_all_digits_is_refused_and_writes_nothing() {
    let root = scratch("abort-post-signed-length");
    let _lock = katabatic::lock::acquire(&root).unwrap();
    let dashboard = dashboard_with_a_running_child(&root, true);
    let body = abort_body(&page_token(&dashboard));
    for length in [format!("+{}", body.len()), format!("{}x", body.len())] {
        let response = dashboard.request(&format!(
            "POST /abort HTTP/1.1\r\nHost: {}\r\n{}Content-Length: {length}\r\nConnection: close\r\n\r\n{body}",
            dashboard.serving,
            same_origin(&dashboard),
        ));
        assert!(response.starts_with("HTTP/1.1 400"), "{length}: {response}");
    }
    nothing_requested(&root);
}

#[test]
fn an_abort_post_with_chunked_encoding_and_no_content_length_is_refused_and_writes_nothing() {
    let root = scratch("abort-post-chunked");
    let _lock = katabatic::lock::acquire(&root).unwrap();
    let dashboard = dashboard_with_a_running_child(&root, true);
    let body = abort_body(&page_token(&dashboard));
    let response = dashboard.request(&format!(
        "POST /abort HTTP/1.1\r\nHost: {}\r\n{}Transfer-Encoding: chunked\r\nConnection: close\r\n\r\n{:x}\r\n{body}\r\n0\r\n\r\n",
        dashboard.serving,
        same_origin(&dashboard),
        body.len(),
    ));
    assert!(response.starts_with("HTTP/1.1 400"), "{response}");
    nothing_requested(&root);
}

#[test]
fn an_abort_post_with_a_foreign_origin_is_refused_even_with_a_same_host_referer() {
    let root = scratch("abort-post-origin-over-referer");
    let _lock = katabatic::lock::acquire(&root).unwrap();
    let dashboard = dashboard_with_a_running_child(&root, true);
    let response = post_abort(
        &dashboard,
        &format!(
            "Origin: http://evil.example\r\nReferer: http://{}/\r\n",
            dashboard.serving
        ),
        &abort_body(&page_token(&dashboard)),
    );
    assert!(response.starts_with("HTTP/1.1 403"), "{response}");
    nothing_requested(&root);
}

const ASKED_REQUEST: &str = "01945f2c-0000-7000-8000-0000000000aa";

/// A Dashboard over a status file holding `projects`, with the actions setting as given.
fn dashboard_with_projects(label: &str, projects: Vec<ProjectStatus>, actions: bool) -> Dashboard {
    dashboard_with_projects_at(&scratch(label), label, projects, actions)
}

/// As `dashboard_with_projects`, under a State root the caller already holds.
fn dashboard_with_projects_at(
    root: &PathBuf,
    label: &str,
    projects: Vec<ProjectStatus>,
    actions: bool,
) -> Dashboard {
    status::write(root, fixed_status_time(), &status_of_projects(projects)).unwrap();
    let description = description_with_actions(label, "127.0.0.1:0", actions, false);
    Dashboard::start(root, &["--description", description.to_str().unwrap()])
}

fn project_actions_projects() -> Vec<ProjectStatus> {
    vec![
        project_status("idle-one"),
        ProjectStatus {
            backing_off: Some(BackingOffStatus {
                failures: 2,
                next_trial: None,
            }),
            ..project_status("failing")
        },
        paused_project("napping"),
    ]
}

/// A Project paused until 2026-01-02T03:04:05Z, by a pause file this build could not fully read.
fn paused_project(name: &str) -> ProjectStatus {
    ProjectStatus {
        pause: Some(PauseStatus {
            made: None,
            origin: None,
            ends: "2026-01-02T03:04:05Z".to_string(),
        }),
        ..project_status(name)
    }
}

fn answered_project_request(
    accepted: bool,
    kind: katabatic::requests::Kind,
    target: &str,
) -> Event {
    if accepted {
        Event::RequestAccepted {
            request: ASKED_REQUEST.into(),
            kind: kind.into(),
            target: target.into(),
            origin: katabatic::requests::Origin::Dashboard.into(),
        }
    } else {
        Event::RequestRefused {
            request: ASKED_REQUEST.into(),
            kind: Some(kind.into()),
            target: Some(target.into()),
            origin: Some(katabatic::requests::Origin::Dashboard.into()),
            reason: katabatic::requests::Refusal::Paused.into(),
        }
    }
}

#[test]
fn a_project_post_from_the_projects_page_brings_the_operator_back_to_that_page() {
    for (path, _) in PROJECT_REQUESTS {
        let label = format!("project-post-back-to-projects{}", path.replace('/', "-"));
        let root = scratch(&label);
        let _lock = katabatic::lock::acquire(&root).unwrap();
        let dashboard = dashboard_with_projects_at(&root, &label, project_actions_projects(), true);
        let token = page_token(&dashboard);
        let response = post_to(
            &dashboard,
            path,
            &same_origin(&dashboard),
            &format!("{}&page=projects", project_body(&token)),
        );
        assert!(response.starts_with("HTTP/1.1 303"), "{path}: {response}");
        let id = header_of(&response, "X-Katabatic-Request").unwrap();
        assert_eq!(
            header_of(&response, "Location"),
            Some(format!("/projects?request={id}&{}=failing", &path[1..]).as_str()),
            "{response}"
        );
    }
}

#[test]
fn a_pause_or_resume_post_from_the_projects_page_brings_the_operator_back_to_that_page() {
    let (_root, dashboard) = dashboard_with_an_applied_build("pause-post-back-to-projects", true);
    let token = page_token(&dashboard);
    for path in ["/pause", "/resume"] {
        let response = post_to(
            &dashboard,
            path,
            &same_origin(&dashboard),
            &format!("{}&page=projects", pause_body(&token)),
        );
        assert!(response.starts_with("HTTP/1.1 303"), "{path}: {response}");
        assert_eq!(
            header_of(&response, "Location"),
            Some("/projects"),
            "{path}: {response}"
        );
    }
}

#[test]
fn a_project_post_names_only_the_ledger_or_the_projects_page_to_go_back_to() {
    let (_root, dashboard) = dashboard_with_an_applied_build("pause-post-page-field", true);
    let token = page_token(&dashboard);
    for page in [
        "",
        "ledger",
        "events",
        "//evil.example",
        "/projects",
        "projects%2F..%2F",
    ] {
        let response = post_to(
            &dashboard,
            "/pause",
            &same_origin(&dashboard),
            &format!("{}&page={page}", pause_body(&token)),
        );
        assert!(response.starts_with("HTTP/1.1 303"), "{page}: {response}");
        assert_eq!(
            header_of(&response, "Location"),
            Some("/"),
            "{page}: {response}"
        );
    }
}

/// Each Project action the Dashboard answers with a Request, by the path it posts to.
const PROJECT_REQUESTS: [(&str, katabatic::requests::Kind); 2] = [
    ("/check-now", katabatic::requests::Kind::CheckNow),
    ("/try-again", katabatic::requests::Kind::TryAgain),
];

fn project_body(token: &str) -> String {
    format!("project=failing&token={token}")
}

#[test]
fn an_accepted_project_post_answers_with_the_requests_id_and_writes_it() {
    for (path, kind) in PROJECT_REQUESTS {
        let label = format!("project-post-accepted{}", path.replace('/', "-"));
        let root = scratch(&label);
        let _lock = katabatic::lock::acquire(&root).unwrap();
        let dashboard = dashboard_with_projects_at(&root, &label, project_actions_projects(), true);
        let token = page_token(&dashboard);
        let response = post_to(
            &dashboard,
            path,
            &same_origin(&dashboard),
            &project_body(&token),
        );
        assert!(response.starts_with("HTTP/1.1 303"), "{path}: {response}");
        let id = header_of(&response, "X-Katabatic-Request")
            .unwrap_or_else(|| panic!("{path}: {response}"));
        assert_eq!(
            header_of(&response, "Location"),
            Some(format!("/?request={id}&{}=failing", &path[1..]).as_str()),
            "{response}"
        );
        assert!(body_of(&response).contains(id), "{response}");
        let taken = katabatic::requests::take_up(&root).unwrap();
        assert_eq!(taken.requests.len(), 1, "{taken:?}");
        let request = &taken.requests[0];
        assert_eq!(request.id, id);
        assert_eq!(request.kind, kind);
        assert_eq!(request.target, "failing");
        assert_eq!(request.origin, katabatic::requests::Origin::Dashboard);
    }
}

#[test]
fn a_forged_project_post_is_refused_and_writes_nothing() {
    for (path, _) in PROJECT_REQUESTS {
        let label = format!("project-post-forged{}", path.replace('/', "-"));
        let root = scratch(&label);
        let _lock = katabatic::lock::acquire(&root).unwrap();
        let dashboard = dashboard_with_projects_at(&root, &label, project_actions_projects(), true);
        let token = page_token(&dashboard);
        let other = token.replace(&token[..1], if token.starts_with('0') { "1" } else { "0" });
        let cases = [
            (
                "a foreign Origin",
                "Origin: http://evil.example\r\n".to_string(),
                project_body(&token),
            ),
            (
                "a null Origin",
                "Origin: null\r\n".to_string(),
                project_body(&token),
            ),
            (
                "a foreign Referer",
                "Referer: http://evil.example/page\r\n".to_string(),
                project_body(&token),
            ),
            ("no Origin or Referer", String::new(), project_body(&token)),
            (
                "no token",
                same_origin(&dashboard),
                "project=failing".to_string(),
            ),
            ("an empty token", same_origin(&dashboard), project_body("")),
            (
                "a wrong token",
                same_origin(&dashboard),
                project_body(&other),
            ),
            (
                "a short token",
                same_origin(&dashboard),
                project_body(&token[..63]),
            ),
        ];
        for (what, headers, body) in cases {
            let response = post_to(&dashboard, path, &headers, &body);
            assert!(
                response.starts_with("HTTP/1.1 403"),
                "{path} with {what}: {response}"
            );
            assert!(header_of(&response, "X-Katabatic-Request").is_none());
        }
        nothing_requested(&root);
    }
}

#[test]
fn with_katabatic_not_running_a_project_post_is_refused_as_the_command_would_and_writes_nothing() {
    for (path, _) in PROJECT_REQUESTS {
        let label = format!("project-post-stopped{}", path.replace('/', "-"));
        let root = scratch(&label);
        let dashboard = dashboard_with_projects_at(&root, &label, project_actions_projects(), true);
        let token = page_token(&dashboard);
        let response = post_to(
            &dashboard,
            path,
            &same_origin(&dashboard),
            &project_body(&token),
        );
        assert!(response.starts_with("HTTP/1.1 409"), "{path}: {response}");
        assert!(
            body_of(&response).contains(&format!(
                "Katabatic is not running with the State root {}",
                root.display()
            )),
            "{response}"
        );
        nothing_requested(&root);
    }
}

#[test]
fn with_actions_off_a_project_post_is_refused_and_writes_nothing() {
    for (path, _) in PROJECT_REQUESTS {
        let label = format!("project-post-off{}", path.replace('/', "-"));
        let root = scratch(&label);
        let _lock = katabatic::lock::acquire(&root).unwrap();
        let dashboard =
            dashboard_with_projects_at(&root, &label, project_actions_projects(), false);
        let response = post_to(
            &dashboard,
            path,
            &same_origin(&dashboard),
            "project=failing&token=",
        );
        assert!(response.starts_with("HTTP/1.1 405"), "{path}: {response}");
        nothing_requested(&root);
    }
}

#[test]
fn a_project_post_naming_no_project_is_refused_and_writes_nothing() {
    for (path, _) in PROJECT_REQUESTS {
        let label = format!("project-post-none{}", path.replace('/', "-"));
        let root = scratch(&label);
        let _lock = katabatic::lock::acquire(&root).unwrap();
        let dashboard = dashboard_with_projects_at(&root, &label, project_actions_projects(), true);
        let token = page_token(&dashboard);
        for body in [format!("token={token}"), format!("project=&token={token}")] {
            let response = post_to(&dashboard, path, &same_origin(&dashboard), &body);
            assert!(response.starts_with("HTTP/1.1 400"), "{path}: {response}");
            assert!(
                body_of(&response).contains("names no Project"),
                "{response}"
            );
        }
        nothing_requested(&root);
    }
}

/// A State root whose Applied build holds the fixture description (Project `demo`), and a
/// Dashboard over it. No Katabatic runs: pause and resume do not need one.
fn dashboard_with_an_applied_build(label: &str, actions: bool) -> (PathBuf, Dashboard) {
    let root = scratch(label);
    let build = scratch(&format!("{label}-build"));
    fs::copy(
        Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/description.json"),
        build.join("description.json"),
    )
    .unwrap();
    std::os::unix::fs::symlink(&build, root.join("applied")).unwrap();
    let dashboard = dashboard_with_projects_at(&root, label, project_actions_projects(), actions);
    (root, dashboard)
}

/// The form the lone Pause button sends: no `length` field.
fn pause_body(token: &str) -> String {
    format!("project=demo&token={token}")
}

/// The fixture description's `pause.longest`.
const LONGEST: u64 = 86401;

/// Asserts `ends` is `length` seconds after now, within the seconds the test took.
fn assert_ends_in(ends: SystemTime, length: u64) {
    let from_now = ends
        .duration_since(SystemTime::now())
        .unwrap_or_default()
        .as_secs();
    assert!(
        (length.saturating_sub(10)..=length).contains(&from_now),
        "ends {from_now}s from now, wanted about {length}s"
    );
}

#[test]
fn a_pause_post_with_no_length_pauses_the_project_for_the_longest_pause_without_katabatic() {
    let (root, dashboard) = dashboard_with_an_applied_build("pause-post-longest", true);
    let token = page_token(&dashboard);

    let response = post_to(
        &dashboard,
        "/pause",
        &same_origin(&dashboard),
        &pause_body(&token),
    );

    assert!(response.starts_with("HTTP/1.1 303"), "{response}");
    assert_eq!(header_of(&response, "Location"), Some("/"), "{response}");
    let Some(katabatic::pauses::Found::Known(pause)) = katabatic::pauses::read(&root, "demo")
    else {
        panic!("no pause: {response}");
    };
    assert_eq!(pause.origin, katabatic::requests::Origin::Dashboard);
    assert_ends_in(pause.ends, LONGEST);
    nothing_requested(&root);
}

/// Posts a pause carrying `length`, as a tab opened before the upgrade does, and asserts
/// it is neither refused nor shortened.
fn assert_an_old_tab_pause_lasts_the_longest_pause(label: &str, length: &str) {
    let (root, dashboard) = dashboard_with_an_applied_build(label, true);
    let token = page_token(&dashboard);

    let response = post_to(
        &dashboard,
        "/pause",
        &same_origin(&dashboard),
        &format!("project=demo&length={length}&token={token}"),
    );

    assert!(response.starts_with("HTTP/1.1 303"), "{length}: {response}");
    let Some(katabatic::pauses::Found::Known(pause)) = katabatic::pauses::read(&root, "demo")
    else {
        panic!("{length}: no pause: {response}");
    };
    assert_eq!(pause.origin, katabatic::requests::Origin::Dashboard);
    assert_ends_in(pause.ends, LONGEST);
}

#[test]
fn a_pause_post_from_an_old_tab_carrying_a_valid_length_still_pauses_for_the_longest_pause() {
    assert_an_old_tab_pause_lasts_the_longest_pause("pause-post-length", "1h");
}

#[test]
fn a_pause_post_from_an_old_tab_carrying_a_length_over_the_longest_is_not_refused() {
    assert_an_old_tab_pause_lasts_the_longest_pause("pause-post-long-length", "48h");
}

#[test]
fn a_pause_post_from_an_old_tab_carrying_an_invalid_length_is_not_refused() {
    assert_an_old_tab_pause_lasts_the_longest_pause("pause-post-bad-length", "soon");
}

#[test]
fn a_pause_post_refused_by_the_library_writes_nothing() {
    let (root, dashboard) = dashboard_with_an_applied_build("pause-post-refused", true);
    let token = page_token(&dashboard);
    for (body, status, said) in [
        (
            format!("project=nobody&token={token}"),
            400,
            "there is no Project named nobody".to_string(),
        ),
        (
            format!("project=&token={token}"),
            400,
            "names no Project".to_string(),
        ),
    ] {
        let response = post_to(&dashboard, "/pause", &same_origin(&dashboard), &body);
        assert!(
            response.starts_with(&format!("HTTP/1.1 {status}")),
            "{body}: {response}"
        );
        assert!(body_of(&response).contains(&said), "{body}: {response}");
        assert_eq!(katabatic::pauses::read(&root, "demo"), None);
        assert_eq!(katabatic::pauses::read(&root, "nobody"), None);
    }
}

#[test]
fn a_pause_post_with_nothing_applied_is_refused_and_writes_nothing() {
    let root = scratch("pause-post-unapplied");
    let dashboard = dashboard_with_projects_at(
        &root,
        "pause-post-unapplied",
        project_actions_projects(),
        true,
    );
    let token = page_token(&dashboard);

    let response = post_to(
        &dashboard,
        "/pause",
        &same_origin(&dashboard),
        &pause_body(&token),
    );

    assert!(response.starts_with("HTTP/1.1 409"), "{response}");
    assert!(
        body_of(&response).contains("nothing is Applied"),
        "{response}"
    );
    assert_eq!(katabatic::pauses::read(&root, "demo"), None);
}

#[test]
fn a_resume_post_removes_the_pause_without_katabatic() {
    let (root, dashboard) = dashboard_with_an_applied_build("resume-post", true);
    let token = page_token(&dashboard);
    let paused = post_to(
        &dashboard,
        "/pause",
        &same_origin(&dashboard),
        &pause_body(&token),
    );
    assert!(paused.starts_with("HTTP/1.1 303"), "{paused}");
    assert!(katabatic::pauses::read(&root, "demo").is_some());

    let response = post_to(
        &dashboard,
        "/resume",
        &same_origin(&dashboard),
        &format!("project=demo&token={token}"),
    );

    assert!(response.starts_with("HTTP/1.1 303"), "{response}");
    assert_eq!(header_of(&response, "Location"), Some("/"), "{response}");
    assert_eq!(katabatic::pauses::read(&root, "demo"), None);
}

#[test]
fn a_forged_pause_or_resume_post_is_refused_and_writes_nothing() {
    for path in ["/pause", "/resume"] {
        let label = format!("pause-post-forged{}", path.replace('/', "-"));
        let (root, dashboard) = dashboard_with_an_applied_build(&label, true);
        let token = page_token(&dashboard);
        let other = token.replace(&token[..1], if token.starts_with('0') { "1" } else { "0" });
        let kept = katabatic::pauses::pause(
            &root,
            &katabatic::description::read(&root.join("applied/description.json")).unwrap(),
            "demo",
            None,
            katabatic::requests::Origin::Dashboard,
            SystemTime::now(),
        )
        .unwrap();
        let cases = [
            (
                "a foreign Origin",
                "Origin: http://evil.example\r\n".to_string(),
                pause_body(&token),
            ),
            (
                "a foreign Referer",
                "Referer: http://evil.example/page\r\n".to_string(),
                pause_body(&token),
            ),
            ("no Origin or Referer", String::new(), pause_body(&token)),
            (
                "no token",
                same_origin(&dashboard),
                "project=demo".to_string(),
            ),
            ("a wrong token", same_origin(&dashboard), pause_body(&other)),
        ];
        for (what, headers, body) in cases {
            let response = post_to(&dashboard, path, &headers, &body);
            assert!(
                response.starts_with("HTTP/1.1 403"),
                "{path} with {what}: {response}"
            );
        }
        let found = katabatic::pauses::read(&root, "demo");
        assert!(
            matches!(found, Some(katabatic::pauses::Found::Known(ref p)) if *p == kept),
            "{path} changed the pause: {found:?}"
        );
    }
}

#[test]
fn with_actions_off_a_pause_or_resume_post_is_refused_and_writes_nothing() {
    for path in ["/pause", "/resume"] {
        let label = format!("pause-post-off{}", path.replace('/', "-"));
        let (root, dashboard) = dashboard_with_an_applied_build(&label, false);
        let response = post_to(
            &dashboard,
            path,
            &same_origin(&dashboard),
            "project=demo&token=",
        );
        assert!(response.starts_with("HTTP/1.1 405"), "{path}: {response}");
        assert_eq!(katabatic::pauses::read(&root, "demo"), None);
    }
}

#[test]
fn every_document_declares_its_language_and_keeps_its_content_in_one_app_element() {
    let (root, _, _, _) = root_with_logs();
    let dashboard = dashboard_with_actions_at(&root);
    for path in ["/", &format!("/child/{}", child_id_of(1))] {
        let app = dashboard.get(path);
        assert!(app.starts_with("HTTP/1.1 200"), "{path}: {app}");
        assert!(body_of(&app).contains("<html lang=\"en\""), "{path}: {app}");
        assert_eq!(
            body_of(&app).matches("<div id=\"app\">").count(),
            1,
            "{path}: {app}"
        );
    }
}

#[test]
fn a_through_past_the_depth_cap_answers_to_the_cap_and_says_so() {
    let logs = scratch("through-capped");
    let root = root_with_events(&children_four_to_a_day(1005, &logs));
    let dashboard = plain_dashboard(&root);
    let history = api_history(&dashboard, &format!("size=20&through={}", child_id_of(0)));
    // Children 1004 down to 5 are the thousand newest.
    assert_eq!(
        api_history_numbers(&history),
        (1005..2005).rev().collect::<Vec<_>>()
    );
    assert_eq!(history["capped"], true, "{history}");
    assert_eq!(history["cap"], 1000, "{history}");
    assert_eq!(history["older"], child_id_of(5), "{history}");
}

#[test]
fn a_through_that_reaches_the_oldest_child_ends_the_history_with_no_older_child() {
    let logs = scratch("through-end");
    let root = root_with_events(&children_four_to_a_day(30, &logs));
    let dashboard = plain_dashboard(&root);
    let history = api_history(&dashboard, &format!("size=10&through={}", child_id_of(0)));
    assert_eq!(api_history_numbers(&history).len(), 30);
    assert!(history["older"].is_null(), "{history}");
    assert_eq!(history["capped"], false, "{history}");
}

const ROUTINE_LINE: &str = r#"{"schema":1,"at":"2026-01-03T01:00:00Z","event":"child-claimed","project":"demo","slot":1,"child":7,"childId":"c-7","issue":"212","recordId":"rec-1"}"#;

#[test]
fn the_events_resource_hides_routine_events_unless_routine_is_one() {
    let root = scratch("api-routine");
    seed_event_lines(
        &root,
        &[(
            "2026-01-03.jsonl".into(),
            [ROUTINE_LINE, api_lines()[0]].join("\n"),
        )],
    );
    let dashboard = Dashboard::start(&root, &["--listen", "127.0.0.1:0"]);
    let kinds = |path: &str| -> Vec<String> {
        api_json(&dashboard, path)["events"]
            .as_array()
            .unwrap()
            .iter()
            .map(|event| event["kind"].as_str().unwrap().to_string())
            .collect()
    };

    assert_eq!(kinds("/api/v0/events"), ["child-started"]);
    assert_eq!(kinds("/api/v0/events?routine=0"), ["child-started"]);
    assert_eq!(
        kinds("/api/v0/events?routine=1"),
        ["child-started", "child-claimed"]
    );
}

#[test]
fn the_events_resource_echoes_the_filter_size_and_cursor_it_applied() {
    let root = scratch("api-applied");
    seed_event_lines(
        &root,
        &[("2026-01-03.jsonl".into(), api_lines().join("\n"))],
    );
    let dashboard = Dashboard::start(&root, &["--listen", "127.0.0.1:0"]);
    let applied = |path: &str| {
        let mut page = api_json(&dashboard, path);
        for other in ["events", "projects", "readAny"] {
            page.as_object_mut().unwrap().remove(other);
        }
        page
    };

    assert_eq!(
        applied("/api/v0/events"),
        serde_json::json!({
            "filter": { "project": null, "kind": null, "routine": false },
            "size": 100,
            "before": null,
            "older": null,
        })
    );
    // A project and a kind that name an event are kept; a size is held to the cap; a cursor that
    // names an event is kept.
    assert_eq!(
        applied(
            "/api/v0/events?project=demo&kind=child-started&routine=1&size=1&before=01945f2c-0000-7000-8000-000000000002"
        ),
        serde_json::json!({
            "filter": { "project": "demo", "kind": "child-started", "routine": true },
            "size": 1,
            "before": "01945f2c-0000-7000-8000-000000000002",
            "older": null,
        })
    );
    // What nothing names is dropped, as the page drops it from its links.
    assert_eq!(
        applied(
            "/api/v0/events?project=nowhere&kind=nothing&size=x&before=01945f2c-0000-7000-8000-0000000000aa"
        ),
        serde_json::json!({
            "filter": { "project": null, "kind": null, "routine": false },
            "size": 100,
            "before": null,
            "older": null,
        })
    );
}

/// The status line and typed answer of the events resource over a State root `prepare` has set up.
fn api_unavailable_over(label: &str, prepare: impl FnOnce(&Path)) -> (String, serde_json::Value) {
    let root = scratch(label);
    prepare(&root);
    let dashboard = Dashboard::start(&root, &["--listen", "127.0.0.1:0"]);
    let response = dashboard.get("/api/v0/events");
    assert!(
        response.contains("Content-Type: application/json\r\n"),
        "{response}"
    );
    let status = response.lines().next().unwrap().to_string();
    (status, serde_json::from_str(body_of(&response)).unwrap())
}

#[test]
fn an_events_database_that_cannot_be_read_is_answered_as_a_typed_fact_never_prose() {
    type Prepare<'a> = &'a dyn Fn(&Path);
    let cases: [(&str, Prepare, &str); 4] = [
        ("api-no-database", &|_| {}, "missing"),
        (
            "api-no-views",
            &|root| {
                let db = rusqlite::Connection::open(root.join("katabatic.db")).unwrap();
                db.execute_batch("CREATE TABLE unrelated (x)").unwrap();
            },
            "no-views",
        ),
        (
            "api-unopenable",
            &|root| {
                fs::write(
                    root.join("katabatic.db"),
                    "this is not a database".repeat(100),
                )
                .unwrap();
            },
            "unopenable",
        ),
        (
            "api-unreadable",
            &|root| {
                let db = rusqlite::Connection::open(root.join("katabatic.db")).unwrap();
                db.execute_batch(
                    "CREATE VIEW events_v1 AS SELECT 1 AS x; CREATE VIEW children_v1 AS SELECT 1 AS x;",
                )
                .unwrap();
            },
            "unreadable",
        ),
    ];
    for (label, prepare, case) in cases {
        let (status, answer) = api_unavailable_over(label, prepare);
        assert!(status.starts_with("HTTP/1.1 503"), "{label}: {status}");
        assert_eq!(
            answer,
            serde_json::json!({ "unavailable": case }),
            "{label}"
        );
    }
}

#[test]
fn the_events_resource_names_the_projects_it_knew_and_whether_any_row_was_read() {
    let root = scratch("api-projects-read-any");
    status::write(
        &root,
        fixed_status_time(),
        &status_of_projects(vec![project_status("quiet")]),
    )
    .unwrap();
    seed_event_lines(
        &root,
        &[("2026-01-03.jsonl".into(), api_lines().join("\n"))],
    );
    let dashboard = Dashboard::start(&root, &["--listen", "127.0.0.1:0"]);

    let page = api_json(&dashboard, "/api/v0/events");

    assert_eq!(page["projects"], serde_json::json!(["demo", "quiet"]));
    assert_eq!(page["readAny"], true);

    // Rows hidden as routine were still read; an empty database read none.
    let routine_only = scratch("api-read-any-routine");
    seed_event_lines(
        &routine_only,
        &[("2026-01-03.jsonl".into(), ROUTINE_LINE.to_string())],
    );
    let dashboard = Dashboard::start(&routine_only, &["--listen", "127.0.0.1:0"]);
    let page = api_json(&dashboard, "/api/v0/events");
    assert_eq!(page["events"], serde_json::json!([]));
    assert_eq!(page["readAny"], true);
    assert_eq!(page["projects"], serde_json::json!(["demo"]));

    let empty = scratch("api-read-any-empty");
    seed_event_lines(&empty, &[]);
    let dashboard = Dashboard::start(&empty, &["--listen", "127.0.0.1:0"]);
    let page = api_json(&dashboard, "/api/v0/events");
    assert_eq!(page["readAny"], false);
    assert_eq!(page["projects"], serde_json::json!([]));
}

/// Thirty events on two Projects: every fifth a routine `child-claimed`, the rest of kinds this
/// build does not know, named `n-<number>` so the events can be told apart.
fn parity_lines() -> String {
    (0..30)
        .map(|n| {
            let project = ["a", "b", "a"][n % 3];
            let event = if n % 5 == 4 {
                "child-claimed".to_string()
            } else {
                format!("n-{n}")
            };
            format!(
                r#"{{"schema":1,"at":"2026-01-03T01:00:{n:02}Z","event":"{event}","project":"{project}","slot":1,"child":{n},"childId":"c-{n}","issue":"1","recordId":"r"}}"#
            )
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// Where in write order the event that `seed_event_lines` gave `id` came: its first is 0.
fn written_position(id: &str) -> usize {
    usize::from_str_radix(id.rsplit('-').next().unwrap(), 16).unwrap() - 1
}

/// The identity `seed_event_lines` gave the event written `position`th, from 0.
fn written_id(position: usize) -> String {
    format!("01945f2c-0000-7000-8000-{:012x}", position + 1)
}

/// The write positions of the events an events answer lists, in the order listed.
fn listed(page: &serde_json::Value) -> Vec<usize> {
    let events = page["events"].as_array().unwrap();
    events
        .iter()
        .map(|event| written_position(event["id"].as_str().unwrap()))
        .collect()
}

/// The write position of the event an events answer offers older events after, if it offers any.
fn older_position(page: &serde_json::Value) -> Option<usize> {
    page["older"].as_str().map(written_position)
}

/// The `event` each unknown event an events answer lists names, in the order listed.
fn listed_names(page: &serde_json::Value) -> Vec<String> {
    let events = page["events"].as_array().unwrap();
    events
        .iter()
        .map(|event| event["event"].as_str().unwrap().to_string())
        .collect()
}

#[test]
fn the_events_resource_selects_by_project_kind_routine_size_and_cursor() {
    let root = scratch("api-selection");
    seed_event_lines(&root, &[("2026-01-03.jsonl".into(), parity_lines())]);
    let dashboard = Dashboard::start(&root, &["--listen", "127.0.0.1:0"]);
    // Written `n`th: of Project `a` unless `n % 3 == 1`, routine when `n % 5 == 4`, else the
    // unknown kind `n-<n>`.
    let newest_first = |below: usize, keep: &dyn Fn(usize) -> bool| -> Vec<usize> {
        (0..below).rev().filter(|&n| keep(n)).collect()
    };
    let (unfiltered, everything) = (
        newest_first(30, &|n| n % 5 != 4),
        newest_first(30, &|_| true),
    );
    let cases: Vec<(String, Vec<usize>, Option<usize>)> = vec![
        // Routine events stay hidden unless asked for, or unless their own kind is.
        ("".into(), unfiltered.clone(), None),
        ("?routine=1".into(), everything, None),
        (
            "?project=a".into(),
            newest_first(30, &|n| n % 3 != 1 && n % 5 != 4),
            None,
        ),
        (
            "?project=b&routine=1".into(),
            newest_first(30, &|n| n % 3 == 1),
            None,
        ),
        ("?kind=n-3".into(), vec![3], None),
        (
            "?kind=child-claimed".into(),
            newest_first(30, &|n| n % 5 == 4),
            None,
        ),
        ("?project=a&kind=n-2".into(), vec![2], None),
        // What names no Project and no kind is dropped, so nothing is filtered.
        (
            "?project=nowhere&kind=nothing".into(),
            unfiltered.clone(),
            None,
        ),
        ("?size=7".into(), vec![28, 27, 26, 25, 23, 22, 21], Some(21)),
        (
            "?size=7&routine=1".into(),
            vec![29, 28, 27, 26, 25, 24, 23],
            Some(23),
        ),
        // Exactly the 24 events there are, so nothing older follows the last one.
        ("?size=24".into(), unfiltered.clone(), None),
        ("?size=23".into(), unfiltered[..23].to_vec(), Some(1)),
        ("?size=0".into(), unfiltered.clone(), None),
        ("?size=junk".into(), unfiltered.clone(), None),
        ("?size=1000".into(), unfiltered.clone(), None),
        // The cursor is the 20th event written, the 19th from 0, which is routine and hidden.
        (
            format!("?size=5&before={}", written_id(19)),
            vec![18, 17, 16, 15, 13],
            Some(13),
        ),
        (
            format!("?size=5&project=a&before={}", written_id(19)),
            vec![18, 17, 15, 12, 11],
            Some(11),
        ),
        (
            format!("?size=500&before={}", written_id(2)),
            vec![1, 0],
            None,
        ),
        (format!("?size=5&before={}", written_id(0)), vec![], None),
        // A cursor naming no event, and one that is not an identity: the first page.
        (
            format!("?size=5&before={}", written_id(98)),
            vec![28, 27, 26, 25, 23],
            Some(23),
        ),
        (
            "?size=5&before=nonsense".into(),
            vec![28, 27, 26, 25, 23],
            Some(23),
        ),
    ];
    for (query, shown, older) in cases {
        let page = api_json(&dashboard, &format!("/api/v0/events{query}"));

        assert_eq!(listed(&page), shown, "{query}");
        assert_eq!(older_position(&page), older, "{query}");
    }
}

#[test]
fn the_events_resource_names_each_event_of_a_kind_it_lists_by_that_kind() {
    let root = scratch("api-selection-names");
    seed_event_lines(&root, &[("2026-01-03.jsonl".into(), parity_lines())]);
    let dashboard = Dashboard::start(&root, &["--listen", "127.0.0.1:0"]);

    let page = api_json(&dashboard, "/api/v0/events?project=a&size=3");

    assert_eq!(listed_names(&page), ["n-27", "n-26", "n-23"]);
}

#[test]
fn the_events_resource_lists_the_newest_first_across_day_files_and_only_the_latest() {
    const LIMIT: usize = 100;
    let older: String = (0..LIMIT)
        .map(|n| {
            event_line(
                &format!("2026-01-01T00:00:{:02}Z", n % 60),
                &format!("old-{n}"),
            )
        })
        .collect();
    let newer: String = (0..5)
        .map(|n| event_line(&format!("2026-01-02T00:00:0{n}Z"), &format!("new-{n}")))
        .collect();
    let root = scratch("api-day-files");
    seed_event_lines(
        &root,
        &[
            ("2026-01-02.jsonl".into(), newer),
            ("2026-01-01.jsonl".into(), older),
        ],
    );
    let dashboard = Dashboard::start(&root, &["--listen", "127.0.0.1:0"]);

    let page = api_json(&dashboard, "/api/v0/events");

    let expected: Vec<String> = (0..5)
        .rev()
        .map(|n| format!("new-{n}"))
        .chain((5..LIMIT).rev().map(|n| format!("old-{n}")))
        .collect();
    assert_eq!(listed_names(&page), expected);
    // `old-5` is the 6th written, and `old-4` is not listed.
    assert_eq!(older_position(&page), Some(5));
}

/// One day's file of `count` events named `n-0`, `n-1`, ... in write order.
fn numbered_events(count: usize) -> Vec<(String, String)> {
    let lines: String = (0..count)
        .map(|n| event_line("2026-01-02T00:00:00Z", &format!("n-{n}")))
        .collect();
    vec![("2026-01-02.jsonl".into(), lines)]
}

#[test]
fn the_events_resource_pages_a_hundred_at_a_time_to_the_oldest() {
    let root = scratch("api-hundreds");
    seed_event_lines(&root, &numbered_events(250));
    let dashboard = Dashboard::start(&root, &["--listen", "127.0.0.1:0"]);

    let first = api_json(&dashboard, "/api/v0/events");
    assert_eq!(listed(&first), (150..250).rev().collect::<Vec<_>>());
    assert_eq!(first["older"], "01945f2c-0000-7000-8000-000000000097");

    let before = first["older"].as_str().unwrap();
    let second = api_json(&dashboard, &format!("/api/v0/events?before={before}"));
    assert_eq!(listed(&second), (50..150).rev().collect::<Vec<_>>());
    assert_eq!(second["before"], before);

    let before = second["older"].as_str().unwrap();
    let third = api_json(&dashboard, &format!("/api/v0/events?before={before}"));
    assert_eq!(listed(&third), (0..50).rev().collect::<Vec<_>>());
    assert_eq!(third["older"], serde_json::Value::Null);
}

#[test]
fn a_cursor_on_the_oldest_event_has_nothing_older_and_is_kept() {
    let root = scratch("api-no-older");
    seed_event_lines(&root, &numbered_events(3));
    let dashboard = Dashboard::start(&root, &["--listen", "127.0.0.1:0"]);

    let page = api_json(
        &dashboard,
        "/api/v0/events?before=01945f2c-0000-7000-8000-000000000001",
    );

    assert_eq!(page["events"], serde_json::json!([]));
    assert_eq!(page["before"], "01945f2c-0000-7000-8000-000000000001");
    assert_eq!(page["older"], serde_json::Value::Null);
}

#[test]
fn the_events_resource_holds_the_size_to_a_thousand_and_a_bad_one_to_a_hundred() {
    let root = scratch("api-size");
    seed_event_lines(&root, &numbered_events(1100));
    let dashboard = Dashboard::start(&root, &["--listen", "127.0.0.1:0"]);
    let answer = |query: &str| {
        let page = api_json(&dashboard, &format!("/api/v0/events{query}"));
        (
            page["events"].as_array().unwrap().len(),
            page["size"].clone(),
        )
    };

    assert_eq!(answer("?size=5000"), (1000, 1000.into()));
    assert_eq!(answer("?size=99999999999999999999999"), (1000, 1000.into()));
    assert_eq!(answer("?size=1000"), (1000, 1000.into()));
    assert_eq!(answer("?size=7"), (7, 7.into()));
    for bad in ["0", "", "-5", "ten", "1e3", "+7", "7.5"] {
        assert_eq!(answer(&format!("?size={bad}")), (100, 100.into()), "{bad}");
    }
}

#[test]
fn a_malformed_or_unknown_before_is_ignored_and_the_first_page_answers() {
    let root = scratch("api-before-bad");
    seed_event_lines(&root, &numbered_events(250));
    let dashboard = Dashboard::start(&root, &["--listen", "127.0.0.1:0"]);
    let first = listed(&api_json(&dashboard, "/api/v0/events"));
    assert_eq!(first.len(), 100);

    for bad in [
        "",
        "junk",
        "0000000000",
        "01945f2c-0000-7000-8000-00000000009",
        "01945f2c-0000-7000-8000-00000000009g",
        "01945F2C-0000-7000-8000-000000000097",
        "01945f2c-0000-4000-8000-000000000097",
        "01945f2c-0000-7000-c000-000000000097",
        // Well formed, but names no row.
        "01945f2c-0000-7000-8000-000000000fff",
        "01945f2c-0000-7000-8000-000000000000",
        "ffffffff-ffff-7fff-bfff-ffffffffffff",
    ] {
        let page = api_json(&dashboard, &format!("/api/v0/events?before={bad}"));

        assert_eq!(listed(&page), first, "before={bad}");
        assert_eq!(page["before"], serde_json::Value::Null, "before={bad}");
    }
}

/// One file of events `n-0`, `n-1`, ...: those below `split` of Project `old`, the rest `new`.
fn two_projects(split: usize, total: usize, old: &str, new: &str) -> Vec<(String, String)> {
    let lines: String = (0..total)
        .map(|n| {
            let project = if n < split { old } else { new };
            format!(
                "{{\"schema\":1,\"at\":\"2026-01-02T00:00:00Z\",\"event\":\"n-{n}\",\"project\":\"{project}\"}}\n"
            )
        })
        .collect();
    vec![("2026-01-02.jsonl".into(), lines)]
}

#[test]
fn a_project_filter_pages_to_the_last_page_and_a_page_that_fills_exactly_offers_no_more() {
    let root = scratch("api-project-pages");
    seed_event_lines(&root, &two_projects(30, 60, "b", "a"));
    let dashboard = Dashboard::start(&root, &["--listen", "127.0.0.1:0"]);
    let query = "project=a&size=10";

    let first = api_json(&dashboard, &format!("/api/v0/events?{query}"));
    assert_eq!(listed(&first), (50..60).rev().collect::<Vec<_>>());
    // The last event listed is written 51st.
    assert_eq!(first["older"], written_id(50));
    let second = api_json(
        &dashboard,
        &format!("/api/v0/events?{query}&before={}", written_id(50)),
    );
    assert_eq!(listed(&second), (40..50).rev().collect::<Vec<_>>());
    assert_eq!(second["filter"]["project"], "a");
    assert_eq!(second["size"], 10);
    // Page four is the last one.
    let last = api_json(
        &dashboard,
        &format!("/api/v0/events?{query}&before={}", written_id(40)),
    );
    assert_eq!(listed(&last), (30..40).rev().collect::<Vec<_>>());
    assert_eq!(last["older"], serde_json::Value::Null);
    let exact = api_json(&dashboard, "/api/v0/events?project=a&size=30");
    assert_eq!(listed(&exact).len(), 30);
    assert_eq!(exact["older"], serde_json::Value::Null);
}

#[test]
fn a_project_with_nothing_older_is_still_the_filter_on_an_older_page() {
    let root = scratch("api-older-known");
    seed_event_lines(&root, &two_projects(30, 60, "b", "a"));
    let dashboard = Dashboard::start(&root, &["--listen", "127.0.0.1:0"]);

    let page = api_json(
        &dashboard,
        &format!("/api/v0/events?project=a&before={}", written_id(30)),
    );

    // Project `a` is kept, not dropped: dropping it would list `b`'s older events.
    assert_eq!(page["filter"]["project"], "a");
    assert_eq!(page["events"], serde_json::json!([]));
    assert_eq!(page["older"], serde_json::Value::Null);
    assert_eq!(page["before"], written_id(30));
}

/// Lines no typed `Writer` builds: an unknown field, an unknown kind, a field of any shape.
fn unknown_field_events() -> Vec<(String, String)> {
    let lines = [
        r#"{"schema":1,"at":"2026-01-03T01:00:00Z","event":"child-started","project":"demo","slot":1,"child":7,"childId":"01945f2c-0000-7000-8000-000000000007","kind":"work","futureEventField":"ignored-by-nobody","childLog":"/var/lib/katabatic/projects/demo/logs/child-7.log"}"#,
        r#"{"schema":1,"at":"2026-01-03T01:00:01Z","event":"sleeping-on-it","project":"demo","slot":1,"child":7,"childId":"01945f2c-0000-7000-8000-000000000007","depth":{"layers":3},"note":"a <b>future</b> event"}"#,
        r#"{"schema":1,"at":"2026-01-03T01:00:02Z","event":"child-ended","project":"demo","slot":1,"child":7,"childId":"01945f2c-0000-7000-8000-000000000007","outcome":"complete","futureEventField":["a","b"]}"#,
    ];
    vec![("2026-01-03.jsonl".into(), lines.join("\n"))]
}

#[test]
fn events_with_unknown_fields_and_kinds_are_listed_as_events_not_as_raw_lines() {
    let root = scratch("api-unknown-fields");
    seed_event_lines(&root, &unknown_field_events());
    let dashboard = Dashboard::start(&root, &["--listen", "127.0.0.1:0"]);

    let page = api_json(&dashboard, "/api/v0/events");

    let kinds: Vec<&str> = page["events"]
        .as_array()
        .unwrap()
        .iter()
        .map(|event| event["kind"].as_str().unwrap())
        .collect();
    // The last of them lacks what a `child-ended` needs, so it is read as nothing this build knows.
    assert_eq!(kinds, ["unreadable", "unknown", "child-started"]);
    assert_eq!(page["events"][1]["event"], "sleeping-on-it");
    // The field this build has no use for is not an obstacle to the event it is on.
    assert_eq!(page["events"][2]["project"], "demo");
    assert_eq!(page["events"][2]["child"], 7);
}

#[test]
fn a_line_whose_schema_marker_is_another_number_absent_or_of_the_wrong_type_arrives_as_its_line() {
    let lines = [
        r#"{"schema":2,"at":"2026-01-03T01:00:00Z","event":"child-started","project":"demo","note":"<b>raw & unescaped</b>"}"#,
        r#"{"at":"2026-01-03T01:00:01Z","event":"no-marker-at-all"}"#,
        r#"{"schema":"1","at":"2026-01-03T01:00:02Z","event":"marker-of-the-wrong-type"}"#,
    ];
    let root = scratch("api-markers");
    seed_event_lines(&root, &[("2026-01-03.jsonl".into(), lines.join("\n"))]);
    let dashboard = Dashboard::start(&root, &["--listen", "127.0.0.1:0"]);

    let page = api_json(&dashboard, "/api/v0/events");

    let arrived: Vec<(&str, &str)> = page["events"]
        .as_array()
        .unwrap()
        .iter()
        .map(|event| {
            (
                event["kind"].as_str().unwrap(),
                event["line"].as_str().unwrap(),
            )
        })
        .collect();
    assert_eq!(
        arrived,
        [
            ("not-built-for", lines[2]),
            ("not-built-for", lines[1]),
            ("not-built-for", lines[0]),
        ]
    );
}

#[test]
fn a_torn_last_line_arrives_as_its_line_while_the_others_arrive_as_events() {
    let root = scratch("api-torn");
    let whole = event_line("2026-01-02T00:00:00Z", "stopping");
    seed_event_lines(
        &root,
        &[("2026-01-02.jsonl".into(), format!("{whole}{whole}"))],
    );
    let torn = "{\"schema\":1,\"at\":\"2026-01-02T00:00:01Z\",\"event\":\"chi";
    seed_torn_row(
        &root,
        "01945f2c-0000-7000-8000-000000000003",
        "2026-01-02T00:00:01Z",
        torn,
    );
    let dashboard = Dashboard::start(&root, &["--listen", "127.0.0.1:0"]);

    let page = api_json(&dashboard, "/api/v0/events");

    let kinds: Vec<&str> = page["events"]
        .as_array()
        .unwrap()
        .iter()
        .map(|event| event["kind"].as_str().unwrap())
        .collect();
    assert_eq!(kinds, ["not-json", "stopping", "stopping"]);
    assert_eq!(page["events"][0]["line"], torn);
}

#[test]
fn an_events_directory_that_cannot_be_listed_beside_the_database_changes_nothing() {
    let root = scratch("api-unlistable-events");
    seed_events(&root, &[("2026-01-03T00:00:00Z", Event::Stopping)]);
    // A file cannot be listed as a directory, whoever runs the test.
    fs::write(root.join("events"), "").unwrap();
    let dashboard = Dashboard::start(&root, &["--listen", "127.0.0.1:0"]);

    let page = api_json(&dashboard, "/api/v0/events");

    assert_eq!(page["events"].as_array().unwrap().len(), 1, "{page}");
    assert_eq!(page["events"][0]["kind"], "stopping");
    assert_eq!(page["readAny"], true);
}

#[test]
fn the_events_resource_reads_the_database_not_the_events_files() {
    let root = scratch("api-from-database");
    seed_events(
        &root,
        &[
            ("2026-01-02T03:00:00Z", Event::Stopping),
            ("2026-01-03T04:00:00Z", Event::Stopping),
        ],
    );
    plant_events_file(&root);
    let dashboard = Dashboard::start(&root, &["--listen", "127.0.0.1:0"]);

    let page = api_json(&dashboard, "/api/v0/events?routine=1");

    let kinds: Vec<&str> = page["events"]
        .as_array()
        .unwrap()
        .iter()
        .map(|event| event["kind"].as_str().unwrap())
        .collect();
    assert_eq!(kinds, ["stopping", "stopping"]);
    assert_eq!(page["events"][0]["at"], 1_767_412_800_i64);
    assert_eq!(page["projects"], serde_json::json!([]));
    assert!(!page.to_string().contains(BOGUS_EVENT), "{page}");
}

#[test]
fn the_events_resource_filtered_to_a_project_lists_the_requests_aimed_at_it() {
    use katabatic::requests::Kind;
    let root = root_with_events(&[
        // A Project the feed has an event of its own for is one the filter knows.
        (
            ago(400),
            Event::Resumed {
                project: "demo".into(),
            },
        ),
        (
            ago(300),
            answered_project_request(true, Kind::CheckNow, "demo"),
        ),
        (
            ago(200),
            answered_project_request(true, Kind::CheckNow, "other"),
        ),
        (
            ago(100),
            answered_project_request(true, Kind::Abort, "demo-1"),
        ),
    ]);
    let dashboard = Dashboard::start(&root, &["--listen", "127.0.0.1:0"]);

    let page = api_json(&dashboard, "/api/v0/events?project=demo");

    assert_eq!(page["filter"]["project"], "demo");
    let aimed: Vec<(&str, &str)> = page["events"]
        .as_array()
        .unwrap()
        .iter()
        .map(|event| {
            (
                event["kind"].as_str().unwrap(),
                event["target"].as_str().unwrap_or(""),
            )
        })
        .collect();
    assert_eq!(aimed, [("request-accepted", "demo"), ("resumed", "")]);
}

#[test]
fn an_event_of_a_child_arrives_with_the_identity_it_was_written_with() {
    let new_id = "01945f2c-0000-7000-8000-0000000000a0";
    let root = scratch("api-child-identity");
    seed_events(
        &root,
        &[
            (
                "2026-01-02T03:00:00Z",
                child_started_with_log("demo", 0, "/logs/a.log"),
            ),
            (
                "2026-01-02T03:01:00Z",
                child_ended_event("demo", 0, "/logs/a.log", None, &[]),
            ),
            // The number starts again, as another Child.
            (
                "2026-01-02T04:00:00Z",
                with_child_id(child_started_with_log("demo", 0, "/logs/b.log"), new_id),
            ),
            (
                "2026-01-02T04:01:00Z",
                with_child_id(
                    child_ended_event("demo", 0, "/logs/b.log", None, &[]),
                    new_id,
                ),
            ),
            ("2026-01-03T03:00:00Z", child_not_started_event("demo", 8)),
            (
                "2026-01-03T05:00:00Z",
                Event::LeftoverChildEnded {
                    project: "demo".into(),
                    slot: 1,
                    child: 3,
                    child_id: Some(child_id_of(3)),
                    child_log: "/logs/a.log".into(),
                    issue: None,
                },
            ),
        ],
    );
    let dashboard = Dashboard::start(&root, &["--listen", "127.0.0.1:0"]);

    let page = api_json(&dashboard, "/api/v0/events");

    let named: Vec<(&str, serde_json::Value)> = page["events"]
        .as_array()
        .unwrap()
        .iter()
        .map(|event| (event["kind"].as_str().unwrap(), event["childId"].clone()))
        .collect();
    assert_eq!(
        named,
        [
            ("leftover-child-ended", child_id_of(3).into()),
            // The identity is given; that this Child has no page is for the reader to know.
            ("child-not-started", child_id_of(8).into()),
            ("child-ended", new_id.into()),
            ("child-started", new_id.into()),
            ("child-ended", child_id_of(0).into()),
            ("child-started", child_id_of(0).into()),
        ]
    );
}

#[test]
fn an_event_written_with_no_child_identity_arrives_with_none() {
    let lines = concat!(
        r#"{"schema":1,"at":"2026-01-02T03:00:00Z","event":"child-started","project":"demo","child":3,"childLog":"/logs/a.log"}"#,
        "\n",
        r#"{"schema":1,"at":"2026-01-02T05:00:00Z","event":"leftover-child-gone","project":"demo","child":3}"#,
        "\n",
    );
    let root = scratch("api-no-child-identity");
    seed_event_lines(&root, &[("2026-01-02.jsonl".into(), lines.into())]);
    let dashboard = Dashboard::start(&root, &["--listen", "127.0.0.1:0"]);

    let page = api_json(&dashboard, "/api/v0/events");

    // A line this build does not read as an event is an `unknown` one and names no identity.
    for event in page["events"].as_array().unwrap() {
        assert!(event["childId"].is_null(), "{event}");
    }
    assert_eq!(page["events"].as_array().unwrap().len(), 2);
}

#[test]
fn the_events_resource_keeps_a_project_only_the_status_file_names() {
    let root = scratch("api-status-project");
    status::write(
        &root,
        fixed_status_time(),
        &status_of_projects(vec![project_status("quiet")]),
    )
    .unwrap();
    seed_event_lines(
        &root,
        &[("2026-01-03.jsonl".into(), api_lines().join("\n"))],
    );
    let dashboard = Dashboard::start(&root, &["--listen", "127.0.0.1:0"]);

    // A Project with no event is still one the filter knows, and lists none.
    let page = api_json(&dashboard, "/api/v0/events?project=quiet");
    assert_eq!(page["filter"]["project"], "quiet");
    assert_eq!(page["events"], serde_json::json!([]));
    // One neither names is dropped, so every event is listed.
    let page = api_json(&dashboard, "/api/v0/events?project=ghost");
    assert_eq!(page["filter"]["project"], serde_json::Value::Null);
    assert_eq!(listed(&page), [1, 0]);
}

#[test]
fn the_live_resource_with_no_status_file_says_it_is_missing() {
    let root = scratch("api-live-missing");
    let dashboard = Dashboard::start(&root, &["--listen", "127.0.0.1:0"]);
    let mut live = api_json(&dashboard, "/api/v0/live");
    // The list is unavailable and so has no `ETag`, yet its version is given: it moves once the
    // database starts to answer.
    let versions = live.as_object_mut().unwrap().remove("versions").unwrap();
    let tag = versions["events"].as_str().unwrap();
    assert!(
        tag.len() == 18 && tag.starts_with('"') && tag.ends_with('"'),
        "{tag}"
    );
    assert_eq!(
        live,
        serde_json::json!({
            "status": { "unreadable": "missing" },
            "actions": false,
            "pool": null,
            "children": [],
            "events": { "unavailable": "missing" },
            "usage": { "unavailable": "missing" },
            "projects": [],
        })
    );
}

#[test]
fn the_live_resource_says_a_status_file_that_cannot_be_read_is_not_json_or_unreadable() {
    type Prepare<'a> = &'a dyn Fn(&Path);
    let cases: [(&str, Prepare, &str); 2] = [
        (
            "api-live-not-json",
            &|root| fs::write(root.join(status::FILE), "{not json").unwrap(),
            "not-json",
        ),
        // A directory where the file belongs is found but cannot be read.
        (
            "api-live-unreadable",
            &|root| fs::create_dir(root.join(status::FILE)).unwrap(),
            "unreadable",
        ),
    ];
    for (label, prepare, why) in cases {
        let root = scratch(label);
        prepare(&root);
        let dashboard = Dashboard::start(&root, &["--listen", "127.0.0.1:0"]);
        let live = api_json(&dashboard, "/api/v0/live");
        assert_eq!(live["status"], serde_json::json!({ "unreadable": why }));
        assert_eq!(live["projects"], serde_json::json!([]), "{label}");
    }
}

fn epoch_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs()
}

#[test]
fn the_live_resource_gives_when_the_status_was_written_and_its_age_in_seconds() {
    let root = scratch("api-live-age");
    status::write(&root, seconds_ago(90), &status_of_projects(vec![])).unwrap();
    let dashboard = Dashboard::start(&root, &["--listen", "127.0.0.1:0"]);
    let before = epoch_now();
    let live = api_json(&dashboard, "/api/v0/live");
    let after = epoch_now();

    let written = live["status"]["written"].as_u64().unwrap();
    let age = live["status"]["age"].as_u64().unwrap();
    assert!((before - 90..=after - 90).contains(&written), "{live}");
    assert!((90..=after - written).contains(&age), "{live}");
    assert_eq!(live["status"].as_object().unwrap().len(), 2, "{live}");
}

#[test]
fn the_live_resource_gives_no_age_for_a_status_with_no_time_and_none_for_one_from_the_future() {
    let root = scratch("api-live-no-time");
    fs::write(
        root.join(status::FILE),
        r#"{"at":"yesterday","projects":[]}"#,
    )
    .unwrap();
    let dashboard = Dashboard::start(&root, &["--listen", "127.0.0.1:0"]);
    let live = api_json(&dashboard, "/api/v0/live");
    assert_eq!(
        live["status"],
        serde_json::json!({ "written": null, "age": null })
    );

    let root = scratch("api-live-future");
    let ahead = SystemTime::now() + Duration::from_secs(3600);
    status::write(&root, ahead, &status_of_projects(vec![])).unwrap();
    let dashboard = Dashboard::start(&root, &["--listen", "127.0.0.1:0"]);
    let live = api_json(&dashboard, "/api/v0/live");
    assert_eq!(live["status"]["age"], 0, "{live}");
    assert!(live["status"]["written"].as_u64().unwrap() > epoch_now());
}

/// Projects whose Holds and pause are every shape the writer gives them; `live_projects` is what
/// the Live resource answers for them.
fn api_live_projects() -> Vec<ProjectStatus> {
    use katabatic::events::{ClaimedIssue, CredentialFile};
    vec![
        project_status("quiet"),
        ProjectStatus {
            enabled: false,
            asleep: true,
            held: vec![
                HeldCause::Credentials {
                    need: vec![vec!["A".into(), "B".into()], vec!["C".into()]],
                    files: vec![CredentialFile {
                        path: "/etc/keys".into(),
                        problem: "malformed".into(),
                        line: Some(3),
                    }],
                },
                HeldCause::ForeignClaim {
                    issues: vec![ClaimedIssue {
                        kind: "github".into(),
                        issue: "42".into(),
                    }],
                    history: "not-katabatic".into(),
                    stamped_at: Some("2026-01-02T03:04:05Z".into()),
                },
                HeldCause::Box,
                HeldCause::Runtime {
                    reason: "docker is down".into(),
                },
                HeldCause::ModelAccount,
            ],
            ..project_status("held")
        },
        ProjectStatus {
            pause: Some(PauseStatus {
                made: Some("2026-01-02T00:00:00Z".into()),
                origin: Some(katabatic::requests::Origin::Cli {
                    user: "operator".into(),
                }),
                ends: "2026-01-02T03:04:05Z".into(),
            }),
            ..project_status("napping")
        },
        paused_project("partial"),
    ]
}

#[test]
fn the_live_resource_gives_each_project_with_its_holds_and_pause_as_facts() {
    let root = scratch("api-live-projects");
    write_live_pause_files(&root);
    let dashboard =
        dashboard_with_projects_at(&root, "api-live-projects", api_live_projects(), true);
    let live = api_json(&dashboard, "/api/v0/live");

    assert_eq!(live["actions"], true);
    assert_eq!(
        // Only what this test is about; the rest of a Project's state has its own.
        serde_json::Value::Array(
            live["projects"]
                .as_array()
                .unwrap()
                .iter()
                .map(|project| {
                    let kept = ["name", "enabled", "asleep", "held", "pause"];
                    let facts = project.as_object().unwrap().iter();
                    let facts = facts.filter(|(name, _)| kept.contains(&name.as_str()));
                    serde_json::Value::Object(facts.map(|(k, v)| (k.clone(), v.clone())).collect())
                })
                .collect()
        ),
        serde_json::json!([
            { "name": "quiet", "enabled": true, "asleep": false, "held": [], "pause": null },
            {
                "name": "held", "enabled": false, "asleep": true, "pause": null,
                "held": [
                    {
                        "cause": "credentials",
                        "need": [["A", "B"], ["C"]],
                        "files": [{ "path": "/etc/keys", "problem": "malformed", "line": 3 }],
                    },
                    {
                        "cause": "foreign-claim",
                        "issues": [{ "kind": "github", "issue": 42 }],
                        "history": "not-katabatic",
                        "stampedAt": 1_767_323_045,
                    },
                    { "cause": "box" },
                    { "cause": "runtime" },
                    { "cause": "model-account" },
                ],
            },
            {
                "name": "napping", "enabled": true, "asleep": false, "held": [],
                "pause": {
                    "made": 1_767_312_000,
                    "origin": { "via": "cli", "user": "operator" },
                    "ends": FAR_FUTURE,
                },
            },
            {
                "name": "partial", "enabled": true, "asleep": false, "held": [],
                "pause": { "made": null, "origin": null, "ends": FAR_FUTURE },
            },
        ])
    );
}

#[test]
fn the_live_resource_gives_a_hold_cause_it_has_no_case_for_as_unknown_with_its_word() {
    let root = scratch("api-live-unknown");
    fs::write(
        root.join(status::FILE),
        r#"{"schema":1,"at":"2026-01-02T03:04:05Z","projects":[{"name":"odd","enabled":true,
            "held":[
                {"cause":"from-the-future","see":"https://forge.test/x","since":"2026-01-02T03:04:05Z"},
                {"cause":7},
                {"cause":"see https://forge.test/<b>x</b>"},
                {"no":"cause"}
            ]}]}"#,
    )
    .unwrap();
    let dashboard = Dashboard::start(&root, &["--listen", "127.0.0.1:0"]);
    let live = api_json(&dashboard, "/api/v0/live");

    assert_eq!(
        live["projects"][0]["held"],
        serde_json::json!([
            { "cause": "unknown", "name": "from-the-future" },
            { "cause": "unknown", "name": null },
            { "cause": "unknown", "name": null },
            { "cause": "unknown", "name": null },
        ])
    );
}

#[test]
fn the_live_resource_gives_a_pause_file_with_an_origin_it_has_no_case_for_by_its_end_alone() {
    let root = scratch("api-live-unknown-origin");
    write_raw_pause_file(
        &root,
        "odd",
        r#"{"schema":1,"made":"2026-01-02T00:00:00Z","origin":{"via":"pigeon","user":"grey"},"ends":"2100-01-01T00:00:00Z"}"#,
    );
    let dashboard = dashboard_with_projects_at(
        &root,
        "api-live-unknown-origin",
        vec![project_status("odd")],
        false,
    );

    assert_eq!(
        live_pauses(&dashboard),
        [serde_json::json!({ "made": null, "origin": null, "ends": FAR_FUTURE })]
    );
}

#[test]
fn the_projects_resource_gives_what_the_card_shows_and_live_does_not() {
    let mut projects = api_live_projects();
    projects.push(api_full_project());
    let full = projects.last().unwrap().name.clone();
    let dashboard = dashboard_with_projects("api-projects-facts", projects, false);
    let answer = api_json(&dashboard, "/api/v0/projects");

    let nothing = serde_json::json!({ "reason": null, "written": null, "stampedAt": null });
    assert_eq!(
        answer,
        serde_json::json!({
            "projects": [
                { "name": "quiet", "held": [], "blockerErrors": [], "pauseEnds": null, "nextTrial": null, "lastSweepEnded": null, "demandAsked": {} },
                {
                    "name": "held",
                    "held": [
                        nothing,
                        nothing,
                        nothing,
                        { "reason": "docker is down", "written": null, "stampedAt": null },
                        nothing,
                    ],
                    "blockerErrors": [], "pauseEnds": null, "nextTrial": null, "lastSweepEnded": null, "demandAsked": {},
                },
                { "name": "napping", "held": [], "blockerErrors": [], "pauseEnds": null, "nextTrial": null, "lastSweepEnded": null, "demandAsked": {} },
                { "name": "partial", "held": [], "blockerErrors": [], "pauseEnds": null, "nextTrial": null, "lastSweepEnded": null, "demandAsked": {} },
                { "name": full, "held": [], "blockerErrors": ["launcher failed"], "pauseEnds": null, "nextTrial": null, "lastSweepEnded": null, "demandAsked": { "research": null, "work": null } },
            ],
            "unread": null,
        })
    );
}

#[test]
fn the_projects_resource_gives_an_unknown_cause_as_written_where_live_gives_only_a_word() {
    let root = scratch("api-projects-unknown");
    fs::write(
        root.join(status::FILE),
        r#"{"schema":1,"at":"2026-01-02T03:04:05Z","projects":[{"name":"odd","enabled":true,
            "held":[
                {"cause":"from-the-future"},
                {"cause":"see <b>x</b> now"},
                {"cause":7},
                {"no":"cause"},
                {"cause":"runtime"}
            ],
            "externalBlockers":[{"issue":"1","blocker":"o#2","state":"open"}]}]}"#,
    )
    .unwrap();
    let dashboard = Dashboard::start(&root, &["--listen", "127.0.0.1:0"]);
    let answer = api_json(&dashboard, "/api/v0/projects");

    assert_eq!(
        answer["projects"][0]["held"],
        serde_json::json!([
            { "reason": null, "written": "from-the-future", "stampedAt": null },
            { "reason": null, "written": "see <b>x</b> now", "stampedAt": null },
            { "reason": null, "written": null, "stampedAt": null },
            { "reason": null, "written": null, "stampedAt": null },
            { "reason": null, "written": null, "stampedAt": null },
        ])
    );
    assert_eq!(
        answer["projects"][0]["blockerErrors"],
        serde_json::json!([null])
    );
}

#[test]
fn the_projects_resource_gives_a_card_time_as_written_only_where_live_gives_none() {
    let root = scratch("api-projects-times");
    fs::write(
        root.join(status::FILE),
        r#"{"schema":1,"at":"2026-01-02T03:04:05Z","projects":[
            {"name":"odd","enabled":true,
             "held":[{"cause":"foreign-claim","issues":[],"stampedAt":"yesterday <b>"},{"cause":"box"}],
             "pause":{"ends":"when it is done"},
             "backingOff":{"failures":1,"nextTrial":"soon"},
             "lastSweep":{"ended":"a while ago","succeeded":true},
             "demand":{"work":{"count":1,"asked":"later"},"recover":{"count":1,"asked":"2026-01-02T03:00:00Z"}}},
            {"name":"fine","enabled":true,
             "held":[{"cause":"foreign-claim","issues":[],"stampedAt":"2026-01-02T03:00:00Z"}],
             "pause":{"ends":"2026-01-02T05:00:00Z"},
             "backingOff":{"failures":1},
             "lastSweep":{"ended":"2026-01-02T03:00:00Z","succeeded":true}}
        ]}"#,
    )
    .unwrap();
    // Where the status's end time reads, the Live view still gives the pause file's.
    write_pause_file(&root, "fine", FAR_FUTURE);
    let dashboard = Dashboard::start(&root, &["--listen", "127.0.0.1:0"]);
    let answer = api_json(&dashboard, "/api/v0/projects");
    let live = api_json(&dashboard, "/api/v0/live");

    let (odd, fine) = (&answer["projects"][0], &answer["projects"][1]);
    assert_eq!(odd["pauseEnds"], "when it is done");
    assert_eq!(odd["nextTrial"], "soon");
    assert_eq!(odd["lastSweepEnded"], "a while ago");
    assert_eq!(
        odd["demandAsked"],
        serde_json::json!({ "work": "later", "recover": null })
    );
    assert_eq!(odd["held"][0]["stampedAt"], "yesterday <b>");
    assert_eq!(odd["held"][1]["stampedAt"], serde_json::Value::Null);
    assert_eq!(fine["pauseEnds"], serde_json::Value::Null);
    assert_eq!(fine["nextTrial"], serde_json::Value::Null);
    assert_eq!(fine["lastSweepEnded"], serde_json::Value::Null);
    assert_eq!(fine["demandAsked"], serde_json::json!({}));
    assert_eq!(fine["held"][0]["stampedAt"], serde_json::Value::Null);
    // Each is given exactly where the Live view has none.
    let live_odd = &live["projects"][0];
    assert_eq!(live_odd["pause"]["ends"], serde_json::Value::Null);
    assert_eq!(live_odd["backingOff"]["nextTrial"], serde_json::Value::Null);
    assert_eq!(live_odd["lastSweep"]["ended"], serde_json::Value::Null);
    assert_eq!(live_odd["demand"]["work"]["asked"], serde_json::Value::Null);
    assert_eq!(live_odd["held"][0]["stampedAt"], serde_json::Value::Null);
    assert!(live["projects"][1]["pause"]["ends"].is_i64());
}

#[test]
fn the_projects_resource_gives_why_a_status_file_cannot_be_read_and_its_text_when_it_is_not_json() {
    let root = scratch("api-projects-unread");
    let dashboard = Dashboard::start(&root, &["--listen", "127.0.0.1:0"]);
    let unread = |dashboard: &Dashboard| api_json(dashboard, "/api/v0/projects")["unread"].clone();

    assert_eq!(unread(&dashboard), serde_json::Value::Null);

    fs::write(root.join(status::FILE), r#"{"at":"#).unwrap();
    let raw = unread(&dashboard);
    assert!(
        raw["why"]
            .as_str()
            .unwrap()
            .starts_with("It is not valid JSON ("),
        "{raw}"
    );
    assert_eq!(raw["text"], r#"{"at":"#);

    fs::remove_file(root.join(status::FILE)).unwrap();
    fs::create_dir(root.join(status::FILE)).unwrap();
    let unreadable = unread(&dashboard);
    assert!(
        !unreadable["why"].as_str().unwrap().is_empty(),
        "{unreadable}"
    );
    assert_eq!(unreadable["text"], serde_json::Value::Null);

    fs::remove_dir(root.join(status::FILE)).unwrap();
    fs::write(root.join(status::FILE), r#"{"projects":[]}"#).unwrap();
    assert_eq!(unread(&dashboard), serde_json::Value::Null);
}

#[test]
fn the_projects_resource_with_no_status_file_gives_no_projects() {
    let root = scratch("api-projects-missing");
    let dashboard = Dashboard::start(&root, &["--listen", "127.0.0.1:0"]);

    assert_eq!(
        api_json(&dashboard, "/api/v0/projects"),
        serde_json::json!({ "projects": [], "unread": null })
    );
}

#[test]
fn the_projects_resource_answers_a_strong_etag_and_not_modified_to_a_holder_of_it() {
    let root = scratch("api-projects-etag");
    let mut status = status_with(1, vec![idle_slot(0)]);
    status.projects = vec![project_status("demo")];
    status::write(&root, fixed_status_time(), &status).unwrap();
    let dashboard = Dashboard::start(&root, &["--listen", "127.0.0.1:0"]);
    let path = "/api/v0/projects";
    let tag = etag_of(&dashboard.get(path)).to_string();

    let response = conditional_get(&dashboard, path, &tag);

    assert!(
        response.starts_with("HTTP/1.1 304 Not Modified\r\n"),
        "{response}"
    );
    assert_eq!(header_of(&response, "ETag"), Some(tag.as_str()));
    assert!(header_of(&response, "X-Katabatic-Build").is_some());
    assert!(header_of(&response, "Content-Length").is_none());
    assert_eq!(body_of(&response), "");
    let other = conditional_get(&dashboard, path, "\"0000000000000000\"");
    assert!(other.starts_with("HTTP/1.1 200"), "{other}");
}

#[test]
fn the_projects_etag_moves_with_the_status_file_and_not_with_a_pause_file_or_an_event() {
    let root = scratch("api-projects-etag-moves");
    let resumed = |project: &str| Event::Resumed {
        project: project.into(),
    };
    seed_events(&root, &[("2026-01-02T05:00:00Z", resumed("a"))]);
    let mut status = status_with(1, vec![idle_slot(0)]);
    status.projects = vec![project_status("demo")];
    status::write(&root, fixed_status_time(), &status).unwrap();
    set_status_mtime(&root, UNIX_EPOCH + Duration::from_secs(1_767_323_045));
    let dashboard = Dashboard::start(&root, &["--listen", "127.0.0.1:0"]);
    let tag = |dashboard: &Dashboard| etag_of(&dashboard.get("/api/v0/projects")).to_string();
    let first = tag(&dashboard);
    assert_eq!(first, tag(&dashboard), "nothing changed");

    set_status_mtime(&root, UNIX_EPOCH + Duration::from_secs(1_767_323_100));
    let touched = tag(&dashboard);
    assert_ne!(first, touched, "the status file touched");

    // The body reads the status file alone, so what only the Live view rests on moves nothing.
    let at = UNIX_EPOCH + Duration::from_secs(1_767_400_000);
    let pause = katabatic::pauses::Pause {
        made: at,
        origin: katabatic::requests::Origin::Dashboard,
        ends: at + Duration::from_secs(3600),
    };
    katabatic::pauses::write(&root, "demo", &pause).unwrap();
    assert_eq!(touched, tag(&dashboard), "a pause file written");
    katabatic::pauses::remove(&root, "demo").unwrap();
    assert_eq!(touched, tag(&dashboard), "a pause file removed");

    seed_events(&root, &[("2026-01-02T05:00:01Z", resumed("b"))]);
    assert_eq!(touched, tag(&dashboard), "an event recorded");
}

/// The Live resource over `status` as the writer wrote it, beside `events`.
fn api_live_of(status: &Status, events: &[(&str, Event)]) -> serde_json::Value {
    let root = scratch("api-live-of");
    status::write(&root, fixed_status_time(), status).unwrap();
    seed_events(&root, events);
    api_json(
        &Dashboard::start(&root, &["--listen", "127.0.0.1:0"]),
        "/api/v0/live",
    )
}

#[test]
fn the_live_resource_gives_the_pool_and_who_holds_each_slot() {
    let status = Status {
        children: vec![child_status(1, "demo", 0, "work", Some("10"))],
        ..status_with(2, vec![busy_slot(0, "demo", 1), idle_slot(1)])
    };
    let live = api_live_of(
        &status,
        &[(&rfc3339_ago(600), child_started("demo", 0, 1, "work"))],
    );

    assert_eq!(
        live["pool"],
        serde_json::json!({
            "size": 2,
            "startingTurn": null,
            "slots": [
                {
                    "slot": 0, "state": "busy",
                    "holder": {
                        "project": "demo", "child": 1, "id": child_id_of(1), "issue": 10,
                        "leftover": false,
                    },
                },
                { "slot": 1, "state": "idle", "holder": null },
            ],
        })
    );
}

#[test]
fn the_live_resource_gives_each_running_child_with_its_typed_facts() {
    let status = Status {
        children: vec![ChildStatus {
            waiting: Some(WaitingStatus {
                reset: Some("2026-01-02T23:30:00Z".into()),
            }),
            ..child_status(1, "demo", 0, "work", Some("10"))
        }],
        ..status_with(2, vec![busy_slot(0, "demo", 1), idle_slot(1)])
    };
    let at = "2026-01-02T03:00:00Z";
    let live = api_live_of(
        &status,
        &[
            (at, child_started("demo", 0, 1, "work")),
            (at, box_started_in("demo", 1, Some("fix-pass-1"))),
            (
                at,
                waiting_on_ci_in(
                    1,
                    "https://forge.test/o/r/pull/41",
                    Some("https://forge.test/o/r/actions/runs/907"),
                ),
            ),
        ],
    );

    assert_eq!(
        live["children"],
        serde_json::json!([{
            "slot": 0, "project": "demo", "child": 1, "id": child_id_of(1), "issue": 10,
            "kind": "work", "leftover": false, "startedAt": 1_767_322_800,
            "phase": "fix-pass-1", "building": false,
            "ciWait": { "pr": 41, "run": 907 },
            "waiting": { "reset": 1_767_396_600 }, "peek": null,
        }])
    );
}

#[test]
fn the_live_resource_gives_each_running_childs_peek_as_the_card_shows_it() {
    let path = scratch("api-live-peek").join("child.log");
    fs::write(&path, b"one\ntwo\nthree\nfour\nfive\n").unwrap();
    let status = Status {
        children: vec![
            child_status(1, "demo", 0, "work", Some("10")),
            child_status(2, "demo", 1, "work", Some("11")),
        ],
        ..status_with(2, vec![busy_slot(0, "demo", 1), busy_slot(1, "demo", 2)])
    };
    let at = rfc3339_ago(600);
    let live = api_live_of(
        &status,
        &[
            (
                &at,
                with_child_log(child_started("demo", 0, 1, "work"), path.to_str().unwrap()),
            ),
            (&at, child_started("demo", 1, 2, "work")),
        ],
    );

    assert_eq!(live["children"][0]["peek"], "three\nfour\nfive");
    assert!(live["children"][1]["peek"].is_null(), "{live}");
}

/// The Live resource's answer for the status file at `file`, copied into a scratch State root.
fn api_live_of_status_file(file: &Path) -> serde_json::Value {
    let root = scratch("api-live-status-file");
    fs::copy(file, root.join(status::FILE)).unwrap();
    api_json(&plain_dashboard(&root), "/api/v0/live")
}

/// Every Slot of the status document at `file` is one of the Live resource's `pool.slots`, a busy
/// one held by its Project and a free one by none.
fn assert_live_gives_one_slot_each(file: &Path) {
    let live = api_live_of_status_file(file);
    let document: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(file).unwrap()).unwrap();
    let slots = document["pool"]["slots"].as_array().unwrap();
    assert_eq!(live["status"].get("unreadable"), None, "{file:?}: {live}");
    assert_eq!(live["pool"]["size"], document["pool"]["size"], "{file:?}");
    let given = live["pool"]["slots"].as_array().unwrap();
    assert_eq!(given.len(), slots.len(), "{file:?}: {live}");
    for (slot, given) in slots.iter().zip(given) {
        assert_eq!(given["slot"], slot["slot"], "{file:?}: {given}");
        if slot["state"] == "busy" {
            assert_eq!(given["holder"]["project"], slot["project"], "{file:?}");
        } else {
            assert!(given["holder"].is_null(), "{file:?}: {given}");
        }
    }
}

#[test]
fn every_committed_status_fixture_answers_the_live_resource_with_one_slot_per_slot() {
    let dir = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/status");
    let mut seen = 0;
    for entry in fs::read_dir(dir).unwrap() {
        assert_live_gives_one_slot_each(&entry.unwrap().path());
        seen += 1;
    }
    assert!(seen > 0);
}

#[test]
fn the_live_resource_answers_a_status_file_with_unknown_fields_as_any_other() {
    let fixture = Path::new(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/fixtures/dashboard/unknown-field/status.json"
    ));
    assert!(
        fs::read_to_string(fixture)
            .unwrap()
            .contains("futureSlotField")
    );
    assert_live_gives_one_slot_each(fixture);
}

#[test]
fn the_live_resource_gives_a_null_enabled_as_null_and_not_as_disabled() {
    let root = scratch("api-live-null-enabled");
    fs::write(
        root.join(status::FILE),
        r#"{"schema":1,"at":"2026-01-02T03:04:05Z","projects":[{"name":"unasked","enabled":null}]}"#,
    )
    .unwrap();
    let live = api_json(&plain_dashboard(&root), "/api/v0/live");

    assert_eq!(live["projects"][0]["name"], "unasked");
    // Only `false` reads as disabled; the app treats a null as enabled.
    assert_eq!(
        live["projects"][0]["enabled"],
        serde_json::Value::Null,
        "{live}"
    );
}

#[test]
fn the_live_resource_reads_no_events_file_for_the_running_children() {
    let root = scratch("api-live-running-no-events-files");
    status::write(&root, fixed_status_time(), &demo_running_status()).unwrap();
    let log = root.join("child.log");
    fs::write(&log, "one\ntwo\n").unwrap();
    let at = rfc3339_ago(600);
    seed_events(
        &root,
        &[
            (
                at.as_str(),
                with_child_log(child_started("demo", 0, 1, "work"), log.to_str().unwrap()),
            ),
            (at.as_str(), box_started_in("demo", 1, Some("initial"))),
        ],
    );
    plant_events_file(&root);
    let live = api_json(&plain_dashboard(&root), "/api/v0/live");

    assert!(!live.to_string().contains(BOGUS_EVENT), "{live}");
    assert_eq!(live["children"][0]["phase"], "initial", "{live}");
    assert_eq!(live["children"][0]["peek"], "one\ntwo", "{live}");
    assert_eq!(live["children"][0]["id"], child_id_of(1), "{live}");
}

#[test]
fn the_live_resource_reads_no_events_file_for_the_last_24_hours() {
    let start = epoch_now() as i64 / 1_800 * 1_800 - 3 * 1_800;
    let root = scratch("api-live-usage-no-events-files");
    status::write(
        &root,
        fixed_status_time(),
        &status_with(1, vec![idle_slot(0)]),
    )
    .unwrap();
    let at = |secs: i64| UNIX_EPOCH + Duration::from_secs(u64::try_from(secs).unwrap());
    let log = "/var/lib/katabatic/projects/demo/logs/child-1.log";
    seed_events_at(
        &root,
        [
            (at(start), &child_started("demo", 0, 1, "work")),
            (
                at(start + 900),
                &child_ended_event("demo", 1, log, Some("complete"), &[]),
            ),
        ],
    );
    plant_events_file(&root);
    let live = api_json(&plain_dashboard(&root), "/api/v0/live");

    assert!(!live.to_string().contains(BOGUS_EVENT), "{live}");
    let bucket = live["usage"]["buckets"]
        .as_array()
        .unwrap()
        .iter()
        .find(|bucket| bucket["start"] == start)
        .unwrap_or_else(|| panic!("no bucket at {start}: {live}"));
    assert_eq!(
        bucket["segments"],
        serde_json::json!([{ "project": "demo", "value": 0.5 }])
    );
}

/// What an external tool or the OS said, as a launcher error can: a URL and markup around words.
const HOSTILE: &str = "pull https://registry.test/x: <denied>";

#[test]
fn no_text_an_external_tool_wrote_reaches_the_live_or_events_resource() {
    let root = scratch("api-hostile");
    let child = r#""project":"demo","slot":1,"child":7"#;
    let lines: Vec<String> = [
        format!(
            r#""event":"child-not-started",{child},"kind":"work","why":"launch-failed","error":"{HOSTILE}""#
        ),
        format!(
            r#""event":"child-ended",{child},"exit":"exited","code":1,"childLog":"/l/c.log","passLogs":[],"stoppedOnRequest":false,"why":"{HOSTILE}","settleReason":"{HOSTILE}""#
        ),
        format!(r#""event":"report-line-undecodable",{child},"line":"{HOSTILE}""#),
        format!(
            r#""event":"external-blockers-changed","project":"demo","issues":[{{"issue":"7","blocker":"other#9","state":"unreadable","error":"{HOSTILE}"}}]"#
        ),
        format!(r#""event":"held","project":"demo","cause":"runtime","reason":"{HOSTILE}""#),
        format!(r#""event":"hold-ended","project":"demo","cause":"runtime","reason":"{HOSTILE}""#),
        format!(
            r#""event":"probe-failed","project":"demo","cause":"exited","code":1,"class":"{HOSTILE}","message":"{HOSTILE}""#
        ),
        format!(
            r#""event":"replacement-failed","running":"build-a","applied":"build-b","why":"{HOSTILE}""#
        ),
    ]
    .iter()
    .enumerate()
    .map(|(second, tail)| format!(r#"{{"schema":1,"at":"2026-01-03T01:00:{second:02}Z",{tail}}}"#))
    .collect();
    seed_event_lines(&root, &[("2026-01-03.jsonl".into(), lines.join("\n"))]);
    let status = status_of_projects(vec![ProjectStatus {
        held: vec![HeldCause::Runtime {
            reason: HOSTILE.into(),
        }],
        external_blockers: vec![BlockedIssue {
            issue: "7".into(),
            blocker: "other#9".into(),
            project: Some("other".into()),
            state: "unreadable".into(),
            error: Some(HOSTILE.into()),
        }],
        ..project_status("demo")
    }]);
    status::write(&root, fixed_status_time(), &status).unwrap();
    let dashboard = Dashboard::start(&root, &["--listen", "127.0.0.1:0"]);

    let live = api_json(&dashboard, "/api/v0/live");
    let events = api_json(&dashboard, "/api/v0/events?routine=1");
    let _ = fs::remove_dir_all(&root);

    // Every line read as its own kind, so none is quoted as written.
    let kinds: Vec<&str> = events["events"]
        .as_array()
        .unwrap()
        .iter()
        .map(|event| event["kind"].as_str().unwrap())
        .collect();
    assert_eq!(
        kinds,
        [
            "replacement-failed",
            "probe-failed",
            "hold-ended",
            "held",
            "external-blockers-changed",
            "report-line-undecodable",
            "child-ended",
            "child-not-started",
        ]
    );
    for (name, answer) in [("live", live), ("events", events)] {
        let body = answer.to_string();
        for word in ["://", "<", "denied", "registry"] {
            assert!(!body.contains(word), "{name} carries {word:?}: {body}");
        }
    }
}

/// A Project with every part of the state the Live resource gives besides its holds and pause.
fn api_full_project() -> ProjectStatus {
    ProjectStatus {
        tracker: Some(TrackerStatus {
            name: "github".into(),
            scope: "owner/repo".into(),
        }),
        weight: Some(3),
        cap: Some(2),
        running: 1,
        probe_failed: true,
        probe_interval_seconds: Some(60),
        sweep_failing: true,
        last_sweep: Some(LastSweep {
            ended: "2026-01-02T03:00:00Z".into(),
            succeeded: false,
            skipped_logs: vec![],
        }),
        backing_off: Some(BackingOffStatus {
            failures: 2,
            next_trial: Some("2026-01-02T03:10:00Z".into()),
        }),
        demand: BTreeMap::from([
            (
                "work".to_string(),
                DemandReading {
                    count: Some(4),
                    asked: "2026-01-02T03:01:00Z".into(),
                    failed: false,
                },
            ),
            (
                "research".to_string(),
                DemandReading {
                    count: None,
                    asked: "2026-01-02T03:02:00Z".into(),
                    failed: true,
                },
            ),
        ]),
        external_blockers: vec![BlockedIssue {
            issue: "7".into(),
            blocker: "other#9".into(),
            project: Some("other".into()),
            state: "unreadable".into(),
            error: Some("launcher failed".into()),
        }],
        held_on_route: 2,
        older_build_children: vec![katabatic::status::OlderBuildChild {
            child: 5,
            slot: 1,
            build: "/nix/store/old-katabatic".into(),
        }],
        pin: Some("0123456789abcdef".into()),
        spindrift_version: Some("1.4.2".into()),
        awake_window: Some(vec![AwakeSpan {
            start: "22:00".into(),
            end: "06:00".into(),
            days: Some(vec!["mon".into(), "tue".into()]),
        }]),
        ..project_status("busy")
    }
}

#[test]
fn the_live_resource_gives_each_projects_state_beyond_its_holds_and_pause() {
    let live = api_live_of(&status_of_projects(vec![api_full_project()]), &[]);

    assert_eq!(
        live["projects"][0],
        serde_json::json!({
            "name": "busy", "enabled": true, "asleep": false, "held": [], "pause": null,
            "tracker": { "name": "github", "scope": "owner/repo" },
            "weight": 3, "cap": 2, "running": 1,
            "probeFailed": true, "probeIntervalSeconds": 60,
            "sweepFailing": true,
            "lastSweep": { "ended": 1_767_322_800, "succeeded": false },
            "backingOff": { "failures": 2, "nextTrial": 1_767_323_400 },
            "demand": {
                "research": { "count": null, "asked": 1_767_322_920, "failed": true },
                "work": { "count": 4, "asked": 1_767_322_860, "failed": false },
            },
            "externalBlockers": [{
                "issue": "7", "blocker": "other#9", "project": "other",
                "state": "unreadable",
            }],
            "heldOnRoute": 2,
            "olderBuildChildren": [{ "child": 5, "slot": 1, "build": "/nix/store/old-katabatic" }],
            "pin": "0123456789abcdef", "spindriftVersion": "1.4.2",
            "awakeWindow": [{ "start": "22:00", "end": "06:00", "days": ["mon", "tue"] }],
        })
    );
}

#[test]
fn the_live_resource_gives_the_last_24_hours_by_project_in_half_hours() {
    let long_ago = "2026-01-02T03:00:00Z";
    let status = Status {
        children: vec![child_status(1, "demo", 0, "work", Some("10"))],
        ..status_with(2, vec![busy_slot(0, "demo", 1), idle_slot(1)])
    };
    let before = epoch_now() as i64;
    let live = api_live_of(&status, &[(long_ago, child_started("demo", 0, 1, "work"))]);
    let after = epoch_now() as i64;

    let usage = &live["usage"];
    assert_eq!(usage["bucketSeconds"], 1800, "{usage}");
    let buckets = usage["buckets"].as_array().unwrap();
    assert_eq!(buckets.len(), 48);
    let starts: Vec<i64> = buckets
        .iter()
        .map(|bucket| bucket["start"].as_i64().unwrap())
        .collect();
    assert!(starts.windows(2).all(|pair| pair[1] - pair[0] == 1800));
    let current = |now: i64| now.div_euclid(1800) * 1800;
    assert!(
        (current(before)..=current(after)).contains(&starts[47]),
        "{starts:?}"
    );
    // Running through every bucket, a Child counts as one Slot in each.
    for bucket in buckets {
        assert_eq!(
            bucket["segments"],
            serde_json::json!([{ "project": "demo", "value": 1.0 }])
        );
    }
    assert_eq!(
        usage["summary"],
        serde_json::json!({ "busiest": 47, "total": 1.0, "mean": 1.0 })
    );
}

#[test]
fn the_live_resource_without_an_events_database_still_answers_the_status_file_parts() {
    let root = scratch("api-live-no-events");
    let status = Status {
        children: vec![child_status(1, "demo", 0, "work", Some("10"))],
        projects: vec![project_status("demo")],
        ..status_with(2, vec![busy_slot(0, "demo", 1), idle_slot(1)])
    };
    status::write(&root, fixed_status_time(), &status).unwrap();
    let dashboard = Dashboard::start(&root, &["--listen", "127.0.0.1:0"]);
    let live = api_json(&dashboard, "/api/v0/live");

    assert_eq!(
        live["events"],
        serde_json::json!({ "unavailable": "missing" })
    );
    assert_eq!(
        live["usage"],
        serde_json::json!({ "unavailable": "missing" })
    );
    assert_eq!(live["projects"][0]["name"], "demo");
    assert_eq!(live["pool"]["size"], 2);
    assert_eq!(
        live["pool"]["slots"][0]["holder"],
        serde_json::json!({
            "project": "demo", "child": 1, "id": null, "issue": 10, "leftover": false,
        })
    );
    assert_eq!(
        live["children"],
        serde_json::json!([{
            "slot": 0, "project": "demo", "child": 1, "id": null, "issue": 10,
            "kind": "work", "leftover": false, "startedAt": 1_767_322_800,
            "phase": null, "building": false, "ciWait": null, "waiting": null, "peek": null,
        }])
    );
}

#[test]
fn the_live_resource_says_the_events_database_answered_with_null() {
    let live = api_live_of(
        &status_with(1, idle_slots(1)),
        &[("2026-01-02T03:00:00Z", child_started("demo", 0, 1, "work"))],
    );
    assert_eq!(live["events"], serde_json::Value::Null, "{live}");
}

#[test]
fn the_live_resource_gives_a_leftover_as_the_holder_with_the_kind_the_events_database_knows() {
    let live = api_live_of(
        &leftover_demo_status(),
        &[(
            "2026-01-02T03:00:00Z",
            child_started("demo", 0, 3, "research"),
        )],
    );

    assert_eq!(
        live["children"],
        serde_json::json!([{
            "slot": 0, "project": "demo", "child": 3, "id": child_id_of(3), "issue": 17,
            "kind": "research", "leftover": true, "startedAt": 1_767_322_800,
            "phase": null, "building": false, "ciWait": null, "waiting": null, "peek": null,
        }])
    );
}

#[test]
fn every_api_response_names_the_serving_build_the_same_way() {
    let root = scratch("api-build-header");
    let dashboard = Dashboard::start(&root, &["--listen", "127.0.0.1:0"]);
    let mut builds = Vec::new();
    for path in [
        "/api/v0/live",
        "/api/v0/events",
        "/api/v0/openapi.json",
        "/api/v0/nothing-here",
        "/api/v0/live",
    ] {
        let response = dashboard.get(path);
        let build = header_of(&response, "X-Katabatic-Build")
            .unwrap_or_else(|| panic!("{path} names no build: {response}"));
        assert!(
            build.len() == 16 && build.bytes().all(|b| b.is_ascii_hexdigit()),
            "{path}: {build}"
        );
        builds.push(build.to_string());
    }
    assert!(builds.iter().all(|b| *b == builds[0]), "{builds:?}");
}

#[test]
fn a_refused_method_under_the_api_still_names_the_build_and_answers_in_json() {
    let root = scratch("api-405-build-header");
    let dashboard = Dashboard::start(&root, &["--listen", "127.0.0.1:0"]);
    let served = dashboard.get("/api/v0/live");
    let build = header_of(&served, "X-Katabatic-Build").expect("the live view names a build");
    for (method, path) in [("POST", "/api/v0/live"), ("DELETE", "/api/v0/events")] {
        let response = dashboard.request(&format!(
            "{method} {path} HTTP/1.1\r\nHost: {}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
            dashboard.serving
        ));
        assert!(response.starts_with("HTTP/1.1 405 "), "{response}");
        assert_eq!(
            header_of(&response, "X-Katabatic-Build"),
            Some(build),
            "{method} {path}: {response}"
        );
        assert!(
            header_of(&response, "Content-Type").is_some_and(|t| t.starts_with("application/json")),
            "{response}"
        );
        assert_eq!(
            header_of(&response, "Allow"),
            Some("GET, HEAD"),
            "{response}"
        );
        assert!(response.contains("method-not-allowed"), "{response}");
    }
}

/// A strong entity tag: a quoted run of hex digits, with no `W/`.
fn etag_of(response: &str) -> &str {
    let tag = header_of(response, "ETag").unwrap_or_else(|| panic!("no ETag: {response}"));
    assert!(
        tag.len() > 2
            && tag.starts_with('"')
            && tag.ends_with('"')
            && tag[1..tag.len() - 1].bytes().all(|b| b.is_ascii_hexdigit()),
        "{tag}"
    );
    tag
}

#[test]
fn live_and_events_answer_a_strong_etag() {
    let root = scratch("api-etag");
    seed_event_lines(
        &root,
        &[("2026-01-03.jsonl".into(), api_lines().join("\n"))],
    );
    let dashboard = Dashboard::start(&root, &["--listen", "127.0.0.1:0"]);
    for path in ["/api/v0/live", "/api/v0/events"] {
        let response = dashboard.get(path);
        assert!(response.starts_with("HTTP/1.1 200"), "{response}");
        etag_of(&response);
    }
    // Only the two resources that change are versioned.
    assert!(
        header_of(&dashboard.get("/api/v0/openapi.json"), "ETag").is_none(),
        "the OpenAPI document is not versioned"
    );
}

#[test]
fn the_child_resource_answers_a_childs_facts_with_a_typed_result() {
    let root = scratch("api-child");
    seed_events(
        &root,
        &[
            ("2026-01-03T01:00:00Z", child_started("demo", 1, 7, "work")),
            (
                "2026-01-03T01:00:01Z",
                child_ended_event("demo", 7, "/l/child-7.log", Some("complete"), &[]),
            ),
        ],
    );
    let dashboard = Dashboard::start(&root, &["--listen", "127.0.0.1:0"]);

    let child = api_json(&dashboard, &format!("/api/v0/children/{}", child_id_of(7)));

    assert_eq!(child["id"], child_id_of(7));
    assert_eq!(child["project"], "demo");
    assert_eq!(child["number"], 7);
    assert_eq!(
        child["kind"],
        serde_json::json!({ "case": "known", "word": "work" })
    );
    assert_eq!(child["slot"], 1);
    assert_eq!(child["started"], 1_767_402_000);
    assert_eq!(child["ended"], 1_767_402_001);
    assert_eq!(child["result"]["went"], "succeeded");
    assert_eq!(
        child["result"]["outcome"],
        serde_json::json!({ "case": "known", "word": "complete" })
    );
    assert_eq!(child["result"]["verdict"], serde_json::Value::Null);
    assert_eq!(child["ciWait"], serde_json::Value::Null);
}

#[test]
fn the_child_resource_gives_each_log_its_state_its_address_and_whether_it_reads_as_rows() {
    let root = scratch("api-child-logs");
    let logs = root.join("logs");
    fs::create_dir_all(&logs).unwrap();
    let (child_log, rows, plain, gone) = (
        logs.join("child 1.log"),
        logs.join("pass-1.log"),
        logs.join("pass-2.log"),
        logs.join("pass-3.log"),
    );
    fs::write(&child_log, "{\"type\":\"assistant\"}\n").unwrap();
    fs::write(
        &rows,
        "{\"type\":\"assistant\",\"message\":{\"content\":[{\"type\":\"text\",\"text\":\"on it\"}]}}\n",
    )
    .unwrap();
    fs::write(&plain, "not json at all\n").unwrap();
    let path = |log: &Path| log.to_str().unwrap().to_string();
    let mut events = vec![(
        "2026-01-03T01:00:00Z",
        with_child_log(child_started("demo", 1, 7, "work"), &path(&child_log)),
    )];
    for (second, log) in [&rows, &plain, &gone].into_iter().enumerate() {
        events.push((
            [
                "2026-01-03T01:00:01Z",
                "2026-01-03T01:00:02Z",
                "2026-01-03T01:00:03Z",
            ][second],
            box_started_event("demo", 7, &path(log)),
        ));
    }
    events.push((
        "2026-01-03T01:00:04Z",
        child_ended_event(
            "demo",
            7,
            &path(&child_log),
            Some("complete"),
            &[&path(&rows), &path(&plain), &path(&gone)],
        ),
    ));
    seed_events(&root, &events);
    let dashboard = Dashboard::start(&root, &["--listen", "127.0.0.1:0"]);

    let child = api_json(&dashboard, &format!("/api/v0/children/{}", child_id_of(7)));

    let address = |log: &Path| format!("/log{}", path(log).replace(' ', "%20"));
    assert_eq!(
        child["logs"],
        serde_json::json!({
            "child": { "address": address(&child_log), "state": "present", "readable": false },
            "passes": [
                { "address": address(&rows), "state": "present", "readable": true },
                { "address": address(&plain), "state": "present", "readable": false },
                { "address": address(&gone), "state": "missing", "readable": false },
            ],
        })
    );
}

#[test]
fn the_child_resource_has_no_answer_for_a_child_that_never_started_or_an_id_that_is_not_plain() {
    let root = scratch("api-child-unknown");
    seed_events(
        &root,
        &[("2026-01-03T01:00:00Z", child_started("demo", 1, 7, "work"))],
    );
    let dashboard = Dashboard::start(&root, &["--listen", "127.0.0.1:0"]);

    for path in [
        "/api/v0/children/nobody",
        "/api/v0/children/",
        "/api/v0/children/a/b",
        "/api/v0/children/a%2Fb",
        "/api/v0/children/<b>",
    ] {
        let response = dashboard.get(path);
        assert!(response.starts_with("HTTP/1.1 404"), "{path}: {response}");
        assert_eq!(body_of(&response), "{\"error\":\"not-found\"}", "{path}");
        assert!(header_of(&response, "ETag").is_none(), "{path}: {response}");
        assert!(
            header_of(&response, "X-Katabatic-Build").is_some(),
            "{path}: {response}"
        );
    }
}

#[test]
fn the_child_resource_is_versioned_by_what_it_reads_and_not_modified_for_a_client_holding_it() {
    let root = scratch("api-child-version");
    let log = root.join("pass.log");
    let started = child_started("demo", 1, 7, "work");
    seed_events(
        &root,
        &[
            ("2026-01-03T01:00:00Z", started),
            (
                "2026-01-03T01:00:01Z",
                box_started_event("demo", 7, log.to_str().unwrap()),
            ),
        ],
    );
    let dashboard = Dashboard::start(&root, &["--listen", "127.0.0.1:0"]);
    let path = format!("/api/v0/children/{}", child_id_of(7));
    let tag = etag_of(&dashboard.get(&path)).to_string();

    let held = conditional_get(&dashboard, &path, &tag);
    assert!(held.starts_with("HTTP/1.1 304 Not Modified\r\n"), "{held}");
    assert_eq!(header_of(&held, "ETag"), Some(tag.as_str()));
    assert_eq!(body_of(&held), "");
    assert_ne!(tag, etag_of(&dashboard.get("/api/v0/events")));

    // A log that comes to be moves it, though no event did.
    fs::write(&log, "{\"type\":\"assistant\"}\n").unwrap();
    let after = dashboard.get(&path);
    assert!(after.starts_with("HTTP/1.1 200"), "{after}");
    assert_ne!(etag_of(&after), tag);
    assert!(!conditional_get(&dashboard, &path, &tag).starts_with("HTTP/1.1 304"));
}

#[test]
fn the_child_resource_gives_a_running_child_no_result_and_its_ci_wait() {
    let root = scratch("api-child-running");
    let running =
        r#""project":"demo","slot":1,"child":11,"childId":"01945f2c-0000-7000-8000-00000000000b""#;
    let lines: Vec<String> = [
        r#""event":"child-started","kind":"work","childLog":"/l/child-11.log""#,
        r#""event":"waiting-on-ci","issue":"212","prUrl":"https://forge.test/o/r/pull/41","runUrl":"https://forge.test/o/r/actions/runs/907""#,
    ]
    .iter()
    .enumerate()
    .map(|(second, tail)| {
        format!(
            r#"{{"schema":1,"id":"01945f2c-0000-7000-8000-0000000000c{second}","at":"2026-01-03T02:00:{second:02}Z",{running},{tail}}}"#
        )
    })
    .collect();
    seed_event_lines(&root, &[("2026-01-03.jsonl".into(), lines.join("\n"))]);
    let dashboard = Dashboard::start(&root, &["--listen", "127.0.0.1:0"]);

    let child = api_json(
        &dashboard,
        "/api/v0/children/01945f2c-0000-7000-8000-00000000000b",
    );

    assert_eq!(child["result"], serde_json::Value::Null);
    assert_eq!(child["ended"], serde_json::Value::Null);
    assert_eq!(child["ciWait"], serde_json::json!({ "pr": 41, "run": 907 }));
    assert_eq!(child["issue"], serde_json::Value::Null);
    assert_eq!(child["logs"]["passes"], serde_json::json!([]));
}

/// The Child resource of `id`, over a State root seeded with `events`.
fn seeded_child(events: &[(&str, Event)], id: &str) -> serde_json::Value {
    let root = scratch("child-resource");
    seed_events(&root, events);
    let dashboard = Dashboard::start(&root, &["--listen", "127.0.0.1:0"]);
    api_json(&dashboard, &format!("/api/v0/children/{id}"))
}

#[test]
fn the_child_resource_gives_an_ended_childs_outcome_issue_note_why_pull_request_and_times() {
    let mut ended = child_ended_event("demo", 7, "/logs/child-7.log", Some("complete"), &[]);
    let Event::ChildEnded {
        issue,
        note,
        why,
        pr_url,
        ..
    } = &mut ended
    else {
        unreachable!("not a ChildEnded event")
    };
    *issue = Some("152".into());
    *note = Some("budget-exhausted".into());
    *why = Some("pull request opened".into());
    *pr_url = Some("https://github.com/example/demo/pull/153".into());
    let events = [
        ("2026-01-02T03:04:05Z", child_started("demo", 1, 7, "work")),
        ("2026-01-02T03:04:11Z", ended),
    ];

    let child = seeded_child(&events, &child_id_of(7));

    assert_eq!(child["project"], "demo");
    assert_eq!(child["kind"]["word"], "work");
    assert_eq!(child["issue"], 152);
    assert_eq!(child["slot"], 1);
    assert_eq!(child["note"], "budget-exhausted");
    assert_eq!(child["why"], "pull request opened");
    assert_eq!(child["pr"], 153);
    assert_eq!(child["started"], 1_767_323_045);
    assert_eq!(child["ended"], 1_767_323_051);
    assert_eq!(child["result"]["went"], "succeeded");
    assert_eq!(child["result"]["outcome"]["word"], "complete");
}

#[test]
fn the_child_resource_gives_a_research_childs_verdict() {
    let mut ended = child_ended_event("demo", 7, "/logs/child-7.log", Some("complete"), &[]);
    settle_as_verdict(&mut ended, "verdict reject");
    let events = [
        (
            "2026-01-02T03:04:05Z",
            child_started("demo", 1, 7, "research"),
        ),
        ("2026-01-02T03:04:11Z", ended),
    ];

    let child = seeded_child(&events, &child_id_of(7));

    assert_eq!(child["result"]["verdict"], "reject");
}

#[test]
fn the_child_resource_gives_a_pull_request_only_when_it_is_a_web_address_ending_in_a_number() {
    let mut ended = child_ended_event("demo", 1, "/l", Some("complete"), &[]);
    let Event::ChildEnded { pr_url, .. } = &mut ended else {
        unreachable!("not a ChildEnded event")
    };
    *pr_url = Some("javascript:alert(\"<b>\")".into());
    let events = [
        (
            "2026-01-02T03:00:00Z",
            child_started_with_log("demo", 1, "/l"),
        ),
        ("2026-01-02T03:01:00Z", ended),
    ];

    let child = seeded_child(&events, &child_id_of(1));

    assert_eq!(child["pr"], serde_json::Value::Null);
}

#[test]
fn the_child_resource_has_a_running_child_with_its_logs_and_no_result() {
    let events = [
        (
            "2026-01-02T03:04:05Z",
            child_started_with_log("demo", 3, "/logs/child-3.log"),
        ),
        (
            "2026-01-02T03:04:09Z",
            box_started_event("demo", 3, "/logs/pass-1.log"),
        ),
    ];

    let child = seeded_child(&events, &child_id_of(3));

    assert_eq!(child["result"], serde_json::Value::Null);
    assert_eq!(child["ended"], serde_json::Value::Null);
    assert_eq!(child["logs"]["child"]["address"], "/log/logs/child-3.log");
    assert_eq!(child["logs"]["passes"].as_array().unwrap().len(), 1);
    assert_eq!(
        child["logs"]["passes"][0]["address"],
        "/log/logs/pass-1.log"
    );
}

#[test]
fn the_child_resource_stops_where_the_same_child_number_starts_again() {
    let (old_id, new_id) = (child_id_of(0), "01945f2c-0000-7000-8000-0000000000a0");
    let events = [
        (
            "2026-01-02T03:00:00Z",
            child_started_with_log("demo", 0, "/logs/old.log"),
        ),
        (
            "2026-01-02T03:00:30Z",
            box_started_event("demo", 0, "/logs/old-pass.log"),
        ),
        (
            "2026-01-02T03:01:00Z",
            child_ended_event(
                "demo",
                0,
                "/logs/old.log",
                Some("complete"),
                &["/logs/old-pass.log"],
            ),
        ),
        (
            "2026-01-02T04:00:00Z",
            with_child_id(child_started_with_log("demo", 0, "/logs/new.log"), new_id),
        ),
    ];
    let root = scratch("child-resource");
    seed_events(&root, &events);
    let dashboard = Dashboard::start(&root, &["--listen", "127.0.0.1:0"]);

    let old = api_json(&dashboard, &format!("/api/v0/children/{old_id}"));
    let new = api_json(&dashboard, &format!("/api/v0/children/{new_id}"));

    assert_eq!(old["logs"]["passes"].as_array().unwrap().len(), 1);
    assert_eq!(old["result"]["went"], "succeeded");
    assert_eq!(new["result"], serde_json::Value::Null);
    assert_eq!(new["logs"]["child"]["address"], "/log/logs/new.log");
    assert_eq!(new["logs"]["passes"], serde_json::json!([]));
}

#[test]
fn the_child_resource_ends_a_child_a_leftover_ended_even_after_the_number_starts_again() {
    let second_id = "01945f2c-0000-7000-8000-0000000000a3";
    let events = [
        (
            "2026-01-02T03:00:00Z",
            child_started_with_log("demo", 3, "/logs/a.log"),
        ),
        (
            "2026-01-02T04:00:00Z",
            with_child_id(child_started_with_log("demo", 3, "/logs/b.log"), second_id),
        ),
        (
            "2026-01-02T04:00:30Z",
            Event::LeftoverChildEnded {
                project: "demo".into(),
                slot: 1,
                child: 3,
                child_id: Some(child_id_of(3)),
                child_log: "/logs/a.log".into(),
                issue: Some("12".into()),
            },
        ),
    ];
    let root = scratch("child-resource");
    seed_events(&root, &events);
    let dashboard = Dashboard::start(&root, &["--listen", "127.0.0.1:0"]);

    let first = api_json(&dashboard, &format!("/api/v0/children/{}", child_id_of(3)));
    let second = api_json(&dashboard, &format!("/api/v0/children/{second_id}"));

    assert_ne!(first["result"], serde_json::Value::Null, "{first}");
    assert_eq!(first["result"]["outcome"], serde_json::Value::Null);
    assert_eq!(first["issue"], 12);
    assert_eq!(second["result"], serde_json::Value::Null, "{second}");
    assert_eq!(second["issue"], serde_json::Value::Null);
}

#[test]
fn the_child_resource_ends_a_child_a_leftover_is_gone_and_keeps_the_row_when_the_event_is_removed()
{
    let gone = || {
        [
            (
                "2026-01-02T03:00:00Z",
                child_started_with_log("demo", 4, "/logs/a.log"),
            ),
            (
                "2026-01-02T03:30:00Z",
                Event::LeftoverChildGone {
                    project: "demo".into(),
                    slot: 1,
                    child: 4,
                    child_id: Some(child_id_of(4)),
                    child_log: "/logs/a.log".into(),
                    issue: None,
                },
            ),
        ]
    };
    let child = seeded_child(&gone(), &child_id_of(4));
    assert_ne!(child["result"], serde_json::Value::Null, "{child}");
    assert_eq!(child["result"]["outcome"], serde_json::Value::Null);
    assert_eq!(child["ended"], 1_767_324_600);

    // Old events are removed per table, so the closed row can outlive its leftover event.
    let root = scratch("leftover-events-removed");
    seed_events(&root, &gone());
    let db = rusqlite::Connection::open(root.join("katabatic.db")).unwrap();
    db.execute("DELETE FROM events WHERE kind = 'leftover-child-gone'", [])
        .unwrap();
    drop(db);
    let dashboard = Dashboard::start(&root, &["--listen", "127.0.0.1:0"]);
    let kept = api_json(&dashboard, &format!("/api/v0/children/{}", child_id_of(4)));
    assert_ne!(kept["result"], serde_json::Value::Null, "{kept}");
    assert_eq!(kept["ended"], 1_767_324_600);
}

#[test]
fn the_child_resource_is_not_ended_by_leftover_events_or_unstarted_children_of_another_identity() {
    let other = "01945f2c-0000-7000-8000-0000000000b5";
    let events = [
        (
            "2026-01-02T03:00:00Z",
            child_started_with_log("demo", 5, "/logs/a.log"),
        ),
        (
            "2026-01-02T03:10:00Z",
            Event::LeftoverChildEnded {
                project: "demo".into(),
                slot: 1,
                child: 5,
                child_id: Some(other.into()),
                child_log: "/logs/other.log".into(),
                issue: None,
            },
        ),
        (
            "2026-01-02T03:20:00Z",
            Event::LeftoverChildGone {
                project: "demo".into(),
                slot: 1,
                child: 5,
                child_id: Some(other.into()),
                child_log: "/logs/other.log".into(),
                issue: None,
            },
        ),
        (
            "2026-01-02T03:25:00Z",
            Event::LeftoverChildAskedToStop {
                project: "demo".into(),
                slot: 1,
                child: 5,
                child_id: Some(other.into()),
                child_log: "/logs/other.log".into(),
                issue: None,
            },
        ),
        (
            "2026-01-02T03:28:00Z",
            Event::LeftoverChildAskedToStop {
                project: "demo".into(),
                slot: 1,
                child: 5,
                child_id: Some(child_id_of(5)),
                child_log: "/logs/a.log".into(),
                issue: None,
            },
        ),
        (
            "2026-01-02T03:30:00Z",
            with_child_id(child_not_started_event("demo", 5), other),
        ),
    ];

    let child = seeded_child(&events, &child_id_of(5));

    assert_eq!(child["result"], serde_json::Value::Null, "{child}");
}

/// `ended`, a `child-ended`, as settled: the issue it worked, the reason it gave, and the
/// pull request and why it recorded.
fn settled(
    mut ended: Event,
    issue: Option<&str>,
    settle: Option<&str>,
    pr: Option<&str>,
    note_why: Option<&str>,
) -> Event {
    let Event::ChildEnded {
        issue: found_issue,
        settle_reason,
        pr_url,
        why,
        ..
    } = &mut ended
    else {
        unreachable!("not a ChildEnded event")
    };
    *found_issue = issue.map(Into::into);
    *settle_reason = settle.map(Into::into);
    *pr_url = pr.map(Into::into);
    *why = note_why.map(Into::into);
    ended
}

/// A State root whose History holds, oldest first, a completed Child of `demo` that merged its
/// pull request, a research Child of `demo` that gave a verdict, and a failed Child of `other`.
fn history_root(name: &str) -> PathBuf {
    let root = scratch(name);
    let done = |project: &str, child: u64, outcome: &str| {
        child_ended_event(project, child, "/l/c.log", Some(outcome), &[])
    };
    seed_events(
        &root,
        &[
            ("2026-01-03T01:00:00Z", child_started("demo", 1, 1, "work")),
            (
                "2026-01-03T01:09:05Z",
                settled(
                    done("demo", 1, "complete"),
                    Some("212"),
                    Some("merged"),
                    Some("https://forge.test/o/r/pull/41"),
                    None,
                ),
            ),
            (
                "2026-01-03T01:09:30Z",
                Event::Resumed {
                    project: "demo".into(),
                },
            ),
            (
                "2026-01-03T01:10:00Z",
                child_started("demo", 1, 2, "research"),
            ),
            (
                "2026-01-03T01:10:30Z",
                settled(
                    done("demo", 2, "complete"),
                    None,
                    Some("verdict"),
                    None,
                    Some("verdict recommend"),
                ),
            ),
            ("2026-01-03T01:11:00Z", child_started("other", 1, 3, "work")),
            ("2026-01-03T01:12:00Z", done("other", 3, "stalled-for-good")),
        ],
    );
    root
}

/// `ended`, a `child-ended`, whose reason is `reason`.
fn with_reason(mut ended: Event, reason: &str) -> Event {
    let Event::ChildEnded { reason: found, .. } = &mut ended else {
        unreachable!("not a ChildEnded event")
    };
    *found = Some(reason.into());
    ended
}

/// `history_root` with two Children of `demo` that finished before them (one that found nothing to
/// do, one that left its pull request open and saw it merged later) and the status file's
/// Tracker for `demo`.
fn api_golden_history_root() -> PathBuf {
    let root = history_root("api-golden-history");
    seed_events(
        &root,
        &[
            ("2026-01-03T00:50:00Z", child_started("demo", 1, 4, "work")),
            (
                "2026-01-03T00:55:00Z",
                with_reason(
                    child_ended_event("demo", 4, "/l/c.log", None, &[]),
                    "nothing-to-do",
                ),
            ),
            ("2026-01-03T00:56:00Z", child_started("demo", 1, 5, "work")),
            (
                "2026-01-03T00:58:00Z",
                settled(
                    child_ended_event("demo", 5, "/l/c.log", Some("complete"), &[]),
                    Some("9"),
                    Some("manual"),
                    Some("https://forge.test/o/r/pull/43"),
                    None,
                ),
            ),
            (
                "2026-01-03T01:30:00Z",
                Event::PrMerged {
                    project: "demo".into(),
                    slot: None,
                    child: None,
                    child_id: None,
                    issue: "9".into(),
                    pr_url: Some("https://forge.test/o/r/pull/43".into()),
                    late: true,
                },
            ),
        ],
    );
    status::write(
        &root,
        fixed_status_time(),
        &status_of_projects(vec![
            tracked_project("demo", "github"),
            project_status("other"),
        ]),
    )
    .unwrap();
    root
}

#[test]
fn the_history_resource_answers_the_finished_children_newest_first_with_their_facts() {
    let root = history_root("api-history");
    let dashboard = Dashboard::start(&root, &["--listen", "127.0.0.1:0"]);

    let history = api_json(&dashboard, "/api/v0/history");

    let rows = history["rows"].as_array().unwrap();
    let projects: Vec<_> = rows.iter().map(|row| row["project"].clone()).collect();
    assert_eq!(projects, ["other", "demo", "demo"], "{history}");
    assert!(rows.iter().all(|row| row["row"] == "child"), "{history}");
    let other = &rows[0];
    assert_eq!(other["id"], child_id_of(3));
    assert_eq!(other["number"], 3);
    assert_eq!(other["result"]["went"], "failed");
    assert_eq!(other["started"], 1_767_402_660);
    assert_eq!(other["ended"], 1_767_402_720);
    assert_eq!(other["duration"], 60);
    let research = &rows[1];
    assert_eq!(
        research["kind"],
        serde_json::json!({ "case": "known", "word": "research" })
    );
    assert_eq!(research["result"]["verdict"], "recommend");
    assert_eq!(research["settleReason"], "verdict");
    let work = &rows[2];
    assert_eq!(work["issue"], "212");
    assert_eq!(work["settleReason"], "merged");
    assert_eq!(work["mergedLater"], false);
    assert_eq!(work["pr"], 41);
}

#[test]
fn the_history_resource_gives_a_projects_own_events_among_its_children_by_when_they_happened() {
    let root = history_root("api-history-events");
    let dashboard = Dashboard::start(&root, &["--listen", "127.0.0.1:0"]);

    let history = api_json(&dashboard, "/api/v0/history?project=demo");

    let rows = history["rows"].as_array().unwrap();
    let shape: Vec<_> = rows
        .iter()
        .map(|row| match row["row"].as_str().unwrap() {
            "child" => row["number"].to_string(),
            kind => kind.to_string(),
        })
        .collect();
    assert_eq!(shape, ["2", "event", "1"], "{history}");
    let event = &rows[1];
    assert_eq!(event["at"], 1_767_402_570);
    assert_eq!(event["event"]["kind"], "resumed");
    assert_eq!(event["event"]["project"], "demo");
    assert_eq!(
        history["filter"],
        serde_json::json!({ "project": "demo", "failed": false })
    );
    assert_eq!(history["projects"], serde_json::json!(["demo", "other"]));

    let failures = api_json(&dashboard, "/api/v0/history?project=demo&failed=1");
    assert_eq!(failures["rows"], serde_json::json!([]), "{failures}");
    assert_eq!(
        failures["filter"],
        serde_json::json!({ "project": "demo", "failed": true })
    );
}

#[test]
fn the_history_resource_pages_with_an_older_cursor_and_runs_through_a_named_child() {
    let root = history_root("api-history-paging");
    let dashboard = Dashboard::start(&root, &["--listen", "127.0.0.1:0"]);

    let first = api_json(&dashboard, "/api/v0/history?size=2");

    assert_eq!(first["rows"].as_array().unwrap().len(), 2, "{first}");
    assert_eq!(first["older"], child_id_of(2));
    assert_eq!(first["paged"], false);
    assert_eq!(first["size"], 2);
    let rest = api_json(
        &dashboard,
        &format!("/api/v0/history?size=2&before={}", child_id_of(2)),
    );
    assert_eq!(rest["rows"][0]["number"], 1, "{rest}");
    assert_eq!(rest["older"], serde_json::Value::Null);
    assert_eq!(rest["paged"], true);

    let through = api_json(
        &dashboard,
        &format!("/api/v0/history?size=1&through={}", child_id_of(2)),
    );
    assert_eq!(through["rows"].as_array().unwrap().len(), 2, "{through}");
    assert_eq!(through["through"], child_id_of(2));
    assert_eq!(through["older"], child_id_of(2));
    assert_eq!(through["capped"], false);
    assert_eq!(through["cap"], 1000);
}

#[test]
fn the_history_resource_is_versioned_by_what_it_reads_and_not_modified_for_a_client_holding_it() {
    let root = history_root("api-history-version");
    let dashboard = Dashboard::start(&root, &["--listen", "127.0.0.1:0"]);
    let tag = etag_of(&dashboard.get("/api/v0/history")).to_string();

    let held = conditional_get(&dashboard, "/api/v0/history?size=1", &tag);
    assert!(held.starts_with("HTTP/1.1 304 Not Modified\r\n"), "{held}");
    assert_eq!(header_of(&held, "ETag"), Some(tag.as_str()));
    assert_eq!(body_of(&held), "");
    assert_ne!(tag, etag_of(&dashboard.get("/api/v0/events")));

    seed_events(
        &root,
        &[("2026-01-03T01:13:00Z", child_started("other", 2, 4, "work"))],
    );
    let after = dashboard.get("/api/v0/history");
    assert!(after.starts_with("HTTP/1.1 200"), "{after}");
    assert_ne!(etag_of(&after), tag);
    assert!(!conditional_get(&dashboard, "/api/v0/history", &tag).starts_with("HTTP/1.1 304"));
}

#[test]
fn the_history_resource_gives_the_trackers_the_status_names_and_says_when_the_events_are_unreadable()
 {
    let root = history_root("api-history-trackers");
    status::write(
        &root,
        fixed_status_time(),
        &status_of_projects(vec![
            tracked_project("demo", "github"),
            project_status("other"),
        ]),
    )
    .unwrap();
    let dashboard = Dashboard::start(&root, &["--listen", "127.0.0.1:0"]);

    let history = api_json(&dashboard, "/api/v0/history");

    assert_eq!(
        history["trackers"],
        serde_json::json!({ "demo": { "name": "github", "scope": "owner/repo" } })
    );

    let empty = scratch("api-history-missing");
    let dashboard = Dashboard::start(&empty, &["--listen", "127.0.0.1:0"]);
    let response = dashboard.get("/api/v0/history");
    assert!(response.starts_with("HTTP/1.1 503"), "{response}");
    assert!(header_of(&response, "ETag").is_none(), "{response}");
    assert!(
        header_of(&response, "X-Katabatic-Build").is_some(),
        "{response}"
    );
}

/// A GET of `path` that says it already holds `if_none_match`.
fn conditional_get(dashboard: &Dashboard, path: &str, if_none_match: &str) -> String {
    dashboard.request(&format!(
        "GET {path} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\
         If-None-Match: {if_none_match}\r\n\r\n"
    ))
}

#[test]
fn a_request_holding_the_current_etag_is_answered_not_modified_with_no_body() {
    let root = scratch("api-not-modified");
    seed_event_lines(
        &root,
        &[("2026-01-03.jsonl".into(), api_lines().join("\n"))],
    );
    let dashboard = Dashboard::start(&root, &["--listen", "127.0.0.1:0"]);
    for path in ["/api/v0/live", "/api/v0/events"] {
        let tag = etag_of(&dashboard.get(path)).to_string();

        let response = conditional_get(&dashboard, path, &tag);

        assert!(
            response.starts_with("HTTP/1.1 304 Not Modified\r\n"),
            "{response}"
        );
        assert_eq!(header_of(&response, "ETag"), Some(tag.as_str()));
        assert!(
            header_of(&response, "X-Katabatic-Build").is_some(),
            "{response}"
        );
        assert!(
            header_of(&response, "Content-Length").is_none(),
            "{response}"
        );
        assert!(header_of(&response, "Content-Type").is_none(), "{response}");
        assert_eq!(body_of(&response), "", "{response}");
    }
}

#[test]
fn a_head_holding_the_current_etag_is_answered_not_modified_too() {
    let root = scratch("api-head-not-modified");
    seed_event_lines(
        &root,
        &[("2026-01-03.jsonl".into(), api_lines().join("\n"))],
    );
    let dashboard = Dashboard::start(&root, &["--listen", "127.0.0.1:0"]);
    let tag = etag_of(&dashboard.get("/api/v0/events")).to_string();

    let response = dashboard.request(&format!(
        "HEAD /api/v0/events HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\
         If-None-Match: {tag}\r\n\r\n"
    ));

    assert!(
        response.starts_with("HTTP/1.1 304 Not Modified\r\n"),
        "{response}"
    );
    assert_eq!(header_of(&response, "ETag"), Some(tag.as_str()));
    assert_eq!(body_of(&response), "");
}

#[test]
fn an_if_none_match_that_does_not_name_the_current_etag_gets_the_whole_answer() {
    let root = scratch("api-etag-other");
    seed_event_lines(
        &root,
        &[("2026-01-03.jsonl".into(), api_lines().join("\n"))],
    );
    let dashboard = Dashboard::start(&root, &["--listen", "127.0.0.1:0"]);
    let tag = etag_of(&dashboard.get("/api/v0/events")).to_string();
    let current = &tag[1..tag.len() - 1];

    for other in [
        "\"0000000000000000\"".to_string(),
        format!("\"x{current}\""),
        // Unquoted is no entity tag at all.
        current.to_string(),
        String::new(),
    ] {
        let response = conditional_get(&dashboard, "/api/v0/events", &other);
        assert!(
            response.starts_with("HTTP/1.1 200 OK\r\n"),
            "{other}: {response}"
        );
        assert_eq!(header_of(&response, "ETag"), Some(tag.as_str()));
        assert!(body_of(&response).contains("child-ended"), "{response}");
    }
    // Held among others, as a weak tag, or as anything at all.
    for held in [
        format!("\"0000000000000000\", {tag}"),
        format!("\"1\",{tag},\"2\""),
        format!("W/{tag}"),
        "*".to_string(),
    ] {
        let response = conditional_get(&dashboard, "/api/v0/events", &held);
        assert!(
            response.starts_with("HTTP/1.1 304 Not Modified\r\n"),
            "{held}: {response}"
        );
    }
}

/// Sets the mtime of `status.json` without touching what it says.
fn set_status_mtime(root: &Path, to: SystemTime) {
    fs::File::options()
        .write(true)
        .open(root.join("status.json"))
        .unwrap()
        .set_modified(to)
        .unwrap();
}

#[test]
fn the_etags_move_when_the_status_file_is_rewritten_or_touched() {
    let root = scratch("api-etag-status");
    seed_event_lines(
        &root,
        &[("2026-01-03.jsonl".into(), api_lines().join("\n"))],
    );
    let status = status_with(2, vec![idle_slot(0), idle_slot(1)]);
    status::write(&root, fixed_status_time(), &status).unwrap();
    set_status_mtime(&root, UNIX_EPOCH + Duration::from_secs(1_767_323_045));
    let dashboard = Dashboard::start(&root, &["--listen", "127.0.0.1:0"]);
    let tags = |dashboard: &Dashboard| {
        ["/api/v0/live", "/api/v0/events"].map(|path| etag_of(&dashboard.get(path)).to_string())
    };
    let before = tags(&dashboard);
    assert_eq!(
        before,
        tags(&dashboard),
        "nothing changed, so neither does a tag"
    );

    // Same bytes, only the mtime moves.
    set_status_mtime(&root, UNIX_EPOCH + Duration::from_secs(1_767_323_100));
    let touched = tags(&dashboard);
    for (old, new) in before.iter().zip(&touched) {
        assert_ne!(old, new);
    }

    // The writer's own rewrite, as the same document of the same size.
    status::write(&root, fixed_status_time(), &status).unwrap();
    set_status_mtime(&root, UNIX_EPOCH + Duration::from_secs(1_767_323_100));
    for (old, new) in touched.iter().zip(&tags(&dashboard)) {
        assert_ne!(old, new);
    }
}

#[test]
fn the_etags_move_when_an_event_is_recorded_and_not_before() {
    let root = scratch("api-etag-event");
    let resumed = |project: &str| Event::Resumed {
        project: project.into(),
    };
    seed_events(&root, &[("2026-01-02T05:00:00Z", resumed("a"))]);
    let dashboard = Dashboard::start(&root, &["--listen", "127.0.0.1:0"]);
    let tags = |dashboard: &Dashboard| {
        ["/api/v0/live", "/api/v0/events"].map(|path| etag_of(&dashboard.get(path)).to_string())
    };
    let first = tags(&dashboard);
    assert_eq!(first, tags(&dashboard));

    // With the writer gone, the database is read as it lies in its file.
    seed_events(&root, &[("2026-01-02T05:00:01Z", resumed("b"))]);
    let second = tags(&dashboard);
    for (old, new) in first.iter().zip(&second) {
        assert_ne!(old, new);
    }

    // With a writer still holding it open, a commit lands in the `-wal` first.
    let mut writer = Writer::new(&root, Vec::new()).unwrap();
    let held = tags(&dashboard);
    writer
        .write(
            parse_rfc3339("2026-01-02T05:00:02Z").unwrap(),
            &resumed("c"),
        )
        .unwrap();
    let third = tags(&dashboard);
    for (old, new) in held.iter().zip(&third) {
        assert_ne!(old, new);
    }
    assert_eq!(third, tags(&dashboard));
}

#[test]
fn the_live_etag_moves_when_a_shown_projects_pause_file_is_written_or_removed() {
    let root = scratch("api-etag-pause");
    seed_event_lines(
        &root,
        &[("2026-01-03.jsonl".into(), api_lines().join("\n"))],
    );
    let mut status = status_with(1, vec![idle_slot(0)]);
    status.projects = vec![project_status("demo")];
    status::write(&root, fixed_status_time(), &status).unwrap();
    let dashboard = Dashboard::start(&root, &["--listen", "127.0.0.1:0"]);
    let live = |dashboard: &Dashboard| etag_of(&dashboard.get("/api/v0/live")).to_string();
    let events = |dashboard: &Dashboard| etag_of(&dashboard.get("/api/v0/events")).to_string();
    let (bare, bare_events) = (live(&dashboard), events(&dashboard));
    assert_eq!(bare, live(&dashboard));

    let at = UNIX_EPOCH + Duration::from_secs(1_767_400_000);
    let pause = katabatic::pauses::Pause {
        made: at,
        origin: katabatic::requests::Origin::Dashboard,
        ends: at + Duration::from_secs(3600),
    };
    katabatic::pauses::write(&root, "demo", &pause).unwrap();
    let paused = live(&dashboard);
    assert_ne!(bare, paused, "a pause file written");
    assert_eq!(paused, live(&dashboard));

    katabatic::pauses::remove(&root, "demo").unwrap();
    let resumed = live(&dashboard);
    assert_ne!(paused, resumed, "a pause file removed");
    assert_eq!(bare, resumed, "absent is the same value as it was");

    // The events list does not read the pause files, so its version holds.
    katabatic::pauses::write(&root, "demo", &pause).unwrap();
    assert_eq!(bare_events, events(&dashboard));
    // A pause of a Project the view does not show moves nothing.
    katabatic::pauses::write(&root, "elsewhere", &pause).unwrap();
    katabatic::pauses::remove(&root, "demo").unwrap();
    assert_eq!(bare, live(&dashboard));
}

#[test]
fn the_live_view_carries_the_events_lists_version_as_its_etag_and_it_moves_with_an_event() {
    let root = scratch("api-live-versions");
    let resumed = |project: &str| Event::Resumed {
        project: project.into(),
    };
    seed_events(&root, &[("2026-01-02T05:00:00Z", resumed("a"))]);
    let dashboard = Dashboard::start(&root, &["--listen", "127.0.0.1:0"]);
    // The tag as it goes in the header, quotes and all, so a client can send it back as it is.
    let listed = |dashboard: &Dashboard| {
        let live = api_json(dashboard, "/api/v0/live");
        let events = etag_of(&dashboard.get("/api/v0/events")).to_string();
        let held = live["versions"]["events"].as_str().unwrap().to_string();
        assert_eq!(held, events, "{live}");
        // Each list's own version, as that list's resource gives it.
        let projects = etag_of(&dashboard.get("/api/v0/projects")).to_string();
        assert_eq!(live["versions"]["projects"], projects, "{live}");
        let history = etag_of(&dashboard.get("/api/v0/history")).to_string();
        assert_eq!(live["versions"]["history"], history, "{live}");
        assert_eq!(live["versions"].as_object().unwrap().len(), 3, "{live}");
        held
    };
    let first = listed(&dashboard);

    // The tag it carries is the one that earns a 304 for any Events URL.
    for path in ["/api/v0/events", "/api/v0/events?routine=1&size=5"] {
        let response = conditional_get(&dashboard, path, &first);
        assert!(response.starts_with("HTTP/1.1 304"), "{path}: {response}");
    }

    seed_events(&root, &[("2026-01-02T05:00:01Z", resumed("b"))]);
    assert_ne!(first, listed(&dashboard));
}

#[test]
fn not_modified_answers_keep_the_connection_open_for_the_next_request() {
    let root = scratch("api-etag-keep-alive");
    seed_event_lines(
        &root,
        &[("2026-01-03.jsonl".into(), api_lines().join("\n"))],
    );
    let dashboard = Dashboard::start(&root, &["--listen", "127.0.0.1:0"]);
    let tag = etag_of(&dashboard.get("/api/v0/events")).to_string();
    let mut stream = TcpStream::connect(&dashboard.serving).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(10)))
        .unwrap();
    let ask =
        format!("GET /api/v0/events HTTP/1.1\r\nHost: localhost\r\nIf-None-Match: {tag}\r\n\r\n");
    for _ in 0..3 {
        stream.write_all(ask.as_bytes()).unwrap();
        // The head is the whole answer, so reading to its end cannot wait on a body.
        let mut answer = Vec::new();
        while !answer.ends_with(b"\r\n\r\n") {
            let mut byte = [0u8; 1];
            stream.read_exact(&mut byte).unwrap();
            answer.push(byte[0]);
        }
        let answer = String::from_utf8(answer).unwrap();
        assert!(
            answer.starts_with("HTTP/1.1 304 Not Modified\r\n"),
            "{answer}"
        );
        assert_eq!(
            header_of(&answer, "Connection"),
            Some("keep-alive"),
            "{answer}"
        );
    }
}

#[test]
fn reading_a_version_writes_nothing_under_the_state_root() {
    let root = scratch("api-etag-read-only");
    seed_event_lines(
        &root,
        &[("2026-01-03.jsonl".into(), api_lines().join("\n"))],
    );
    status::write(
        &root,
        fixed_status_time(),
        &status_with(1, vec![idle_slot(0)]),
    )
    .unwrap();
    let before = tree(&root);
    let dashboard = Dashboard::start(&root, &["--listen", "127.0.0.1:0"]);
    for path in ["/api/v0/live", "/api/v0/events"] {
        let tag = etag_of(&dashboard.get(path)).to_string();
        assert!(
            conditional_get(&dashboard, path, &tag).starts_with("HTTP/1.1 304"),
            "{path}"
        );
    }
    assert_eq!(tree(&root), before);
}

#[test]
fn a_json_pause_answers_200_with_the_project_and_its_pause_and_writes_the_file() {
    let (root, dashboard) = dashboard_with_an_applied_build("api-pause", true);
    let token = page_token(&dashboard);
    let before = SystemTime::now();

    let response = post_json(
        &dashboard,
        "/api/v0/pause",
        &json_headers(&dashboard, &token),
        "{\"project\":\"demo\"}",
    );

    assert!(response.starts_with("HTTP/1.1 200"), "{response}");
    assert!(
        header_of(&response, "X-Katabatic-Build").is_some(),
        "{response}"
    );
    let answer: serde_json::Value = serde_json::from_str(body_of(&response)).unwrap();
    assert_eq!(answer["project"], "demo", "{response}");
    let pause = &answer["pause"];
    let epoch = |at: SystemTime| at.duration_since(SystemTime::UNIX_EPOCH).unwrap().as_secs();
    assert_eq!(
        answer.as_object().map(|answer| answer.len()),
        Some(2),
        "{response}"
    );
    let made = pause["made"]
        .as_u64()
        .unwrap_or_else(|| panic!("{response}"));
    assert!(
        (epoch(before)..=epoch(before) + 10).contains(&made),
        "{response}"
    );
    assert_eq!(
        pause["origin"],
        serde_json::json!({"via": "dashboard", "user": null})
    );
    assert_eq!(
        pause["ends"].as_u64().unwrap(),
        made + LONGEST,
        "{response}"
    );
    let Some(katabatic::pauses::Found::Known(file)) = katabatic::pauses::read(&root, "demo") else {
        panic!("no pause file: {response}");
    };
    assert_eq!(epoch(file.ends), made + LONGEST);
}

#[test]
fn a_json_resume_answers_200_with_no_pause_and_removes_the_file() {
    let (root, dashboard) = dashboard_with_an_applied_build("api-resume", true);
    let token = page_token(&dashboard);
    let headers = json_headers(&dashboard, &token);
    let paused = post_json(
        &dashboard,
        "/api/v0/pause",
        &headers,
        "{\"project\":\"demo\"}",
    );
    assert!(paused.starts_with("HTTP/1.1 200"), "{paused}");
    assert!(katabatic::pauses::read(&root, "demo").is_some());

    let response = post_json(
        &dashboard,
        "/api/v0/resume",
        &headers,
        "{\"project\":\"demo\"}",
    );

    assert!(response.starts_with("HTTP/1.1 200"), "{response}");
    let answer: serde_json::Value = serde_json::from_str(body_of(&response)).unwrap();
    assert_eq!(
        answer,
        serde_json::json!({"project": "demo", "pause": null})
    );
    assert_eq!(katabatic::pauses::read(&root, "demo"), None);
}

#[test]
fn a_json_pause_or_resume_of_an_undeclared_project_is_refused_with_the_fact_and_writes_nothing() {
    let (root, dashboard) = dashboard_with_an_applied_build("api-pause-undeclared", true);
    let token = page_token(&dashboard);
    for path in ["/api/v0/pause", "/api/v0/resume"] {
        let response = post_json(
            &dashboard,
            path,
            &json_headers(&dashboard, &token),
            "{\"project\":\"nobody\"}",
        );
        assert_eq!(
            api_refusal(&response),
            ("400 Bad Request".into(), "refused".into()),
            "{path}: {response}"
        );
        let answer: serde_json::Value = serde_json::from_str(body_of(&response)).unwrap();
        assert_eq!(answer["refused"], "undeclared", "{path}: {response}");
        assert_eq!(katabatic::pauses::read(&root, "nobody"), None);
    }
}

#[test]
fn a_json_pause_or_resume_with_nothing_applied_is_refused_and_writes_nothing() {
    let root = scratch("api-pause-unapplied");
    let dashboard = dashboard_with_projects_at(
        &root,
        "api-pause-unapplied",
        project_actions_projects(),
        true,
    );
    let token = page_token(&dashboard);
    for path in ["/api/v0/pause", "/api/v0/resume"] {
        let response = post_json(
            &dashboard,
            path,
            &json_headers(&dashboard, &token),
            "{\"project\":\"demo\"}",
        );
        assert_eq!(
            api_refusal(&response),
            ("409 Conflict".into(), "no-description".into()),
            "{path}: {response}"
        );
    }
    assert_eq!(katabatic::pauses::read(&root, "demo"), None);
}

#[test]
fn a_json_pause_or_resume_that_cannot_touch_the_state_root_answers_500_cannot_write() {
    let (root, dashboard) = dashboard_with_an_applied_build("api-pause-cannot-write", true);
    let token = page_token(&dashboard);
    // A file where the Projects' directory should be, so nothing under it can be made or removed.
    let projects = root.join("projects");
    let _ = fs::remove_dir_all(&projects);
    fs::write(&projects, "not a directory").unwrap();
    for path in ["/api/v0/pause", "/api/v0/resume"] {
        let response = post_json(
            &dashboard,
            path,
            &json_headers(&dashboard, &token),
            "{\"project\":\"demo\"}",
        );
        assert_eq!(
            api_refusal(&response),
            ("500 Internal Server Error".into(), "cannot-write".into()),
            "{path}: {response}"
        );
    }
}

#[test]
fn a_json_pause_or_resume_from_a_stale_page_is_refused_and_writes_nothing() {
    let (root, dashboard) = dashboard_with_an_applied_build("api-pause-stale", true);
    let token = page_token(&dashboard);
    let stale = json_headers(&dashboard, &format!("{token}0"));
    for path in ["/api/v0/pause", "/api/v0/resume"] {
        let response = post_json(&dashboard, path, &stale, "{\"project\":\"demo\"}");
        assert_eq!(
            api_refusal(&response),
            ("403 Forbidden".into(), "stale-page".into()),
            "{path}: {response}"
        );
    }
    assert_eq!(katabatic::pauses::read(&root, "demo"), None);
}

/// A State root whose Events database holds `lines`, as the request-answer tests read it.
fn request_answer_root(name: &str, lines: &[&str]) -> PathBuf {
    let root = scratch(name);
    seed_event_lines(&root, &[("2026-01-03.jsonl".into(), lines.join("\n"))]);
    root
}

#[test]
fn a_request_with_no_answer_is_pending() {
    let root = request_answer_root("api-request-pending", &api_lines());
    let dashboard = Dashboard::start(&root, &["--listen", "127.0.0.1:0"]);

    let answer = api_json(&dashboard, "/api/v0/requests/req-1");

    assert_eq!(answer, serde_json::json!({ "answer": "pending" }));
}

#[test]
fn an_accepted_request_is_answered_with_when_its_kind_and_its_target() {
    let root = request_answer_root(
        "api-request-accepted",
        &[
            r#"{"schema":1,"at":"2026-01-03T01:00:00Z","event":"request-accepted","request":"req-1","kind":"check-now","target":"demo","origin":{"via":"cli","user":"sam"}}"#,
        ],
    );
    let dashboard = Dashboard::start(&root, &["--listen", "127.0.0.1:0"]);

    let answer = api_json(&dashboard, "/api/v0/requests/req-1");

    assert_eq!(
        answer,
        serde_json::json!({
            "answer": "accepted",
            "at": 1_767_402_000,
            "kind": "check-now",
            "target": "demo",
        })
    );
}

#[test]
fn a_refused_request_is_answered_with_its_reason() {
    let root = request_answer_root(
        "api-request-refused",
        &[
            r#"{"schema":1,"at":"2026-01-03T01:00:00Z","event":"request-refused","request":"req-2","kind":"abort","target":"c-9","origin":{"via":"dashboard"},"reason":"no-such-child"}"#,
        ],
    );
    let dashboard = Dashboard::start(&root, &["--listen", "127.0.0.1:0"]);

    let answer = api_json(&dashboard, "/api/v0/requests/req-2");

    assert_eq!(
        answer,
        serde_json::json!({
            "answer": "refused",
            "at": 1_767_402_000,
            "kind": "abort",
            "target": "c-9",
            "reason": "no-such-child",
        })
    );
}

#[test]
fn the_request_answer_is_versioned_and_a_held_version_is_answered_not_modified() {
    let root = request_answer_root("api-request-etag", &api_lines());
    let dashboard = Dashboard::start(&root, &["--listen", "127.0.0.1:0"]);
    let tag = etag_of(&dashboard.get("/api/v0/requests/req-1")).to_string();

    let response = dashboard.request(&format!(
        "GET /api/v0/requests/req-1 HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\
         If-None-Match: {tag}\r\n\r\n"
    ));

    assert!(
        response.starts_with("HTTP/1.1 304 Not Modified\r\n"),
        "{response}"
    );
    assert_eq!(header_of(&response, "ETag"), Some(tag.as_str()));
}

#[test]
fn a_pending_request_answer_changes_version_when_its_answer_is_recorded() {
    let root = request_answer_root("api-request-etag-moves", &api_lines());
    let dashboard = Dashboard::start(&root, &["--listen", "127.0.0.1:0"]);
    let tag = etag_of(&dashboard.get("/api/v0/requests/req-1")).to_string();

    seed_events(
        &root,
        &[(
            "2026-01-03T01:00:09Z",
            Event::RequestAccepted {
                request: "req-1".into(),
                kind: katabatic::requests::Kind::CheckNow.into(),
                target: "demo".into(),
                origin: katabatic::requests::Origin::Dashboard.into(),
            },
        )],
    );
    let response = dashboard.request(&format!(
        "GET /api/v0/requests/req-1 HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\
         If-None-Match: {tag}\r\n\r\n"
    ));

    assert!(response.starts_with("HTTP/1.1 200"), "{response}");
    assert!(response.contains("\"answer\":\"accepted\""), "{response}");
    assert_ne!(etag_of(&response), tag);
}

#[test]
fn the_request_answer_without_an_events_database_is_unavailable() {
    let root = scratch("api-request-no-database");
    let dashboard = Dashboard::start(&root, &["--listen", "127.0.0.1:0"]);

    let response = dashboard.get("/api/v0/requests/req-1");

    assert!(response.starts_with("HTTP/1.1 503"), "{response}");
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(body_of(&response)).unwrap(),
        serde_json::json!({ "unavailable": "missing" })
    );
}

#[test]
fn a_path_under_requests_without_exactly_one_id_is_not_found() {
    let root = request_answer_root("api-request-not-found", &api_lines());
    let dashboard = Dashboard::start(&root, &["--listen", "127.0.0.1:0"]);

    for path in [
        "/api/v0/requests/",
        "/api/v0/requests",
        "/api/v0/requests/req-1/more",
    ] {
        let response = dashboard.get(path);
        assert!(response.starts_with("HTTP/1.1 404"), "{path}: {response}");
        assert!(response.contains("not-found"), "{path}: {response}");
        assert!(header_of(&response, "ETag").is_none(), "{path}: {response}");
    }
}

#[test]
fn a_refusal_this_build_has_no_word_for_is_unknown_beside_the_word_it_was_written_with() {
    let root = request_answer_root(
        "api-request-unknown-reason",
        &[
            r#"{"schema":1,"at":"2026-01-03T01:00:00Z","event":"request-refused","request":"r-1","kind":"check-now","target":"demo","origin":{"via":"cli","user":"sam"},"reason":"too-sunny"}"#,
            r#"{"schema":1,"at":"2026-01-03T01:00:01Z","event":"request-refused","request":"r-2","reason":"<b>too sunny</b>"}"#,
            r#"{"schema":1,"at":"2026-01-03T01:00:02Z","event":"request-refused","request":"r-3"}"#,
        ],
    );
    let dashboard = Dashboard::start(&root, &["--listen", "127.0.0.1:0"]);

    assert_eq!(
        api_json(&dashboard, "/api/v0/requests/r-1"),
        serde_json::json!({
            "answer": "refused", "at": 1_767_402_000, "kind": "check-now", "target": "demo",
            "reason": "unknown", "written": "too-sunny",
        })
    );
    for (id, at) in [("r-2", 1_767_402_001), ("r-3", 1_767_402_002)] {
        assert_eq!(
            api_json(&dashboard, &format!("/api/v0/requests/{id}")),
            serde_json::json!({
                "answer": "refused", "at": at, "kind": null, "target": null,
                "reason": "unknown", "written": null,
            }),
            "{id}"
        );
    }
}

/// The token in the `katabatic-token` meta element of the app page at `/`, if it has one.
fn app_page_token(dashboard: &Dashboard) -> Option<String> {
    app_page_token_at(dashboard, "/")
}

/// The token in the `katabatic-token` meta element of the app page at `path`, if it has one.
fn app_page_token_at(dashboard: &Dashboard, path: &str) -> Option<String> {
    let page = body_of(&dashboard.get(path)).to_string();
    let rest = page
        .split_once("<meta name=\"katabatic-token\" content=\"")?
        .1;
    Some(rest.split_once('"')?.0.to_string())
}

#[test]
fn with_actions_on_every_app_page_carries_one_token_in_a_meta_element() {
    let root = scratch("app-token");
    let _lock = katabatic::lock::acquire(&root).unwrap();
    let dashboard = dashboard_with_a_running_child(&root, true);
    let token = app_page_token(&dashboard).expect("no katabatic-token meta element");
    assert_eq!(
        app_page_token_at(&dashboard, "/events"),
        Some(token.clone())
    );
    let page = dashboard.get("/");
    let page = body_of(&page);
    assert!(
        page.find("katabatic-token").unwrap() < page.find("</head>").unwrap(),
        "{page}"
    );
    let response = post_json(
        &dashboard,
        "/api/v0/abort",
        &json_headers(&dashboard, &token),
        &format!("{{\"child\":\"{}\"}}", child_id_of(7)),
    );
    assert!(response.starts_with("HTTP/1.1 202"), "{response}");
}

#[test]
fn with_actions_off_the_apps_page_has_no_token_element() {
    let root = scratch("app-no-token");
    let _lock = katabatic::lock::acquire(&root).unwrap();
    let dashboard = dashboard_with_a_running_child(&root, false);
    let response = dashboard.get("/events");
    assert!(response.starts_with("HTTP/1.1 200"), "{response}");
    assert!(!response.contains("katabatic-token"), "{response}");
}

#[test]
fn the_token_is_in_no_polled_resource_nor_the_inlined_live_block() {
    let root = scratch("app-token-unpolled");
    let _lock = katabatic::lock::acquire(&root).unwrap();
    let dashboard = dashboard_with_a_running_child(&root, true);
    let token = app_page_token(&dashboard).expect("no katabatic-token meta element");
    for path in ["/api/v0/live", "/api/v0/events", "/api/v0/requests/req-1"] {
        let response = dashboard.get(path);
        assert!(response.starts_with("HTTP/1.1 200"), "{path}: {response}");
        assert!(!response.contains(&token), "{path}: {response}");
    }
    let page = dashboard.get("/events");
    assert!(!live_block(body_of(&page)).contains(&token), "{page}");
}

#[test]
fn an_accepted_json_request_answers_with_the_applied_builds_max_age() {
    let (root, dashboard) = dashboard_with_an_applied_build("api-accepted-max-age", true);
    let _lock = katabatic::lock::acquire(&root).unwrap();
    let token = page_token(&dashboard);

    let response = post_json(
        &dashboard,
        "/api/v0/check-now",
        &json_headers(&dashboard, &token),
        "{\"project\":\"demo\"}",
    );

    assert!(response.starts_with("HTTP/1.1 202"), "{response}");
    let answer: serde_json::Value = serde_json::from_str(body_of(&response)).unwrap();
    assert_eq!(answer["maxAge"], 31, "{response}");
}

#[test]
fn a_json_pause_with_a_length_pauses_for_that_length() {
    let (root, dashboard) = dashboard_with_an_applied_build("api-pause-length", true);
    let token = page_token(&dashboard);

    let response = post_json(
        &dashboard,
        "/api/v0/pause",
        &json_headers(&dashboard, &token),
        "{\"project\":\"demo\",\"length\":\"2h\"}",
    );

    assert!(response.starts_with("HTTP/1.1 200"), "{response}");
    let answer: serde_json::Value = serde_json::from_str(body_of(&response)).unwrap();
    let made = answer["pause"]["made"].as_u64().unwrap();
    assert_eq!(answer["pause"]["ends"].as_u64().unwrap(), made + 7200);
    let Some(katabatic::pauses::Found::Known(file)) = katabatic::pauses::read(&root, "demo") else {
        panic!("no pause file: {response}");
    };
    assert_ends_in(file.ends, 7200);
}

#[test]
fn a_json_pause_with_a_bad_length_is_refused_and_writes_nothing() {
    let (root, dashboard) = dashboard_with_an_applied_build("api-pause-bad-length", true);
    let token = page_token(&dashboard);
    let headers = json_headers(&dashboard, &token);
    for (length, status, error, refused) in [
        ("\"soon\"", "400", "refused", Some("not-a-length")),
        ("\"0h\"", "400", "refused", Some("not-a-length")),
        ("\"2 hours\"", "400", "refused", Some("not-a-length")),
        ("\"30d\"", "400", "refused", Some("too-long")),
        ("7200", "400", "bad-body", None),
        ("[\"2h\"]", "400", "bad-body", None),
    ] {
        let response = post_json(
            &dashboard,
            "/api/v0/pause",
            &headers,
            &format!("{{\"project\":\"demo\",\"length\":{length}}}"),
        );
        assert!(
            response.starts_with(&format!("HTTP/1.1 {status}")),
            "{length}: {response}"
        );
        let answer: serde_json::Value = serde_json::from_str(body_of(&response)).unwrap();
        assert_eq!(answer["error"], error, "{length}: {response}");
        assert_eq!(
            answer.get("refused").and_then(|word| word.as_str()),
            refused,
            "{length}: {response}"
        );
        assert_eq!(katabatic::pauses::read(&root, "demo"), None, "{length}");
    }
}

#[test]
fn a_json_pause_with_a_null_length_pauses_for_the_longest_pause() {
    let (root, dashboard) = dashboard_with_an_applied_build("api-pause-null-length", true);
    let token = page_token(&dashboard);

    let response = post_json(
        &dashboard,
        "/api/v0/pause",
        &json_headers(&dashboard, &token),
        "{\"project\":\"demo\",\"length\":null}",
    );

    assert!(response.starts_with("HTTP/1.1 200"), "{response}");
    let Some(katabatic::pauses::Found::Known(file)) = katabatic::pauses::read(&root, "demo") else {
        panic!("no pause file: {response}");
    };
    assert_ends_in(file.ends, LONGEST);
}

/// 2100-01-01T00:00:00Z: a pause that has not ended on any clock a test runs under.
const FAR_FUTURE: u64 = 4_102_444_800;

/// The pause files that go with `api_live_projects`: the pauses its status also names.
fn write_live_pause_files(root: &Path) {
    let pause = katabatic::pauses::Pause {
        made: UNIX_EPOCH + Duration::from_secs(1_767_312_000),
        origin: katabatic::requests::Origin::Cli {
            user: "operator".into(),
        },
        ends: UNIX_EPOCH + Duration::from_secs(FAR_FUTURE),
    };
    katabatic::pauses::write(root, "napping", &pause).unwrap();
    write_raw_pause_file(root, "partial", r#"{"ends":"2100-01-01T00:00:00Z"}"#);
}

/// Writes `text` as `name`'s pause file as it stands, for one the writer would not make.
fn write_raw_pause_file(root: &Path, name: &str, text: &str) {
    let file = katabatic::pauses::path(root, name);
    fs::create_dir_all(file.parent().unwrap()).unwrap();
    fs::write(file, text).unwrap();
}

/// Writes `name`'s pause file, made by the Dashboard, ending `ends` seconds after the epoch.
fn write_pause_file(root: &Path, name: &str, ends: u64) {
    let made = UNIX_EPOCH + Duration::from_secs(1_767_312_000);
    let pause = katabatic::pauses::Pause {
        made,
        origin: katabatic::requests::Origin::Dashboard,
        ends: UNIX_EPOCH + Duration::from_secs(ends),
    };
    katabatic::pauses::write(root, name, &pause).unwrap();
}

#[test]
fn the_live_resource_gives_a_projects_pause_from_its_pause_file_over_the_status() {
    let root = scratch("api-live-pause-file");
    let dashboard_root = root.clone();
    let stale = ProjectStatus {
        pause: Some(PauseStatus {
            made: None,
            origin: None,
            ends: "2100-01-01T00:00:00Z".to_string(),
        }),
        ..project_status("demo")
    };
    write_pause_file(&root, "demo", FAR_FUTURE + 3600);
    let dashboard =
        dashboard_with_projects_at(&dashboard_root, "api-live-pause-file", vec![stale], false);
    let live = api_json(&dashboard, "/api/v0/live");

    assert_eq!(
        live["projects"][0]["pause"],
        serde_json::json!({
            "made": 1_767_312_000,
            "origin": { "via": "dashboard", "user": null },
            "ends": FAR_FUTURE + 3600,
        }),
        "{live}"
    );
}

fn live_pauses(dashboard: &Dashboard) -> Vec<serde_json::Value> {
    let live = api_json(dashboard, "/api/v0/live");
    let projects = live["projects"].as_array().unwrap();
    projects.iter().map(|p| p["pause"].clone()).collect()
}

fn status_pause_ending(ends: &str) -> Option<PauseStatus> {
    Some(PauseStatus {
        made: None,
        origin: None,
        ends: ends.to_string(),
    })
}

#[test]
fn the_live_resource_shows_a_pause_file_the_status_has_not_yet_heard_of() {
    let root = scratch("api-live-pause-new");
    write_pause_file(&root, "demo", FAR_FUTURE);
    let dashboard = dashboard_with_projects_at(
        &root,
        "api-live-pause-new",
        vec![project_status("demo")],
        false,
    );

    assert_eq!(
        live_pauses(&dashboard),
        [serde_json::json!({
            "made": 1_767_312_000,
            "origin": { "via": "dashboard", "user": null },
            "ends": FAR_FUTURE,
        })]
    );
}

#[test]
fn the_live_resource_shows_no_pause_for_a_status_pause_whose_file_is_gone() {
    let root = scratch("api-live-pause-resumed");
    let project = ProjectStatus {
        pause: status_pause_ending("2100-01-01T00:00:00Z"),
        ..project_status("demo")
    };
    let dashboard =
        dashboard_with_projects_at(&root, "api-live-pause-resumed", vec![project], false);

    assert_eq!(live_pauses(&dashboard), [serde_json::Value::Null]);
}

#[test]
fn the_live_resource_shows_no_pause_for_a_pause_file_whose_end_has_passed() {
    let root = scratch("api-live-pause-expired");
    // Still in the status too: Katabatic has not yet scanned and removed it.
    let project = ProjectStatus {
        pause: status_pause_ending("2026-01-02T03:04:05Z"),
        ..project_status("demo")
    };
    write_pause_file(&root, "demo", 1_767_323_045);
    let dashboard =
        dashboard_with_projects_at(&root, "api-live-pause-expired", vec![project], false);

    assert_eq!(live_pauses(&dashboard), [serde_json::Value::Null]);
}

#[test]
fn the_live_resource_reads_no_pause_file_outside_the_projects_directory() {
    let root = scratch("api-live-pause-escape");
    // `projects/../elsewhere/pause.json` is the State root's own `elsewhere/pause.json`.
    write_pause_file(&root, "demo", FAR_FUTURE);
    let escaped = root.join("elsewhere");
    fs::create_dir_all(&escaped).unwrap();
    fs::copy(
        katabatic::pauses::path(&root, "demo"),
        escaped.join(katabatic::pauses::path(&root, "demo").file_name().unwrap()),
    )
    .unwrap();
    let dashboard = dashboard_with_projects_at(
        &root,
        "api-live-pause-escape",
        vec![project_status("../elsewhere")],
        false,
    );

    assert_eq!(live_pauses(&dashboard), [serde_json::Value::Null]);
}
