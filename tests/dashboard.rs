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

/// A `child-claimed` event of `slot` for `issue`: the row it makes is running with no Child log.
fn child_claimed_event(project: &str, slot: u32, child: u64, issue: &str) -> Event {
    Event::ChildClaimed {
        project: project.into(),
        slot,
        child,
        child_id: Some(child_id_of(child)),
        issue: issue.into(),
        record_id: None,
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

#[test]
fn with_actions_on_projects_still_answers_todays_page_with_its_forms() {
    let root = scratch("app-projects-actions-on");
    let dashboard = dashboard_with_projects_at(
        &root,
        "app-projects-actions-on",
        project_actions_projects(),
        true,
    );
    let response = dashboard.get("/projects");
    assert!(response.starts_with("HTTP/1.1 200"), "{response}");
    assert!(!response.contains("Content-Security-Policy"), "{response}");
    assert!(!response.contains("id=\"live\""), "{response}");
    assert!(!response.contains("id=\"projects\""), "{response}");
    assert!(response.contains("<form method=\"post\""), "{response}");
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
fn every_other_path_answers_todays_page_without_the_apps_policy() {
    let root = scratch("app-only-events");
    let dashboard = dashboard_with_actions_at(&root);
    for path in ["/", "/projects"] {
        let response = dashboard.get(path);
        assert!(!response.contains("Content-Security-Policy"), "{response}");
        assert!(response.contains("<style>"), "{path}: {response}");
        assert!(!response.contains("id=\"live\""), "{path}: {response}");
    }
}

#[test]
fn the_list_pages_carry_the_refresh_script_and_others_do_not() {
    let root = scratch("ledger-script");
    let dashboard = dashboard_with_actions_at(&root);
    for (path, status, scripted) in [
        ("/", "HTTP/1.1 200", true),
        ("/projects", "HTTP/1.1 200", true),
    ] {
        let response = dashboard.get(path);
        assert!(response.starts_with(status), "{path}: {response}");
        assert_eq!(
            response.contains("<script type=\"module\">"),
            scripted,
            "{path}: {response}"
        );
        if !scripted {
            assert!(!response.contains("<script"), "{path}: {response}");
        }
    }
    let refused =
        dashboard.request("POST /projects HTTP/1.1\r\nHost: x\r\nContent-Length: 0\r\n\r\n");
    assert!(refused.starts_with("HTTP/1.1 405"), "{refused}");
    assert!(!refused.contains("<script"), "{refused}");
}

#[test]
fn the_drill_in_carries_the_ledgers_refresh_script() {
    let (root, _, _, _) = root_with_logs();
    let dashboard = Dashboard::start(&root, &["--listen", "127.0.0.1:0"]);
    let response = dashboard.get(&format!("/child/{}", child_id_of(1)));
    assert!(response.contains("<script type=\"module\">"), "{response}");
    assert!(response.contains("<pre data-log=\""), "{response}");
}

#[test]
fn the_ledger_script_ticks_the_times_the_server_stamps() {
    let root = scratch("ledger-ticks");
    let dashboard = Dashboard::start(&root, &["--listen", "127.0.0.1:0"]);
    let ledger = dashboard.get("/");
    for key in ["dataset.since", "dataset.ago", "[data-since]", "[data-ago]"] {
        assert!(ledger.contains(key), "Ledger script lacks {key}: {ledger}");
    }
}

#[test]
fn the_ledger_script_swaps_only_the_parts_the_page_renders() {
    let page = root_page_of_status(&idle_status());
    let root = scratch("ledger-parts");
    let dashboard = Dashboard::start(&root, &["--listen", "127.0.0.1:0"]);
    let script = dashboard.get("/");
    for label in [
        "Headline",
        "Slots",
        "Projects",
        "Last 24 hours",
        "Running",
        "History",
    ] {
        assert!(has_section(&page, label), "{label} missing: {page}");
        let part = format!("[data-part=\"{}\"]", label.to_lowercase().replace(' ', "-"));
        assert!(script.contains(&part), "script lacks {part}: {script}");
    }
    assert!(page.contains("<p data-part=\"status-age\""), "{page}");
    assert!(script.contains("[data-part=\"status-age\"]"), "{script}");
}

#[test]
fn the_ledger_script_finds_its_parts_by_hook_not_by_accessible_name() {
    let page = root_page_of_status(&idle_status());
    let root = scratch("ledger-hooks");
    let dashboard = Dashboard::start(&root, &["--listen", "127.0.0.1:0"]);
    let response = dashboard.get("/");
    let script = response
        .split_once("<script type=\"module\">")
        .and_then(|(_, rest)| rest.split_once("</script>"))
        .map_or("", |(script, _)| script);
    assert!(!script.is_empty(), "{response}");
    // Disclosures are keyed by `data-part` or their parent's text; nothing in the script reads a label.
    assert!(!script.contains("[aria-label"), "{script}");
    for part in [
        "status-age",
        "headline",
        "slots",
        "projects",
        "last-24-hours",
        "running",
        "history",
        "child",
        "open-child",
    ] {
        assert!(
            script.contains(&format!("[data-part=\"{part}\"]")),
            "script lacks {part}: {script}"
        );
    }
    for part in [
        "status-age",
        "headline",
        "slots",
        "projects",
        "running",
        "history",
        "last-24-hours",
        "look",
    ] {
        assert!(
            page.contains(&format!(" data-part=\"{part}\"")),
            "page lacks {part}: {page}"
        );
    }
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
    let ledger = dashboard.get("/");
    assert!(
        section_text(&ledger, "Projects").contains("demo"),
        "the Ledger path is not exercised: {ledger}"
    );
    for path in [
        "/",
        "/projects",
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

const NOT_BUILT_FOR: &str = "marker this Dashboard was not built for";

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
    for (second, tail) in [
        r#""event":"child-started","kind":"work","childLog":"/l/child-11.log""#,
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

/// The private API's resources, each as its fixture file and its path.
const API_RESOURCES: &[(&str, &str)] = &[
    ("events.json", "/api/v0/events?routine=1"),
    ("live.json", "/api/v0/live"),
    ("projects.json", "/api/v0/projects"),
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
        for list in ["events", "projects"] {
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
        assert!(paths.contains_key(path), "{path} is not in the document");
    }
    assert!(paths.contains_key("/api/v0/openapi.json"), "{paths:?}");
    for (path, schema) in [
        ("/api/v0/live", "Live"),
        ("/api/v0/events", "Events"),
        ("/api/v0/projects", "Projects"),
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
    for path in ["/api/v0/live", "/api/v0/events", "/api/v0/projects"] {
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
        serde_json::json!(["events", "projects"])
    );
    assert_eq!(versions["properties"]["events"]["type"], "string");
    assert_eq!(versions["properties"]["projects"]["type"], "string");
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

/// Serves `status` as the State root's status file and returns the page at `path`.
fn page_for(status: &std::path::Path, path: &str) -> String {
    let root = scratch("status");
    fs::copy(status, root.join("status.json")).unwrap();
    let dashboard = dashboard_serving(&root, path);
    let response = dashboard.get(path);
    assert!(response.starts_with("HTTP/1.1 200"), "{response}");
    body_of(&response).to_string()
}

fn root_page_for(status: &std::path::Path) -> String {
    page_for(status, "/")
}

/// The opening tag of the named `<section>`, with its `data-part` hook (the label in kebab-case).
/// The top-level Ledger sections are named by their heading; `Open Child` and `Child` carry the label.
fn section_open(label: &str) -> String {
    let part = label.to_lowercase().replace(' ', "-");
    if matches!(label, "Open Child" | "Child") {
        format!("<section aria-label=\"{label}\" data-part=\"{part}\">")
    } else {
        format!("<section aria-labelledby=\"{part}-heading\" data-part=\"{part}\">")
    }
}

fn has_section(page: &str, label: &str) -> bool {
    page.contains(&section_open(label))
}

/// The inner HTML of the named `<section>` after its title heading, which is not content.
fn section_html<'a>(page: &'a str, label: &str) -> &'a str {
    let inner = section_with_heading(page, label);
    match inner.trim_start().strip_prefix("<h2 ") {
        Some(heading) => heading.split_once("</h2>").unwrap().1,
        None => inner,
    }
}

/// The inner HTML of the named `<section>`, its title heading included.
fn section_with_heading<'a>(page: &'a str, label: &str) -> &'a str {
    let open = section_open(label);
    let start = page
        .find(&open)
        .unwrap_or_else(|| panic!("no {label} section in {page}"))
        + open.len();
    let end = start + page[start..].find("</section>").unwrap();
    &page[start..end]
}

/// The visible text of the named `<section>`.
fn section_text(page: &str, label: &str) -> String {
    visible_text(section_html(page, label))
}

/// The visible text of each `<li>` in the named section, in order.
fn pill_texts(page: &str, label: &str) -> Vec<String> {
    section_html(page, label)
        .split("<li")
        .skip(1)
        .map(|item| visible_text(&format!("<li{}", item.split("</li>").next().unwrap())))
        .collect()
}

/// Tags stripped, the five escapes decoded, whitespace collapsed.
fn visible_text(html: &str) -> String {
    // The script is code, not text, and its `<` comparisons would pass for tags.
    let (head, rest) = html.split_once("<script").unwrap_or((html, ""));
    let html = match rest.split_once("</script>") {
        Some((_, tail)) => format!("{head}{tail}"),
        None => head.to_string(),
    };
    let mut text = String::new();
    let mut in_tag = false;
    for c in html.chars() {
        match c {
            '<' => in_tag = true,
            '>' if in_tag => in_tag = false,
            _ if !in_tag => text.push(c),
            _ => {}
        }
    }
    let text = text
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&amp;", "&");
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Zero to twelve as words, anything larger as digits.
fn number_in_words(n: u64) -> String {
    const WORDS: [&str; 13] = [
        "zero", "one", "two", "three", "four", "five", "six", "seven", "eight", "nine", "ten",
        "eleven", "twelve",
    ];
    usize::try_from(n)
        .ok()
        .and_then(|index| WORDS.get(index))
        .map_or_else(|| n.to_string(), |word| (*word).to_string())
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

/// `child` with a start the Dashboard cannot read, so its card carries no age.
fn unstarted(child: ChildStatus) -> ChildStatus {
    ChildStatus {
        started: String::new(),
        ..child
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

/// A Dashboard serving `status` as the real writer wrote it at `at`.
fn dashboard_of_status_at(at: SystemTime, status: &Status) -> Dashboard {
    let root = scratch("status");
    status::write(&root, at, status).unwrap();
    Dashboard::start(&root, &["--listen", "127.0.0.1:0"])
}

/// A Dashboard over `root` with actions on: the setting under which `/projects` is still today's
/// page, which the app's page replaces with them off.
fn dashboard_with_actions_at(root: &PathBuf) -> Dashboard {
    let description = description_with_actions("actions-on", "127.0.0.1:0", true, false);
    Dashboard::start(root, &["--description", description.to_str().unwrap()])
}

/// As `Dashboard::start` for `path`: with actions on when `path` is `/projects`, whose page they
/// keep as it was.
fn dashboard_serving(root: &PathBuf, path: &str) -> Dashboard {
    if path.starts_with("/projects") {
        dashboard_with_actions_at(root)
    } else {
        Dashboard::start(root, &["--listen", "127.0.0.1:0"])
    }
}

fn page_of(dashboard: &Dashboard, path: &str) -> String {
    let response = dashboard.get(path);
    assert!(response.starts_with("HTTP/1.1 200"), "{response}");
    body_of(&response).to_string()
}

/// The page at `path` for `status` as the real writer wrote it at `at`.
fn page_of_status_at(at: SystemTime, status: &Status, path: &str) -> String {
    let root = scratch("status");
    status::write(&root, at, status).unwrap();
    page_of(&dashboard_serving(&root, path), path)
}

fn page_of_status(status: &Status, path: &str) -> String {
    page_of_status_at(fixed_status_time(), status, path)
}

/// The root page for `status` as the real writer wrote it at `at`.
fn root_page_of_status_at(at: SystemTime, status: &Status) -> String {
    page_of_status_at(at, status, "/")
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

fn demand_reading(count: Option<u64>) -> DemandReading {
    DemandReading {
        count,
        asked: "2026-01-02T03:04:00Z".to_string(),
        failed: false,
    }
}

/// A Status of one idle Slot and `projects`.
fn status_of_projects(projects: Vec<ProjectStatus>) -> Status {
    Status {
        projects,
        ..status_with(1, idle_slots(1))
    }
}

fn root_page_of_status(status: &Status) -> String {
    root_page_of_status_at(fixed_status_time(), status)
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

/// The visible text of the `<p>` carrying `data-part="status-age"` (not the script's selector for it).
fn status_age(page: &str) -> String {
    let label = "<p data-part=\"status-age\"";
    let at = page
        .find(label)
        .unwrap_or_else(|| panic!("no status age in {page}"))
        + label.len();
    let start = at + page[at..].find('>').unwrap() + 1;
    visible_text(&page[start..start + page[start..].find("</p>").unwrap()])
}

#[test]
fn the_header_says_how_long_ago_the_status_was_written() {
    let page = root_page_of_status_at(seconds_ago(2 * 3_600 + 60), &status_with(1, idle_slots(1)));
    assert_eq!(status_age(&page), "Status written 2 hours ago");
    assert!(page.contains("<header>"), "{page}");
    assert!(page.contains("<a href=\"/projects\">"), "{page}");
}

/// The page at `path` served from a State root with no status file, and its header nav.
fn nav_at(path: &str) -> String {
    let dashboard = dashboard_serving(&scratch("nav"), path);
    let response = dashboard.get(path);
    assert!(response.starts_with("HTTP/1.1 200"), "{response}");
    let body = body_of(&response);
    let start = body.find("<nav>").unwrap();
    let end = body.find("</nav>").unwrap();
    body[start..end].to_string()
}

#[test]
fn the_nav_carries_look_theme_and_tz_and_nothing_else() {
    let nav = nav_at("/?look=nord&theme=dark&tz=60&project=x&failed=1&open=y&tab=z");
    for href in [
        "href=\"/?look=nord&amp;theme=dark&amp;tz=60\"",
        "href=\"/projects?look=nord&amp;theme=dark&amp;tz=60\"",
        "href=\"/events?look=nord&amp;theme=dark&amp;tz=60\"",
    ] {
        assert!(nav.contains(href), "{href} in {nav}");
    }
    for name in ["project", "failed", "open", "tab"] {
        assert!(!nav.contains(&format!("{name}=")), "{name} in {nav}");
    }
}

#[test]
fn the_nav_carries_the_paused_live_updates_setting() {
    let nav = nav_at("/?live=off&project=x&tz=60");
    for href in [
        "href=\"/?live=off&amp;tz=60\"",
        "href=\"/projects?live=off&amp;tz=60\"",
        "href=\"/events?live=off&amp;tz=60\"",
    ] {
        assert!(nav.contains(href), "{href} in {nav}");
    }
}

#[test]
fn the_nav_keeps_a_tz_of_zero() {
    let nav = nav_at("/?tz=0");
    assert!(nav.contains("href=\"/projects?tz=0\""), "{nav}");
}

#[test]
fn the_nav_marks_the_current_page() {
    for (path, current) in [
        ("/", "<a href=\"/\" aria-current=\"page\">Katabatic</a>"),
        (
            "/projects",
            "<a href=\"/projects\" aria-current=\"page\">Projects</a>",
        ),
    ] {
        let nav = nav_at(path);
        assert!(nav.contains(current), "{path}: {nav}");
        assert_eq!(nav.matches("aria-current").count(), 1, "{path}: {nav}");
    }
}

#[test]
fn the_header_age_carries_the_instant_it_is_measured_from() {
    let page = root_page_of_status(&status_with(1, idle_slots(1)));
    assert!(
        page.contains("<p data-part=\"status-age\" data-ago=\"1767323045\">Status written "),
        "{page}"
    );
}

#[test]
fn a_status_written_in_the_future_reads_as_fresh() {
    let page = root_page_of_status_at(
        SystemTime::now() + Duration::from_secs(3_600),
        &status_with(1, idle_slots(1)),
    );
    assert_eq!(status_age(&page), "Status written just now");
}

#[test]
fn the_age_is_counted_in_minutes_days_and_singulars() {
    for (ago, said) in [
        (300, "5 minutes ago"),
        (3_700, "1 hour ago"),
        (3 * 86_400 + 5, "3 days ago"),
    ] {
        let page = root_page_of_status_at(seconds_ago(ago), &status_with(1, idle_slots(1)));
        assert_eq!(status_age(&page), format!("Status written {said}"));
    }
}

#[test]
fn the_headline_counts_the_busy_slots_in_words() {
    let status = status_with(
        6,
        vec![
            busy_slot(0, "demo", 1),
            idle_slot(1),
            busy_slot(2, "demo", 2),
            busy_slot(3, "demo", 3),
            idle_slot(4),
            idle_slot(5),
        ],
    );
    let page = root_page_of_status(&status);
    assert_eq!(
        section_text(&page, "Headline"),
        "Three of six slots in use."
    );
}

#[test]
fn the_headline_says_all_when_no_slot_is_busy() {
    let page = root_page_of_status(&status_with(6, idle_slots(6)));
    assert_eq!(section_text(&page, "Headline"), "All six slots are free.");
}

#[test]
fn a_pool_above_twelve_is_counted_in_digits() {
    let mut slots: Vec<_> = (0..13).map(|slot| busy_slot(slot, "demo", 1)).collect();
    slots.push(idle_slot(13));
    let page = root_page_of_status(&status_with(14, slots));
    assert_eq!(section_text(&page, "Headline"), "13 of 14 slots in use.");
    let page = root_page_of_status(&status_with(13, idle_slots(13)));
    assert_eq!(section_text(&page, "Headline"), "All 13 slots are free.");
}

#[test]
fn a_pool_of_one_uses_the_same_sentences() {
    let busy = status_with(1, vec![busy_slot(0, "demo", 1)]);
    assert_eq!(
        section_text(&root_page_of_status(&busy), "Headline"),
        "One of one slots in use."
    );
    let free = status_with(1, idle_slots(1));
    assert_eq!(
        section_text(&root_page_of_status(&free), "Headline"),
        "All one slots are free."
    );
}

#[test]
fn each_slot_gets_a_card_naming_its_project_issue_and_kind() {
    let status = Status {
        children: vec![
            child_status(1, "demo", 0, "work", Some("42")),
            child_status(2, "other", 2, "research", None),
        ],
        ..status_with(
            3,
            vec![
                busy_slot(0, "demo", 1),
                idle_slot(1),
                busy_slot(2, "other", 2),
            ],
        )
    };
    let page = root_page_of_status(&status);
    assert_eq!(
        pill_texts(&page, "Slots"),
        ["demo #42 · work", "free", "other claiming · research"]
    );
}

#[test]
fn an_occupied_slot_has_its_project_in_bold_and_its_work_on_a_second_line() {
    let status = Status {
        children: vec![child_status(1, "demo", 0, "work", Some("42"))],
        ..status_with(2, vec![busy_slot(0, "demo", 1), idle_slot(1)])
    };
    let page = root_page_of_status(&status);
    let slots = section_html(&page, "Slots");
    assert!(
        slots.contains("<b>demo</b> <span>#42 · work</span>"),
        "{slots}"
    );
    assert!(slots.contains("<li data-key=\"1\">free</li>"), "{slots}");
}

#[test]
fn a_busy_card_shows_its_whole_project_name_and_work_line() {
    let project = "a-very-long-project-name-that-would-not-fit-a-card";
    let status = Status {
        children: vec![child_status(
            1,
            project,
            0,
            "research-and-review",
            Some("42"),
        )],
        ..status_with(1, vec![busy_slot(0, project, 1)])
    };
    let page = root_page_of_status(&status);
    assert_eq!(
        pill_texts(&page, "Slots"),
        [format!("{project} #42 · research-and-review")]
    );
}

#[test]
fn the_slot_strip_carries_the_width_of_its_widest_card_in_ch() {
    // Bold name "twenty-char-project!" = 20.6ch * 1.15 = 23.69, so 24ch. Work lines:
    // "#42 · research" = 15.4ch, "#7 · work" = 10.9ch; "demo" = 5.9ch.
    let status = Status {
        children: vec![
            child_status(1, "twenty-char-project!", 0, "research", Some("42")),
            child_status(2, "demo", 2, "work", Some("7")),
        ],
        ..status_with(
            3,
            vec![
                busy_slot(0, "twenty-char-project!", 1),
                idle_slot(1),
                busy_slot(2, "demo", 2),
            ],
        )
    };
    let page = root_page_of_status(&status);
    assert!(
        page.contains(
            "<section aria-labelledby=\"slots-heading\" data-part=\"slots\"><h2 id=\"slots-heading\" class=\"visually-hidden\">Slots</h2><ul style=\"--slot-width: 24ch\">"
        ),
        "{}",
        section_html(&page, "Slots")
    );
}

/// One busy Slot for `project`, working issue `issue`.
fn page_of_one_working_child(project: &str, kind: &str, issue: &str) -> String {
    root_page_of_status(&Status {
        children: vec![child_status(1, project, 0, kind, Some(issue))],
        ..status_with(1, vec![busy_slot(0, project, 1)])
    })
}

#[test]
fn a_name_of_wide_glyphs_sets_the_slot_width_from_their_widths() {
    // 20 glyphs of M/W at 1.8ch = 36ch; the bold name's 1.15 allowance makes 41.4, so 42ch.
    // The work line "#1 · work" is far narrower.
    let page = page_of_one_working_child("MMMMWWWWMMMMWWWWMMMM", "work", "1");
    assert!(page.contains("<ul style=\"--slot-width: 42ch\">"), "{page}");
}

#[test]
fn a_name_of_symbols_sets_the_slot_width_from_their_wide_glyphs() {
    // 10 symbols at 1.4ch = 14ch; the bold name's 1.15 allowance makes 16.1, so 17ch.
    let page = page_of_one_working_child("++++++++++", "work", "1");
    assert!(page.contains("<ul style=\"--slot-width: 17ch\">"), "{page}");
}

#[test]
fn a_cjk_name_sets_the_slot_width_at_a_full_em_per_character() {
    // 9 characters at 2.0ch = 18ch; * 1.15 = 20.7, so 21ch. The work line "#1 · work" is 10.9ch.
    let page = page_of_one_working_child("日本語プロジェクト", "work", "1");
    assert!(page.contains("<ul style=\"--slot-width: 21ch\">"), "{page}");
}

#[test]
fn a_work_line_wider_than_every_bold_name_sets_the_slot_width() {
    // "#42 · research-and-review" = 27.6ch against "demo" = 5.9ch; the free card is 3.8ch.
    let status = Status {
        children: vec![child_status(
            1,
            "demo",
            0,
            "research-and-review",
            Some("42"),
        )],
        ..status_with(2, vec![busy_slot(0, "demo", 1), idle_slot(1)])
    };
    let page = root_page_of_status(&status);
    assert!(page.contains("<ul style=\"--slot-width: 28ch\">"), "{page}");
}

#[test]
fn an_all_free_pool_still_sets_the_slot_width_to_the_free_card() {
    let page = root_page_of_status(&status_with(2, idle_slots(2)));
    assert!(page.contains("<ul style=\"--slot-width: 4ch\">"), "{page}");
}

#[test]
fn the_slot_strip_and_project_line_show_no_section_title() {
    let page = root_page_of_status(&status_with(1, idle_slots(1)));
    for part in ["headline", "slots", "projects"] {
        assert!(
            page.contains(&format!(
                "<h2 id=\"{part}-heading\" class=\"visually-hidden\">"
            )),
            "{part}: {page}"
        );
    }
    for part in ["running", "history", "last-24-hours"] {
        assert!(
            page.contains(&format!("<h2 id=\"{part}-heading\">")),
            "{part}: {page}"
        );
    }
}

#[test]
fn running_children_are_styled_as_cards_with_a_themed_shadow() {
    let page = root_page_of_status(&status_with(1, idle_slots(1)));
    let style = &page[page.find("<style>").unwrap()..page.find("</style>").unwrap()];
    let running = style
        .lines()
        .filter(|line| line.contains("data-part=\"running\"] > ul > li"))
        .collect::<Vec<_>>()
        .join("\n");
    assert!(running.contains("border-radius: 10px"), "{running}");
    assert!(
        running.contains("box-shadow: 0 1px 8px var(--shadow)"),
        "{running}"
    );
    assert!(
        running.contains("> ul > li:has(> a:hover) { box-shadow: 0 1px 8px var(--shadow)"),
        "{running}"
    );
    assert!(
        running.contains("> ul > li:has(> .card:hover) { box-shadow: 0 1px 8px var(--shadow)"),
        "{running}"
    );
    let themes = style.matches("--surface:").count();
    assert!(themes > 0, "{style}");
    assert_eq!(style.matches("--shadow:").count(), themes, "{style}");
}

#[test]
fn a_peek_is_pinned_to_its_newest_line_when_lines_wrap() {
    let page = root_page_of_status(&status_with(1, idle_slots(1)));
    let style = &page[page.find("<style>").unwrap()..page.find("</style>").unwrap()];
    let start = style.find("data-part=\"running\"] pre.peek {").unwrap();
    let rule = &style[start..start + style[start..].find('}').unwrap()];
    assert!(rule.contains("display: flex"), "{rule}");
    assert!(rule.contains("flex-direction: column"), "{rule}");
    assert!(rule.contains("justify-content: flex-end"), "{rule}");
}

fn root_style_rule(selector: &str) -> String {
    let page = root_page_of_status(&status_with(1, idle_slots(1)));
    let style = &page[page.find("<style>").unwrap()..page.find("</style>").unwrap()];
    let start = style
        .find(selector)
        .unwrap_or_else(|| panic!("no rule for {selector}"));
    style[start..start + style[start..].find('}').unwrap()].to_string()
}

#[test]
fn running_cards_are_laid_out_so_their_width_does_not_follow_their_content() {
    let list = root_style_rule("section[data-part=\"running\"] > ul {");
    assert!(list.contains("display: grid"), "{list}");
    assert!(
        list.contains("grid-template-columns: minmax(0, 1fr)"),
        "{list}"
    );
}

#[test]
fn the_open_child_in_history_drops_the_general_section_margin_as_running_does() {
    let rule = root_style_rule("section[data-part=\"running\"] section[data-part=\"open-child\"],");
    assert!(
        rule.contains("section[data-part=\"history\"] section[data-part=\"open-child\"] {"),
        "{rule}"
    );
    assert!(rule.contains("margin: 0;"), "{rule}");
    assert!(rule.contains("padding: 0 1rem 0.75rem;"), "{rule}");
}

#[test]
fn a_closed_history_row_and_an_open_one_share_one_side_padding() {
    let closed_item = root_style_rule("section[data-part=\"history\"] > ul > li {");
    let open_item = root_style_rule("section[data-part=\"history\"] > ul > li.open {");
    let row = root_style_rule("section[data-part=\"history\"] li > div {");
    assert!(!closed_item.contains("padding"), "{closed_item}");
    assert!(open_item.contains("padding: 0;"), "{open_item}");
    assert!(row.contains("padding: 0.5rem 1rem;"), "{row}");
}

#[test]
fn only_the_ledger_marks_its_body_so_only_its_links_lose_their_underline() {
    let page = root_page_of_status(&status_with(1, idle_slots(1)));
    assert!(page.contains("<body data-page=\"ledger\">"), "{page}");
    let style = &page[page.find("<style>").unwrap()..page.find("</style>").unwrap()];
    assert!(
        style.contains("body[data-page=\"ledger\"] a { text-decoration: none; }"),
        "{style}"
    );
    let root = scratch("ledger-body-marker");
    let dashboard = dashboard_with_actions_at(&root);
    let explanation = dashboard.get("/");
    assert!(
        body_of(&explanation).contains("<body data-page=\"ledger\">"),
        "{explanation}"
    );
    let projects = dashboard.get("/projects");
    assert!(!projects.contains("<body data-page"), "{projects}");
}

#[test]
fn a_leftover_holds_its_slot_and_shows_its_issue_even_when_a_live_child_shares_its_id() {
    let status = Status {
        children: vec![child_status(3, "demo", 0, "work", Some("99"))],
        leftovers: vec![
            leftover_status(3, "demo", 1, Some("17")),
            leftover_status(4, "demo", 2, None),
        ],
        ..status_with(
            3,
            vec![
                busy_slot(0, "demo", 3),
                busy_slot(1, "demo", 3),
                busy_slot(2, "demo", 4),
            ],
        )
    };
    let page = root_page_of_status(&status);
    assert_eq!(
        pill_texts(&page, "Slots"),
        ["demo #99 · work", "demo #17", "demo claiming"]
    );
}

#[test]
fn the_ledger_escapes_what_the_status_file_says() {
    let status = Status {
        children: vec![child_status(1, "<b>demo&", 0, "<i>work", Some("<script>"))],
        ..status_with(1, vec![busy_slot(0, "<b>demo&", 1)])
    };
    let page = root_page_of_status(&status);
    assert_eq!(pill_texts(&page, "Slots"), ["<b>demo& #<script> · <i>work"]);
    for raw in ["<b>demo", "<script>", "<i>work"] {
        assert!(!page.contains(raw), "{raw}: {page}");
    }
}

#[test]
fn settings_read_as_sentences_each_with_the_flake_text_that_sets_them() {
    let status = Status {
        projects: vec![
            ProjectStatus {
                weight: Some(3),
                cap: Some(2),
                awake_window: Some(vec![
                    AwakeSpan {
                        start: "09:00".to_string(),
                        end: "17:30".to_string(),
                        days: Some(vec![
                            "mon".to_string(),
                            "tue".to_string(),
                            "fri".to_string(),
                        ]),
                    },
                    AwakeSpan {
                        start: "22:00".to_string(),
                        end: "06:00".to_string(),
                        days: None,
                    },
                ]),
                ..project_status("demo")
            },
            ProjectStatus {
                enabled: false,
                ..project_status("quiet")
            },
        ],
        ..status_with(4, idle_slots(4))
    };
    let page = page_of_status(&status, "/projects");
    let text = visible_text(&page);
    for expected in [
        "The Pool is 4 Slots, shared by every Project. It is set in your Configuration flake, so change it there and Apply.",
        "pool.size = 4;",
        "demo is enabled. It may run up to 2 Children at once. It has Weight 3 when Projects compete for Slots. It is awake only on Mon, Tue and Fri from 09:00 to 17:30, and every day from 22:00 to 06:00 the next day, inside the host's Awake window. These are set in your Configuration flake, so change them there and Apply.",
        "projects.demo = { enabled = true; weight = 3; cap = 2; awakeWindow = [ { start = \"09:00\"; end = \"17:30\"; days = [ \"mon\" \"tue\" \"fri\" ]; } { start = \"22:00\"; end = \"06:00\"; } ]; };",
        "quiet is turned off: Katabatic does not evaluate, build or check it. It is set in your Configuration flake, so change it there and Apply.",
        "projects.quiet.enabled = false;",
    ] {
        assert!(text.contains(expected), "{expected}\n{text}");
    }
    assert!(page.contains("\n  weight = 3;\n  cap = 2;\n"), "{page}");
}

/// The root page for a Status of these Projects and one idle Slot.
fn root_page_of_projects(projects: Vec<ProjectStatus>) -> String {
    page_of_status(&status_of_projects(projects), "/")
}

fn demanding(kind: &str, count: Option<u64>) -> BTreeMap<String, DemandReading> {
    BTreeMap::from([(kind.to_string(), demand_reading(count))])
}

#[test]
fn a_quiet_project_says_running_has_demand_or_idle() {
    let page = root_page_of_projects(vec![
        ProjectStatus {
            running: 3,
            demand: demanding("work", Some(2)),
            ..project_status("busy")
        },
        ProjectStatus {
            demand: BTreeMap::from([
                ("work".to_string(), demand_reading(Some(0))),
                ("research".to_string(), demand_reading(Some(4))),
            ]),
            ..project_status("asked")
        },
        ProjectStatus {
            demand: demanding("work", None),
            ..project_status("unasked")
        },
        project_status("quiet"),
    ]);
    assert_eq!(
        pill_texts(&page, "Projects"),
        [
            "busy running 3",
            "asked has Demand",
            "unasked idle",
            "quiet idle"
        ]
    );
}

/// Each Project also meets every condition below its own word, so the order is proven.
#[test]
fn a_project_says_the_first_word_that_holds() {
    // The held cause is incidental: any one makes the Project Held.
    let project = |name: &str, from: usize| {
        let mut project = project_status(name);
        if from == 0 {
            project.held = vec![HeldCause::Box];
        }
        if from <= 1 {
            project.backing_off = Some(BackingOffStatus {
                failures: 2,
                next_trial: None,
            });
        }
        if from <= 2 {
            project.probe_failed = true;
        }
        if from <= 3 {
            project.running = 3;
        }
        if from <= 4 {
            project.demand = demanding("work", Some(5));
        }
        project
    };
    let disabled = ProjectStatus {
        enabled: false,
        asleep: true,
        ..project("a", 0)
    };
    let asleep = ProjectStatus {
        asleep: true,
        ..project("b", 0)
    };
    let page = root_page_of_projects(vec![
        disabled,
        asleep,
        project("c", 0),
        project("d", 1),
        project("e", 2),
        project("f", 3),
        project("g", 4),
        project("h", 5),
    ]);
    assert_eq!(
        pill_texts(&page, "Projects"),
        [
            "a disabled",
            "b asleep",
            "c Held",
            "d Backing off",
            "e probe failing",
            "f running 3",
            "g has Demand",
            "h idle"
        ]
    );
}

/// The first colour hook in each `<li>` of the named section, as the opaque attribute value.
/// The one exception to asserting on visible text: a colour has no text to read.
fn colours_of(page: &str, label: &str) -> Vec<Option<String>> {
    section_html(page, label)
        .split("<li")
        .skip(1)
        .map(|item| {
            let item = item.split("</li>").next().unwrap();
            let value = item.split_once("data-colour=\"")?.1;
            Some(value.split('"').next().unwrap().to_string())
        })
        .collect()
}

#[test]
fn a_projects_colour_stays_the_same_when_another_project_is_added() {
    let render = |names: &[&str]| {
        let status = Status {
            children: vec![child_status(1, "demo", 0, "work", None)],
            projects: names.iter().map(|n| project_status(n)).collect(),
            ..status_with(2, vec![busy_slot(0, "demo", 1), idle_slot(1)])
        };
        root_page_of_status(&status)
    };
    let colour_of_demo = |page: &str, label: &str, at: usize| {
        colours_of(page, label)[at]
            .clone()
            .unwrap_or_else(|| panic!("no colour on the {label} entry: {page}"))
    };
    let before = render(&["demo", "other"]);
    let after = render(&["extra", "demo", "other", "more", "again"]);

    let line = colour_of_demo(&before, "Projects", 0);
    assert_eq!(colour_of_demo(&after, "Projects", 1), line);
    assert_eq!(colour_of_demo(&before, "Slots", 0), line);
    assert_eq!(colour_of_demo(&after, "Slots", 0), line);
    assert_eq!(colours_of(&before, "Slots")[1], None);

    let all = colours_of(&after, "Projects");
    assert!(
        all.iter().any(|colour| colour.as_deref() != Some(&line)),
        "{all:?}"
    );
}

#[test]
fn the_project_line_escapes_project_names() {
    let page = root_page_of_projects(vec![project_status("<b>demo&")]);
    assert_eq!(pill_texts(&page, "Projects"), ["<b>demo& idle"]);
    assert!(!page.contains("<b>demo"), "{page}");
    let line = section_html(&page, "Projects");
    assert!(!line.contains("<a "), "{line}");
    assert!(line.contains("&lt;b&gt;demo&amp;"), "{line}");
}

#[test]
fn a_plain_project_links_to_its_card_keeping_only_the_settings() {
    let page = page_of_status(
        &status_of_projects(vec![project_status("demo")]),
        "/?look=nord&theme=dark&tz=60&open=x&tab=y&project=z&failed=1",
    );
    let line = section_html(&page, "Projects");
    assert!(
        line.contains("<a href=\"/projects?look=nord&amp;theme=dark&amp;tz=60#demo\">demo</a>"),
        "{line}"
    );
}

fn assert_renders_headline_and_slots(status: &std::path::Path) {
    let page = root_page_for(status);
    let document: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(status).unwrap()).unwrap();
    let slots = document["pool"]["slots"].as_array().unwrap();
    let size = document["pool"]["size"].as_u64().unwrap();
    let size_word = number_in_words(size);
    let busy = slots.iter().filter(|slot| slot["state"] == "busy").count();
    let headline = section_text(&page, "Headline");
    if busy == 0 {
        assert_eq!(
            headline,
            format!("All {size_word} slots are free."),
            "{status:?}"
        );
    } else {
        assert!(
            headline.ends_with(&format!(" of {size_word} slots in use.")),
            "{status:?}: {headline}"
        );
    }
    let cards = pill_texts(&page, "Slots");
    assert_eq!(cards.len(), slots.len(), "{status:?}: {cards:?}");
    for (slot, card) in slots.iter().zip(&cards) {
        let held_by = |list: &str| {
            document[list]
                .as_array()
                .into_iter()
                .flatten()
                .find(|child| child["slot"] == slot["slot"])
                .cloned()
        };
        if slot["state"] != "busy" {
            assert_eq!(card, "free", "{status:?}");
            continue;
        }
        let project = slot["project"].as_str().unwrap();
        assert!(card.starts_with(project), "{status:?}: {card}");
        match held_by("children").or_else(|| held_by("leftovers")) {
            Some(child) => match child["issue"].as_str() {
                Some(issue) => assert!(card.contains(&format!("#{issue}")), "{status:?}: {card}"),
                None => match child["kind"].as_str() {
                    Some(kind) => {
                        assert!(
                            card.ends_with(&format!("claiming · {kind}")),
                            "{status:?}: {card}"
                        )
                    }
                    None => assert!(card.ends_with("claiming"), "{status:?}: {card}"),
                },
            },
            None => assert!(card.ends_with("claiming"), "{status:?}: {card}"),
        }
    }
    assert!(!page.contains(NOT_BUILT_FOR), "{status:?}: {page}");
}

#[test]
fn every_committed_status_fixture_renders_a_headline_and_one_pill_per_slot() {
    let dir = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/status");
    let mut seen = 0;
    for entry in fs::read_dir(dir).unwrap() {
        assert_renders_headline_and_slots(&entry.unwrap().path());
        seen += 1;
    }
    assert!(seen > 0);
}

#[test]
fn the_fixture_leftover_shows_its_issue_in_its_slot() {
    let fixture = std::path::Path::new(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/fixtures/status/status.json"
    ));
    assert_eq!(
        pill_texts(&root_page_for(fixture), "Slots"),
        ["demo claiming · work", "demo #42 · work", "demo #17"]
    );
}

fn root_page_in(root: &PathBuf) -> String {
    let dashboard = Dashboard::start(root, &["--listen", "127.0.0.1:0"]);
    let response = dashboard.get("/");
    assert!(response.starts_with("HTTP/1.1 200"), "{response}");
    body_of(&response).to_string()
}

/// The root page says `sentence` in place of the Headline, Slots, Projects and Running, with no
/// age; Last 24 hours still shows.
fn assert_explained_instead_of_the_ledger(root: &PathBuf, sentence: &str) {
    let page = root_page_in(root);
    let page = page.as_str();
    let text = visible_text(page);
    assert!(text.contains(sentence), "{page}");
    for label in ["Headline", "Slots", "Projects", "Running"] {
        assert!(!has_section(page, label), "{label} in {page}");
    }
    assert!(has_section(page, "Last 24 hours"), "{page}");
    assert!(!text.contains("Status written"), "{page}");
    assert!(text.contains("Katabatic Projects Events"), "{page}");
}

#[test]
fn a_missing_status_file_is_said_so_with_a_200_and_no_ledger() {
    assert_explained_instead_of_the_ledger(
        &scratch("absent"),
        "No status file in this State root; Katabatic may not have run yet.",
    );
}

#[test]
fn every_committed_status_command_fixture_decodes_and_renders() {
    let dir = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/status-command");
    let mut seen = 0;
    for entry in fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        let document: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(document["schema"], 1, "{path:?}");
        let member = scratch("status-command").join("member.json");
        fs::write(&member, serde_json::to_string(&document["status"]).unwrap()).unwrap();
        assert_renders_headline_and_slots(&member);
        assert_renders_a_card_per_project(&member);
        seen += 1;
    }
    assert!(seen > 0);
}

const CARD: &str = "<article class=\"project\"";

fn assert_renders_a_card_per_project(status: &std::path::Path) {
    let page = page_for(status, "/projects");
    let document: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(status).unwrap()).unwrap();
    let projects = document["projects"].as_array().unwrap();
    let cards: Vec<&str> = page.split(CARD).skip(1).collect();
    assert_eq!(cards.len(), projects.len(), "{status:?}: {page}");
    for (card, project) in cards.iter().zip(projects) {
        let name = project["name"].as_str().unwrap();
        let heading = card.split_once("<h2>").map(|(_, rest)| rest);
        assert!(
            heading.is_some_and(|rest| rest.starts_with(&format!("{name} "))),
            "{status:?}: {name}: {card}"
        );
    }
    assert!(!page.contains(NOT_BUILT_FOR), "{status:?}: {page}");
}

#[test]
fn every_committed_status_fixture_renders_a_card_per_project() {
    let dir = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/status");
    let mut seen = 0;
    for entry in fs::read_dir(dir).unwrap() {
        assert_renders_a_card_per_project(&entry.unwrap().path());
        seen += 1;
    }
    assert!(seen > 0);
}

#[test]
fn project_cards_show_the_branches_the_committed_fixtures_do_not_reach() {
    let document = serde_json::json!({
        "schema": 1,
        "at": "2026-01-02T03:04:05Z",
        "katabatic": {"spindriftVersion": "1.4.2"},
        "pool": {"size": 1, "slots": []},
        "children": [],
        "leftovers": [],
        "projects": [
            {
                "name": "claimed",
                "held": [
                    {
                        "cause": "foreign-claim",
                        "issues": [
                            {"kind": "work", "issue": "7"},
                            {"kind": "research", "issue": "9"}
                        ],
                        "history": "relabelled twice",
                        "stampedAt": "2026-01-02T03:00:00Z"
                    },
                    {
                        "cause": "credentials",
                        "need": [["A_KEY", "B_KEY"], ["C_TOKEN"]],
                        "files": [
                            {"path": "/etc/a.env", "problem": "unparsable", "line": 12},
                            {"path": "/etc/b.env", "problem": "absent"},
                            {"path": "/etc/c.env", "problem": "command-timed-out", "line": 5}
                        ]
                    }
                ],
                "probeFailed": true,
                "probeIntervalSeconds": 30,
                "sweepFailing": false,
                "lastSweep": {"ended": "2026-01-02T03:03:30Z", "succeeded": false},
                "backingOff": {"failures": 1, "nextTrial": null},
                "running": 1,
                "olderBuildChildren": [{"child": 4, "slot": 0, "build": "/nix/store/x-1.0"}],
                "demand": {
                    "recover": {"count": null, "asked": "2026-01-02T03:04:00Z", "failed": false},
                    "work": {"count": 4, "asked": "2026-01-02T03:04:00Z", "failed": true}
                },
                "externalBlockers": [
                    {
                        "issue": "owner/repo#3",
                        "blocker": "owner/other#8",
                        "project": "other",
                        "state": "unreadable",
                        "error": "could not read <it>"
                    },
                    {"issue": "owner/repo#4", "blocker": "owner/other#9", "state": "open"}
                ],
                "heldOnRoute": 2,
                "pin": "abc123",
                "spindriftVersion": "9.9.9",
                "weight": 2,
                "cap": 3
            }
        ]
    });
    let root = scratch("project-branches");
    let status = root.join("input.json");
    fs::write(&status, document.to_string()).unwrap();
    assert_renders_a_card_per_project(&status);
    let page = page_for(&status, "/projects");
    assert_eq!(
        facts_of(&page, "claimed"),
        [
            "Held for a Foreign claim on work 7, research 9 (relabelled twice), stamped \
             <time datetime=\"2026-01-02T03:00:00Z\" title=\"2026-01-02 03:00:00 UTC\">Fri 2 Jan 03:00</time>.",
            "Held for credentials: needs A_KEY + B_KEY or C_TOKEN; /etc/a.env unparsable at \
             line 12; /etc/b.env absent; /etc/c.env command-timed-out at line 5.",
            "Backing off after 1 failure; a Trial Child is running",
            "probe failing, every 30s",
            "sweep ok; last ended <time datetime=\"2026-01-02T03:03:30Z\" title=\"2026-01-02 03:03:30 UTC\">Fri 2 Jan 03:03</time>, failed",
            "Demand recover: unknown, asked <time datetime=\"2026-01-02T03:04:00Z\" title=\"2026-01-02 03:04:00 UTC\">Fri 2 Jan 03:04</time>",
            "Demand work: failed, asked <time datetime=\"2026-01-02T03:04:00Z\" title=\"2026-01-02 03:04:00 UTC\">Fri 2 Jan 03:04</time>",
            "running 1 of Cap 3 \u{b7} Weight 2",
            "owner/repo#3 blocked by owner/other#8 (other), unreadable: could not read &lt;it&gt;",
            "owner/repo#4 blocked by owner/other#9, open",
            "2 held on route",
            "Child 4 runs an older build: /nix/store/x-1.0",
            "Pin <code title=\"abc123\">abc123</code> \u{b7} spindrift 9.9.9",
        ]
    );
}

/// The text of each `<li>` in the card of the Project called `name`.
fn facts_of(page: &str, name: &str) -> Vec<String> {
    let card = page
        .split(CARD)
        .skip(1)
        .find(|card| {
            card.split_once("<h2>")
                .is_some_and(|(_, rest)| rest.starts_with(&format!("{name} ")))
        })
        .unwrap_or_else(|| panic!("no card for {name}: {page}"));
    let card = card.split("</article>").next().unwrap();
    card.split("<li>")
        .skip(1)
        .map(|item| item.split("</li>").next().unwrap().to_string())
        .collect()
}

/// A Project's card without its action forms, which only an actions-on Dashboard offers, for the
/// facts a test says are not there.
fn without_actions(card: &str) -> String {
    match card.split_once("<div class=\"project-actions\">") {
        Some((before, rest)) => format!("{before}{}", rest.split_once("</div>").unwrap().1),
        None => card.to_string(),
    }
}

/// The `/projects` page for a Status of these Projects and one idle Slot.
fn cards_page_of(projects: Vec<ProjectStatus>) -> String {
    page_of_status(&status_of_projects(projects), "/projects")
}

/// A Project holding all three card times, all at `at`.
fn timed_project_status(at: &str) -> ProjectStatus {
    ProjectStatus {
        last_sweep: Some(LastSweep {
            ended: at.to_string(),
            succeeded: true,
            skipped_logs: Vec::new(),
        }),
        backing_off: Some(BackingOffStatus {
            failures: 2,
            next_trial: Some(at.to_string()),
        }),
        demand: BTreeMap::from([(
            "work".to_string(),
            DemandReading {
                asked: at.to_string(),
                ..demand_reading(Some(1))
            },
        )]),
        ..project_status("timed")
    }
}

/// A page of `/projects{query}` for one Project holding all three card times.
fn page_of_timed_project(query: &str, at: &str) -> String {
    page_of_status(
        &status_of_projects(vec![timed_project_status(at)]),
        &format!("/projects{query}"),
    )
}

fn timed(at: &str, title: &str, shown: &str) -> String {
    format!("<time datetime=\"{at}\" title=\"{title}\">{shown}</time>")
}

#[test]
fn card_times_are_clock_times_at_the_requests_offset_with_the_full_time_on_hover() {
    let then = ago(600);
    let at = rfc3339_utc(then);
    for (query, shift, zone) in [
        ("?tz=60", 3_600, ""),
        ("?tz=-90", -5_400, ""),
        ("", 0, " UTC"),
    ] {
        let local = rfc3339_utc(then.checked_add_signed(shift).unwrap());
        let time = timed(
            &at,
            &format!("{} {}{zone}", &local[..10], &local[11..19]),
            &local[11..16],
        );
        let page = page_of_timed_project(query, &at);
        assert_eq!(
            facts_of(&page, "timed"),
            [
                format!("Backing off after 2 failures; next Trial Child {time}"),
                format!("sweep ok; last ended {time}, succeeded"),
                format!("Demand work: 1, asked {time}"),
            ],
            "{query}: {page}"
        );
    }
}

#[test]
fn a_card_time_more_than_a_day_old_names_the_day_by_the_clock_at_the_offset() {
    let at = "2026-01-02T03:04:05Z";
    for (query, title, shown) in [
        ("", "2026-01-02 03:04:05 UTC", "Fri 2 Jan 03:04"),
        ("?tz=60", "2026-01-02 04:04:05", "Fri 2 Jan 04:04"),
        ("?tz=-240", "2026-01-01 23:04:05", "Thu 1 Jan 23:04"),
    ] {
        let page = page_of_timed_project(query, at);
        let time = timed(at, title, shown);
        assert!(
            facts_of(&page, "timed")
                .iter()
                .all(|fact| fact.contains(&time)),
            "{query}: {page}"
        );
    }
}

#[test]
fn a_next_trial_more_than_a_day_ahead_names_the_day_like_one_that_far_back() {
    let trial_text = |at: &str| {
        let page = page_of_next_trial(at);
        let facts = facts_of(&page, "timed");
        let fact = facts.first().unwrap_or_else(|| panic!("{page}"));
        let text = fact.split_once("<time ").unwrap().1;
        text.split_once('>')
            .unwrap()
            .1
            .split("</time>")
            .next()
            .unwrap()
            .to_string()
    };
    let soon = rfc3339_utc(seconds_now() + 3_600);
    assert_eq!(trial_text(&soon).len(), 5, "{soon}");
    assert_eq!(trial_text("2999-01-02T03:04:05Z"), "Wed 2 Jan 03:04");
}

/// A page of `/projects` for one Project backing off until `next_trial`.
fn page_of_next_trial(next_trial: &str) -> String {
    cards_page_of(vec![ProjectStatus {
        backing_off: Some(BackingOffStatus {
            failures: 2,
            next_trial: Some(next_trial.to_string()),
        }),
        ..project_status("timed")
    }])
}

#[test]
fn a_card_time_that_is_not_a_timestamp_stays_escaped_text() {
    let page = page_of_timed_project("", "<soon>");
    assert!(!page.contains("<time"), "{page}");
    assert!(
        facts_of(&page, "timed").contains(&"Demand work: 1, asked &lt;soon&gt;".to_string()),
        "{page}"
    );
}

#[test]
fn a_pin_shows_its_first_twelve_characters_with_the_full_value_on_hover() {
    let long = "0123456789abcdef0123456789abcdef01234567";
    let page = cards_page_of(
        [
            ("long", long),
            ("short", "abc123"),
            (
                "wide",
                "\u{e9}\u{e9}\u{e9}\u{e9}\u{e9}\u{e9}\u{e9}\u{e9}\u{e9}\u{e9}\u{e9}\u{e9}\u{e9}<",
            ),
        ]
        .map(|(name, pin)| ProjectStatus {
            pin: Some(pin.to_string()),
            ..project_status(name)
        })
        .to_vec(),
    );
    assert_eq!(
        facts_of(&page, "long"),
        [format!("Pin <code title=\"{long}\">{}</code>", &long[..12])]
    );
    assert_eq!(
        facts_of(&page, "short"),
        ["Pin <code title=\"abc123\">abc123</code>"]
    );
    assert_eq!(
        facts_of(&page, "wide"),
        [format!(
            "Pin <code title=\"{}&lt;\">{}</code>",
            "\u{e9}".repeat(13),
            "\u{e9}".repeat(12)
        )]
    );
}

#[test]
fn a_bare_enabled_project_lists_no_facts() {
    let page = cards_page_of(vec![project_status("bare")]);
    assert!(page.contains(CARD), "{page}");
    assert_eq!(facts_of(&page, "bare"), Vec::<String>::new(), "{page}");
    let card = page
        .split(CARD)
        .nth(1)
        .unwrap()
        .split("</article>")
        .next()
        .unwrap();
    assert!(!card.contains("<ul"), "{card}");
}

#[test]
fn a_failing_sweep_with_no_last_sweep_says_none_ended_yet() {
    let page = cards_page_of(vec![ProjectStatus {
        sweep_failing: true,
        ..project_status("p")
    }]);
    assert_eq!(facts_of(&page, "p"), ["sweep failing; none ended yet"]);
}

#[test]
fn cap_and_weight_show_with_a_cap_without_one_and_not_when_disabled() {
    let page = cards_page_of(vec![
        ProjectStatus {
            running: 1,
            weight: Some(2),
            cap: Some(3),
            ..project_status("capped")
        },
        ProjectStatus {
            weight: Some(1),
            ..project_status("uncapped")
        },
        ProjectStatus {
            enabled: false,
            ..project_status("off")
        },
        ProjectStatus {
            running: 2,
            ..project_status("unset")
        },
    ]);
    assert_eq!(
        facts_of(&page, "capped"),
        ["running 1 of Cap 3 \u{b7} Weight 2"]
    );
    assert_eq!(
        facts_of(&page, "uncapped"),
        ["running 0, no Cap \u{b7} Weight 1"]
    );
    assert_eq!(facts_of(&page, "unset"), ["running 2"]);
    let off = page.split(CARD).find(|card| card.contains("off ")).unwrap();
    let off = without_actions(off.split("</article>").next().unwrap());
    assert!(!off.contains("running") && !off.contains("Weight"), "{off}");
    assert!(!off.contains("<li>"), "{off}");
}
/// `/projects` says `sentence` in place of the cards.
fn assert_projects_explained_instead_of_cards(root: &PathBuf, sentence: &str) {
    let dashboard = dashboard_with_actions_at(root);
    let response = dashboard.get("/projects");
    assert!(response.starts_with("HTTP/1.1 200"), "{response}");
    let page = body_of(&response);
    assert!(visible_text(page).contains(sentence), "{page}");
    assert!(!page.contains(CARD), "{page}");
}

#[test]
fn a_missing_status_file_is_said_so_on_projects_in_place_of_the_cards() {
    assert_projects_explained_instead_of_cards(
        &scratch("projects-absent"),
        "No status file in this State root; Katabatic may not have run yet.",
    );
}

#[test]
fn project_names_and_blocker_errors_are_escaped() {
    let status = status_of_projects(vec![ProjectStatus {
        external_blockers: vec![BlockedIssue {
            issue: "154".to_string(),
            blocker: "example/gone#2".to_string(),
            project: None,
            state: "unreadable".to_string(),
            error: Some("<script>x</script>".to_string()),
        }],
        ..project_status("<i>quiet</i>")
    }]);
    let page = page_of_status(&status, "/projects");
    assert!(page.contains("&lt;i&gt;quiet&lt;/i&gt;"), "{page}");
    assert!(page.contains("&lt;script&gt;x&lt;/script&gt;"), "{page}");
    assert!(!page.contains("<script>"), "{page}");
    assert!(!page.contains("<i>"), "{page}");
}

/// A status file with a Project in each state the Ledger has a word for.
fn cards_of_every_state() -> (Vec<String>, String, String) {
    let projects = vec![
        ProjectStatus {
            enabled: false,
            asleep: true,
            ..project_status("p-off")
        },
        ProjectStatus {
            asleep: true,
            ..project_status("p-asleep")
        },
        ProjectStatus {
            // Any cause makes the Project Held; the cards only echo the Ledger's word for it.
            held: vec![HeldCause::Box],
            ..project_status("p-held")
        },
        ProjectStatus {
            backing_off: Some(BackingOffStatus {
                failures: 2,
                next_trial: None,
            }),
            ..project_status("p-backing")
        },
        ProjectStatus {
            probe_failed: true,
            ..project_status("p-probe")
        },
        ProjectStatus {
            running: 2,
            ..project_status("p-running")
        },
        ProjectStatus {
            demand: demanding("work", Some(1)),
            ..project_status("p-demand")
        },
        project_status("p-idle"),
    ];
    let names = projects
        .iter()
        .map(|project| project.name.clone())
        .collect();
    let root = scratch("status");
    status::write(&root, fixed_status_time(), &status_of_projects(projects)).unwrap();
    let dashboard = dashboard_with_actions_at(&root);
    (
        names,
        page_of(&dashboard, "/"),
        page_of(&dashboard, "/projects"),
    )
}

#[test]
fn a_card_has_the_word_tone_and_colour_of_the_ledgers_project_line() {
    let (names, ledger, projects) = cards_of_every_state();
    let cards: Vec<&str> = projects.split(CARD).skip(1).collect();
    assert_eq!(cards.len(), names.len(), "{projects}");
    for (name, card) in names.iter().zip(cards) {
        let linked = format!("<a href=\"/projects#{name}\">{name}</a>");
        let line = format!("</span> {linked} <span data-tone=\"");
        let at = ledger
            .find(&line)
            .unwrap_or_else(|| panic!("no Ledger line for {name}: {ledger}"));
        let colour_at = ledger[..at].rfind("data-colour=\"").unwrap();
        let colour = ledger[colour_at..at].trim_end_matches('>').to_string();
        let tone_at = at + "</span> ".len() + linked.len() + 1;
        let tone_and_word = &ledger[tone_at..];
        let span = &tone_and_word[..tone_and_word.find("</span>").unwrap() + "</span>".len()];
        let opening_tag = card.split_once('>').unwrap().0;
        assert!(
            opening_tag.contains(&colour),
            "{name}: {colour}: {opening_tag}"
        );
        assert!(card.contains(span), "{name}: {span}: {card}");
    }
}

#[test]
fn a_disabled_projects_card_has_no_facts_but_keeps_its_links() {
    let (_, _, projects) = cards_of_every_state();
    let card = projects.split(CARD).nth(1).unwrap();
    let card = without_actions(card.split("</article>").next().unwrap());
    assert!(
        card.contains("<span data-tone=\"muted\">disabled</span>"),
        "{card}"
    );
    assert!(!card.contains("<ul") && !card.contains("<li"), "{card}");
    assert!(
        card.contains("<a href=\"/?project=p-off\">History</a>"),
        "{card}"
    );
    assert!(
        card.contains("<a href=\"/events?project=p-off\">Events</a>"),
        "{card}"
    );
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

/// The `href` of the page's Older link, HTML-unescaped, if it has one.
fn older_href(page: &str) -> Option<String> {
    page.split("<a ").skip(1).find_map(|tag| {
        let (attributes, text) = tag.split_once('>')?;
        let href = attributes.split("href=\"").nth(1)?.split('"').next()?;
        text.starts_with("Older")
            .then(|| href.replace("&amp;", "&"))
    })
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
fn a_childs_drill_in_shows_its_outcome_issue_pull_request_and_logs() {
    let response = fixture_history_page("/child/01945f2c-0000-7000-8000-000000000007");
    assert!(response.starts_with("HTTP/1.1 200"), "{response}");
    let body = body_of(&response);
    assert!(body.contains("complete"), "{body}");
    assert!(body.contains("budget-exhausted"), "{body}");
    assert!(body.contains("152"), "{body}");
    assert!(
        body.contains("<a href=\"https://github.com/example/demo/pull/153\" target=\"_blank\" rel=\"noopener noreferrer\">"),
        "{body}"
    );
    assert!(body.contains(">Child log</a>"), "{body}");
    assert!(body.contains(">Pass log 1</a>"), "{body}");
    assert!(!body.contains("<dt>Child log</dt>"), "{body}");
    assert!(!body.contains("<dt>Pass logs</dt>"), "{body}");
    assert!(
        body.contains("<span class=\"missing\">missing</span>"),
        "{body}"
    );
}

#[test]
fn a_childs_drill_in_reads_like_an_open_ledger_card() {
    let mut ended = child_ended_event("demo", 7, "/logs/child-7.log", Some("complete"), &[]);
    let Event::ChildEnded {
        issue, note, why, ..
    } = &mut ended
    else {
        unreachable!("not a ChildEnded event")
    };
    *issue = Some("152".into());
    *note = Some("budget-exhausted".into());
    *why = Some("pull request opened".into());
    let events = [
        ("2026-01-02T03:04:05Z", child_started("demo", 1, 7, "work")),
        ("2026-01-02T03:04:11Z", ended),
    ];
    let response = seeded_page(&events, &format!("/child/{}?tz=60", child_id_of(7)));
    assert!(response.starts_with("HTTP/1.1 200"), "{response}");
    let body = body_of(&response);
    for fact in [
        "<dt>Project</dt><dd><span data-colour=\"",
        "</span>demo</dd>",
        "<dt>Kind</dt><dd>work</dd>",
        "<dt>Issue</dt><dd>152</dd>",
        "<dt>Slot</dt><dd>1</dd>",
        "<dt>Outcome</dt><dd data-outcome data-tone=\"success\">complete</dd>",
        "<dt>Note</dt><dd>budget-exhausted</dd>",
        "<dt>Why</dt><dd>pull request opened</dd>",
        "<dt>Started</dt><dd><time datetime=\"2026-01-02T03:04:05Z\">2026-01-02 04:04</time></dd>",
        "<dt>Ended</dt><dd><time datetime=\"2026-01-02T03:04:11Z\">2026-01-02 04:04</time></dd>",
        "<dt>Duration</dt><dd>6s</dd>",
    ] {
        assert!(body.contains(fact), "{fact}: {body}");
    }
    assert!(!body.contains("2026-01-02T04:04"), "{body}");
}

#[test]
fn a_running_childs_drill_in_says_so_and_shows_how_long_it_has_run() {
    let events = [("2026-01-02T03:04:05Z", child_started("demo", 1, 3, "work"))];
    let response = seeded_page(&events, &format!("/child/{}?tz=-90", child_id_of(3)));
    let body = body_of(&response);
    for fact in [
        "<dt>Outcome</dt><dd data-outcome>none yet: this Child is still running</dd>",
        "<dt>Started</dt><dd><time datetime=\"2026-01-02T03:04:05Z\">2026-01-02 01:34</time></dd>",
        "<dt>Ended</dt><dd>unknown</dd>",
        "<dt>Duration</dt><dd>still running, <span class=\"since\" data-since=\"1767323045\">",
    ] {
        assert!(body.contains(fact), "{fact}: {body}");
    }
}

#[test]
fn everything_a_drill_in_takes_from_the_events_is_escaped() {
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
        ("2026-01-02T03:00:00Z", child_started("demo", 1, 1, "<k>")),
        ("2026-01-02T03:00:05Z", box_started_event("demo", 1, "<l>")),
        ("2026-01-02T03:01:00Z", ended),
    ];
    let response = seeded_page(&events, &format!("/child/{}", child_id_of(1)));
    let body = body_of(&response);
    for raw in ["<k>", "<i>", "<o>", "<n>", "<w>", "<pr>", "<c>", "<l>"] {
        assert!(!body.contains(raw), "{raw}: {body}");
    }
    for escaped in [
        "&lt;k&gt;",
        "&lt;i&gt;",
        "&lt;o&gt;",
        "&lt;n&gt;",
        "&lt;w&gt;",
        "&lt;pr&gt;",
    ] {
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
        // Its row is `not-started`: that Child never started, so it has no drill-in.
        "/child/01945f2c-0000-7000-8000-000000000008",
    ] {
        let response = fixture_history_page(path);
        assert!(response.starts_with("HTTP/1.1 404"), "{path}: {response}");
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

#[test]
fn a_running_child_has_no_outcome_yet_and_shows_its_pass_log() {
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
    let response = seeded_page(&events, &format!("/child/{}", child_id_of(3)));
    assert!(response.starts_with("HTTP/1.1 200"), "{response}");
    let body = body_of(&response);
    assert!(body.contains("still running"), "{body}");
    assert!(body.contains(">Child log</a>"), "{body}");
    assert!(body.contains(">Pass log 1</a>"), "{body}");
}

#[test]
fn a_drill_in_stops_where_the_same_child_number_starts_again() {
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
    let root = scratch("drill-in");
    seed_events(&root, &events);
    let dashboard = Dashboard::start(&root, &["--listen", "127.0.0.1:0"]);
    let old = dashboard.get(&format!("/child/{old_id}"));
    assert!(body_of(&old).contains(">Pass log 1</a>"), "{old}");
    let new = dashboard.get(&format!("/child/{new_id}"));
    assert!(body_of(&new).contains("still running"), "{new}");
    assert!(body_of(&new).contains(">Child log</a>"), "{new}");
    assert!(!body_of(&new).contains("Pass log 1"), "{new}");
}

#[test]
fn a_leftover_child_ended_ends_the_child_even_after_the_number_starts_again() {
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
    let root = scratch("drill-in");
    seed_events(&root, &events);
    let dashboard = Dashboard::start(&root, &["--listen", "127.0.0.1:0"]);
    let first = dashboard.get(&format!("/child/{}", child_id_of(3)));
    let first = body_of(&first);
    assert!(!first.contains("still running"), "{first}");
    assert!(first.contains("none recorded"), "{first}");
    assert!(first.contains("<dt>Issue</dt><dd>12</dd>"), "{first}");
    let second = dashboard.get(&format!("/child/{second_id}"));
    let second = body_of(&second);
    assert!(second.contains("still running"), "{second}");
    assert!(!second.contains("<dd>12</dd>"), "{second}");
}

#[test]
fn a_pull_request_that_is_not_http_is_not_a_link() {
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
    let response = seeded_page(&events, &format!("/child/{}", child_id_of(1)));
    let body = body_of(&response);
    assert!(!body.contains("href=\"javascript"), "{body}");
    assert!(
        body.contains("javascript:alert(&quot;&lt;b&gt;&quot;)"),
        "{body}"
    );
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
    assert!(without[4].contains("child log text") || without[4].contains("data-log"));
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
    let page = dashboard.get(&format!("/child/{}?tab=0", child_id_of(1)));
    let body = body_of(&page);
    assert!(
        body.contains("<p><span class=\"pruned\">pruned</span></p>"),
        "{body}"
    );
    let href = format!("/log{}", log.display());
    assert!(!body.contains(&format!("href=\"{href}\"")), "{body}");
    let response = dashboard.get(&href);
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
    let page = dashboard.get(&format!("/child/{}", child_id_of(1)));
    assert!(
        body_of(&page).contains(&format!(
            "<pre data-log=\"{encoded}\" aria-label=\"Raw log\" tabindex=\"0\">"
        )),
        "{page}"
    );
}

/// The drill-in page of Child 1, whose events at `at` name an absent Child log and an absent
/// Pass log, with the tab `tab` open. `status` is what the writer writes, or none for no file.
fn absent_logs_page(at: &str, status: Option<&Status>, tab: usize) -> String {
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
    let response = dashboard.get(&format!("/child/{}?tab={tab}", child_id_of(1)));
    assert!(response.starts_with("HTTP/1.1 200"), "{response}");
    body_of(&response).to_string()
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
    let body = absent_logs_page(at, Some(&status_with_removal(Some(1))), 0);
    assert!(
        body.contains("<p><span class=\"pruned\">pruned</span></p>"),
        "{body}"
    );
    assert!(!body.contains("href=\"/log/gone/child.log\""), "{body}");
}

#[test]
fn an_absent_log_is_missing_when_removal_is_disabled() {
    let body = absent_logs_page("2000-01-01T00:00:00Z", Some(&status_with_removal(None)), 0);
    assert!(
        body.contains("<p><span class=\"missing\">missing</span></p>"),
        "{body}"
    );
    assert!(!body.contains("pruned"), "{body}");
    assert!(!body.contains("href=\"/log/gone/child.log\""), "{body}");
}

#[test]
fn an_absent_log_is_missing_when_the_event_is_not_old_enough() {
    let body = absent_logs_page(
        "2999-01-01T00:00:00Z",
        Some(&status_with_removal(Some(1))),
        0,
    );
    assert!(
        body.contains("<p><span class=\"missing\">missing</span></p>"),
        "{body}"
    );
    assert!(!body.contains("pruned"), "{body}");
}

#[test]
fn an_absent_pass_log_is_missing_even_when_removal_is_enabled_and_the_event_is_old() {
    let body = absent_logs_page(
        "2000-01-01T00:00:00Z",
        Some(&status_with_removal(Some(1))),
        1,
    );
    assert!(
        body.contains("<p><span class=\"missing\">missing</span></p>"),
        "{body}"
    );
    assert!(!body.contains("href=\"/log/gone/pass.log\""), "{body}");
}

#[test]
fn an_absent_log_is_missing_when_there_is_no_status_file() {
    let body = absent_logs_page("2000-01-01T00:00:00Z", None, 0);
    assert!(
        body.contains("<p><span class=\"missing\">missing</span></p>"),
        "{body}"
    );
    assert!(!body.contains("pruned"), "{body}");
    assert!(!body.contains("href=\"/log/gone/child.log\""), "{body}");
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
    let just_inside = absent_logs_page(&rfc3339_utc(now - 86_400 + 120), Some(&status), 0);
    assert!(
        just_inside.contains("<p><span class=\"missing\">missing</span></p>"),
        "{just_inside}"
    );
    let just_outside = absent_logs_page(&rfc3339_utc(now - 86_400 - 120), Some(&status), 0);
    assert!(
        just_outside.contains("<p><span class=\"pruned\">pruned</span></p>"),
        "{just_outside}"
    );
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
    let response = dashboard.get(&format!("/child/{}", child_id_of(1)));
    let body = body_of(&response);
    assert!(
        body.contains("<p><span class=\"missing\">missing</span></p>"),
        "{body}"
    );
    assert!(
        body.contains("none yet: this Child is still running"),
        "{body}"
    );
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
    let response = dashboard.get(&format!("/child/{}", child_id_of(1)));
    let body = body_of(&response);
    assert!(
        body.contains("<p><span class=\"missing\">missing</span></p>"),
        "{body}"
    );
    assert!(!body.contains("pruned"), "{body}");
}

#[test]
fn a_leftover_closed_child_whose_events_are_removed_keeps_the_row_it_has() {
    let root = scratch("leftover-events-removed");
    seed_events(
        &root,
        &[
            (
                "2026-01-02T03:00:00Z",
                child_started_with_log("demo", 6, "/logs/a.log"),
            ),
            (
                "2026-01-02T03:10:00Z",
                Event::LeftoverChildGone {
                    project: "demo".into(),
                    slot: 1,
                    child: 6,
                    child_id: Some(child_id_of(6)),
                    child_log: "/logs/a.log".into(),
                    issue: None,
                },
            ),
        ],
    );
    // Old events are removed per table, so the closed row can outlive its leftover event.
    let db = rusqlite::Connection::open(root.join("katabatic.db")).unwrap();
    db.execute("DELETE FROM events WHERE kind = 'leftover-child-gone'", [])
        .unwrap();
    drop(db);
    let dashboard = Dashboard::start(&root, &["--listen", "127.0.0.1:0"]);
    let response = dashboard.get(&format!("/child/{}", child_id_of(6)));
    let body = body_of(&response);
    assert!(!body.contains("still running"), "{body}");
    assert!(
        body.contains("<time datetime=\"2026-01-02T03:10:00Z\">"),
        "{body}"
    );
}

#[test]
fn a_leftover_child_gone_inside_the_range_ends_the_child() {
    let events = [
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
    ];
    let response = seeded_page(&events, &format!("/child/{}", child_id_of(4)));
    let body = body_of(&response);
    assert!(!body.contains("still running"), "{body}");
    assert!(body.contains("none recorded"), "{body}");
}

#[test]
fn leftover_events_and_unstarted_children_of_another_identity_do_not_end_the_child() {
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
    let response = seeded_page(&events, &format!("/child/{}", child_id_of(5)));
    let body = body_of(&response);
    assert!(body.contains("still running"), "{body}");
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

/// The page at `path` for a status file with a free pool of one.
fn ledger_page_at(path: &str) -> String {
    page_of_status(&status_with(1, idle_slots(1)), path)
}

#[test]
fn theme_dark_in_the_query_is_written_onto_the_page() {
    let page = ledger_page_at("/?theme=dark");
    assert!(
        page.contains("<html lang=\"en\" data-theme=\"dark\">"),
        "{page}"
    );
}

#[test]
fn theme_light_in_the_query_is_written_onto_the_page() {
    let page = ledger_page_at("/?theme=light");
    assert!(
        page.contains("<html lang=\"en\" data-theme=\"light\">"),
        "{page}"
    );
    assert!(page.contains("<meta name=\"color-scheme\" content=\"light\">"));
}

#[test]
fn a_pinned_page_says_its_colour_scheme_in_the_meta_tag() {
    let page = ledger_page_at("/?theme=dark");
    assert!(page.contains("<meta name=\"color-scheme\" content=\"dark\">"));
}

#[test]
fn an_unknown_theme_follows_the_system() {
    for target in ["/?theme=blue", "/?theme=Dark", "/?theme=", "/?theme", "/"] {
        let page = ledger_page_at(target);
        assert!(page.contains("<html lang=\"en\">"), "{target}: {page}");
        assert!(!page.contains("<html lang=\"en\" data-theme"), "{target}");
        assert!(page.contains("content=\"light dark\""), "{target}");
    }
}

#[test]
fn malformed_query_parameters_are_ignored_and_the_ledger_renders() {
    let page = ledger_page_at("/?foo=1&&=x&theme&%zz");
    assert_eq!(section_text(&page, "Headline"), "All one slots are free.");
    assert!(!page.contains("<html lang=\"en\" data-theme"));
}

#[test]
fn a_pin_is_found_among_other_parameters() {
    let page = ledger_page_at("/?x=1&theme=dark&y");
    assert!(
        page.contains("<html lang=\"en\" data-theme=\"dark\">"),
        "{page}"
    );
}

#[test]
fn the_page_css_applies_both_pins() {
    let page = ledger_page_at("/");
    assert!(page.contains(":root[data-theme=\"dark\"]"), "{page}");
    assert!(page.contains(":root:not([data-theme=\"light\"])"), "{page}");
}

#[test]
fn the_explanation_page_at_root_is_pinned_too() {
    let root = scratch("theme-absent");
    let dashboard = Dashboard::start(&root, &["--listen", "127.0.0.1:0"]);
    let response = dashboard.get("/?theme=dark");
    assert!(response.starts_with("HTTP/1.1 200"), "{response}");
    assert!(
        response.contains("<html lang=\"en\" data-theme=\"dark\">"),
        "{response}"
    );
}

#[test]
fn the_look_in_the_query_is_written_onto_the_page() {
    for (target, html) in [
        (
            "/?look=solarized",
            "<html lang=\"en\" data-look=\"solarized\">",
        ),
        (
            "/?look=catppuccin-frappe",
            "<html lang=\"en\" data-look=\"catppuccin-frappe\">",
        ),
        (
            "/?look=catppuccin-macchiato",
            "<html lang=\"en\" data-look=\"catppuccin-macchiato\">",
        ),
        (
            "/?look=catppuccin-mocha&theme=dark",
            "<html lang=\"en\" data-theme=\"dark\" data-look=\"catppuccin-mocha\">",
        ),
        ("/?look=gruvbox", "<html lang=\"en\" data-look=\"gruvbox\">"),
        (
            "/?look=tokyo-night",
            "<html lang=\"en\" data-look=\"tokyo-night\">",
        ),
        (
            "/?look=tokyo-night-storm",
            "<html lang=\"en\" data-look=\"tokyo-night-storm\">",
        ),
        (
            "/?look=tokyo-night-moon&theme=dark",
            "<html lang=\"en\" data-theme=\"dark\" data-look=\"tokyo-night-moon\">",
        ),
        ("/?look=dracula", "<html lang=\"en\" data-look=\"dracula\">"),
        ("/?look=nord", "<html lang=\"en\" data-look=\"nord\">"),
        (
            "/?look=nord-snow-storm&theme=dark",
            "<html lang=\"en\" data-look=\"nord-snow-storm\">",
        ),
        (
            "/?look=solarized&theme=light",
            "<html lang=\"en\" data-theme=\"light\" data-look=\"solarized\">",
        ),
        (
            "/?theme=dark&look=solarized",
            "<html lang=\"en\" data-theme=\"dark\" data-look=\"solarized\">",
        ),
    ] {
        let page = ledger_page_at(target);
        assert!(page.contains(html), "{target}: {page}");
    }
}

#[test]
fn an_unknown_or_absent_look_is_the_ledgers_own() {
    for target in [
        "/",
        "/?look=sepia",
        "/?look=",
        "/?look=SOLARIZED",
        "/?look=%zz",
        "/?look",
    ] {
        let page = ledger_page_at(target);
        assert!(page.contains("<html lang=\"en\">"), "{target}: {page}");
    }
}

/// The reply to each page that is not the Ledger or the app's, as `(path, response)`, over a State
/// root with a status file and the committed events fixture: `/projects` and a Child's drill-in.
/// `query` is `""` or a query such as `"?look=nord"`.
fn other_pages_with(query: &str) -> Vec<(String, String)> {
    let root = scratch("other-pages");
    status::write(&root, fixed_status_time(), &status_with(1, idle_slots(1))).unwrap();
    events_history::write_fixture_history(&root);
    let dashboard = dashboard_with_actions_at(&root);
    ["/projects", "/child/01945f2c-0000-7000-8000-000000000007"]
        .iter()
        .map(|path| {
            let response = dashboard.get(&format!("{path}{query}"));
            assert!(response.starts_with("HTTP/1.1 200"), "{path}: {response}");
            (path.to_string(), response)
        })
        .collect()
}

#[test]
fn other_pages_take_the_look_and_theme_from_the_query() {
    for (path, response) in other_pages_with("?look=catppuccin-mocha&theme=dark") {
        assert!(
            response
                .contains("<html lang=\"en\" data-theme=\"dark\" data-look=\"catppuccin-mocha\">"),
            "{path}: {response}"
        );
    }
    for (path, response) in other_pages_with("?look=nord&theme=light") {
        assert!(
            response.contains("<html lang=\"en\" data-look=\"nord\">"),
            "{path}: {response}"
        );
    }
}

#[test]
fn every_other_page_carries_the_ledgers_header() {
    for (path, response) in other_pages_with("") {
        let page = body_of(&response);
        assert!(
            status_age(page).starts_with("Status written"),
            "{path}: {page}"
        );
        assert_eq!(look_menu(page).len(), 12, "{path}: {page}");
        assert_eq!(
            theme_switch(page).1,
            "Theme: Auto. Switch to Light",
            "{path}: {page}"
        );
        assert!(
            visible_text(page).contains("Times are in UTC."),
            "{path}: {page}"
        );
    }
    for (path, response) in other_pages_with("?tz=60") {
        let page = body_of(&response);
        assert!(
            !visible_text(page).contains("Times are in UTC."),
            "{path}: {page}"
        );
    }
}

#[test]
fn the_look_menu_and_theme_switch_link_to_the_page_they_are_on_with_its_query() {
    for (path, response) in other_pages_with("?open=x&theme=light") {
        let page = body_of(&response);
        assert_eq!(
            theme_switch(page).0,
            format!("{path}?open=x&amp;theme=dark"),
            "{path}: {page}"
        );
        assert_eq!(
            look_menu(page)[1].0,
            format!("{path}?open=x&amp;theme=light&amp;look=solarized"),
            "{path}: {page}"
        );
        assert_eq!(
            look_menu(page)[0].0,
            format!("{path}?open=x&amp;theme=light"),
            "{path}: {page}"
        );
    }
}

#[test]
fn a_one_sided_look_gives_other_pages_a_fixed_icon_in_place_of_the_switch() {
    for (look, note) in [("nord", "Dark only"), ("nord-snow-storm", "Light only")] {
        for (path, response) in other_pages_with(&format!("?look={look}")) {
            let page = body_of(&response);
            let element = theme_element(page);
            assert!(!element.contains("<a"), "{look} {path}: {page}");
            assert!(
                element.contains(&format!(
                    "role=\"img\" aria-label=\"Theme: {note}\" title=\"{note}\""
                )),
                "{look} {path}: {page}"
            );
            assert!(element.contains("<svg"), "{look} {path}: {page}");
            assert!(!visible_text(page).contains(note), "{look} {path}: {page}");
            assert!(!page.contains("Switch to"), "{look} {path}: {page}");
        }
    }
}

#[test]
fn other_pages_ignore_unknown_and_malformed_settings() {
    for query in ["?look=nope&theme=purple&tz=abc", "?tz=99999&look=&theme="] {
        for (path, response) in other_pages_with(query) {
            let page = body_of(&response);
            assert!(page.contains("<html lang=\"en\">"), "{path}{query}: {page}");
            assert_eq!(
                theme_switch(page).1,
                "Theme: Auto. Switch to Light",
                "{path}{query}"
            );
            assert!(
                visible_text(page).contains("Times are in UTC."),
                "{path}{query}: {page}"
            );
        }
    }
}

#[test]
fn the_nav_on_other_pages_carries_only_the_settings() {
    let query = "?project=x&failed=1&look=nord&open=y&tab=2&theme=dark&tz=60";
    for (path, response) in other_pages_with(query) {
        let nav = response
            .split_once("<nav>")
            .unwrap()
            .1
            .split_once("</nav>")
            .unwrap()
            .0;
        for dropped in ["project=", "failed=", "open=", "tab="] {
            assert!(!nav.contains(dropped), "{path}: {nav}");
        }
        assert!(
            nav.contains("look=nord&amp;theme=dark&amp;tz=60"),
            "{path}: {nav}"
        );
        let current = |page: &str| {
            format!("<a href=\"{page}?look=nord&amp;theme=dark&amp;tz=60\" aria-current=\"page\">")
        };
        match path.as_str() {
            "/projects" => assert!(nav.contains(&current("/projects")), "{path}: {nav}"),
            _ => assert!(!nav.contains("aria-current"), "{path}: {nav}"),
        }
    }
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

#[test]
fn other_pages_omit_the_age_when_the_status_file_cannot_be_shown() {
    let dashboard = dashboard_with_actions_at(&scratch("no-status-header"));
    let path = "/projects";
    let response = dashboard.get(path);
    // The refresh script names the selector, so look only at the markup after it.
    let response = without_script(&response);
    assert!(!response.contains("data-part=\"status-age\""), "{path}");
    assert!(response.contains("aria-label=\"Look\""), "{path}");
    assert!(response.contains("data-part=\"theme\""), "{path}");
}

/// The `(href, accessible name)` of the link inside the header's `Theme` element, the href as written in the HTML.
fn theme_switch(page: &str) -> (String, String) {
    let (href, name, _) = theme_switch_parts(page);
    (href, name)
}

/// The `(href, accessible name, icon markup)` of the link inside the header's `Theme` element.
fn theme_switch_parts(page: &str) -> (String, String, String) {
    let element = theme_element(page);
    let attribute = |name: &str| {
        let value = element
            .split_once(&format!(" {name}=\""))
            .unwrap_or_else(|| panic!("no {name} on the Theme link: {element}"))
            .1;
        value.split_once('"').unwrap().0.to_string()
    };
    (attribute("href"), attribute("aria-label"), icon_in(element))
}

/// What sits inside the header's `Theme` element.
fn theme_element(page: &str) -> &str {
    let open = "<p data-part=\"theme\">";
    let start = page
        .find(open)
        .unwrap_or_else(|| panic!("no Theme switch in {page}"))
        + open.len();
    &page[start..start + page[start..].find("</p>").unwrap()]
}

/// The `<svg>` markup inside an element.
fn icon_in(element: &str) -> String {
    let icon = element
        .find("<svg")
        .unwrap_or_else(|| panic!("no icon in the Theme element: {element}"));
    let icon = &element[icon..];
    icon[..icon.find("</svg>").unwrap() + "</svg>".len()].to_string()
}

/// The `(href, text, current)` of each entry in the header's Look menu, in order.
fn look_menu(page: &str) -> Vec<(String, String, bool)> {
    let open = "<details aria-label=\"Look\" data-part=\"look\">";
    let start = page
        .find(open)
        .unwrap_or_else(|| panic!("no Look menu in {page}"))
        + open.len();
    let menu = &page[start..start + page[start..].find("</details>").unwrap()];
    menu.split("<a ")
        .skip(1)
        .map(|link| {
            let (tag, rest) = link.split_once('>').unwrap();
            let href = tag.split_once("href=\"").unwrap().1;
            let href = href.split_once('"').unwrap().0.to_string();
            (
                href,
                visible_text(rest.split_once("</a>").unwrap().0),
                tag.contains("aria-current=\"true\""),
            )
        })
        .collect()
}

#[test]
fn the_look_menu_lists_every_look_and_marks_the_current_one() {
    for (target, current) in [
        ("/", "Ledger"),
        ("/?look=solarized", "Solarized"),
        ("/?look=catppuccin-frappe", "Catppuccin Frappé"),
        ("/?look=catppuccin-macchiato", "Catppuccin Macchiato"),
        ("/?look=catppuccin-mocha", "Catppuccin Mocha"),
        ("/?look=gruvbox", "Gruvbox"),
        ("/?look=tokyo-night", "Tokyo Night"),
        ("/?look=tokyo-night-storm", "Tokyo Night Storm"),
        ("/?look=tokyo-night-moon", "Tokyo Night Moon"),
        ("/?look=dracula", "Dracula"),
        ("/?look=nord", "Nord"),
        ("/?look=nord-snow-storm", "Nord Snow Storm"),
    ] {
        let page = ledger_page_at(target);
        let entries = look_menu(&page);
        let names: Vec<&str> = entries.iter().map(|e| e.1.as_str()).collect();
        assert_eq!(
            names,
            [
                "Ledger",
                "Solarized",
                "Catppuccin Frappé",
                "Catppuccin Macchiato",
                "Catppuccin Mocha",
                "Gruvbox",
                "Tokyo Night",
                "Tokyo Night Storm",
                "Tokyo Night Moon",
                "Dracula",
                "Nord",
                "Nord Snow Storm"
            ],
            "{target}: {page}"
        );
        let marked: Vec<&str> = entries
            .iter()
            .filter(|e| e.2)
            .map(|e| e.1.as_str())
            .collect();
        assert_eq!(marked, [current], "{target}: {page}");
    }
}

#[test]
fn the_look_menu_links_keep_the_pages_other_parameters() {
    let page = ledger_page_at("/?theme=dark&tz=60");
    let hrefs: Vec<String> = look_menu(&page).into_iter().map(|e| e.0).collect();
    assert_eq!(
        hrefs,
        [
            "/?theme=dark&amp;tz=60",
            "/?theme=dark&amp;tz=60&amp;look=solarized",
            "/?theme=dark&amp;tz=60&amp;look=catppuccin-frappe",
            "/?theme=dark&amp;tz=60&amp;look=catppuccin-macchiato",
            "/?theme=dark&amp;tz=60&amp;look=catppuccin-mocha",
            "/?theme=dark&amp;tz=60&amp;look=gruvbox",
            "/?theme=dark&amp;tz=60&amp;look=tokyo-night",
            "/?theme=dark&amp;tz=60&amp;look=tokyo-night-storm",
            "/?theme=dark&amp;tz=60&amp;look=tokyo-night-moon",
            "/?theme=dark&amp;tz=60&amp;look=dracula",
            "/?theme=dark&amp;tz=60&amp;look=nord",
            "/?theme=dark&amp;tz=60&amp;look=nord-snow-storm"
        ],
        "{page}"
    );
    let page = ledger_page_at("/?theme=dark&look=solarized&tz=60");
    let hrefs: Vec<String> = look_menu(&page).into_iter().map(|e| e.0).collect();
    assert_eq!(
        hrefs,
        [
            "/?theme=dark&amp;tz=60",
            "/?theme=dark&amp;tz=60&amp;look=solarized",
            "/?theme=dark&amp;tz=60&amp;look=catppuccin-frappe",
            "/?theme=dark&amp;tz=60&amp;look=catppuccin-macchiato",
            "/?theme=dark&amp;tz=60&amp;look=catppuccin-mocha",
            "/?theme=dark&amp;tz=60&amp;look=gruvbox",
            "/?theme=dark&amp;tz=60&amp;look=tokyo-night",
            "/?theme=dark&amp;tz=60&amp;look=tokyo-night-storm",
            "/?theme=dark&amp;tz=60&amp;look=tokyo-night-moon",
            "/?theme=dark&amp;tz=60&amp;look=dracula",
            "/?theme=dark&amp;tz=60&amp;look=nord",
            "/?theme=dark&amp;tz=60&amp;look=nord-snow-storm"
        ],
        "{page}"
    );
}

#[test]
fn the_look_menu_summary_names_the_current_look() {
    for (target, summary) in [
        ("/", "<summary>Look: Ledger</summary>"),
        ("/?look=solarized", "<summary>Look: Solarized</summary>"),
        (
            "/?look=catppuccin-frappe",
            "<summary>Look: Catppuccin Frappé</summary>",
        ),
        (
            "/?look=catppuccin-macchiato",
            "<summary>Look: Catppuccin Macchiato</summary>",
        ),
        (
            "/?look=catppuccin-mocha",
            "<summary>Look: Catppuccin Mocha</summary>",
        ),
        ("/?look=gruvbox", "<summary>Look: Gruvbox</summary>"),
        ("/?look=tokyo-night", "<summary>Look: Tokyo Night</summary>"),
        (
            "/?look=tokyo-night-storm",
            "<summary>Look: Tokyo Night Storm</summary>",
        ),
        (
            "/?look=tokyo-night-moon",
            "<summary>Look: Tokyo Night Moon</summary>",
        ),
        ("/?look=dracula", "<summary>Look: Dracula</summary>"),
        ("/?look=nord", "<summary>Look: Nord</summary>"),
        (
            "/?look=nord-snow-storm",
            "<summary>Look: Nord Snow Storm</summary>",
        ),
    ] {
        let page = ledger_page_at(target);
        assert!(page.contains(summary), "{target}: {page}");
    }
}

#[test]
fn the_theme_switch_keeps_the_look() {
    let page = ledger_page_at("/?look=solarized");
    assert_eq!(
        theme_switch(&page),
        (
            "/?look=solarized&amp;theme=light".to_string(),
            "Theme: Auto. Switch to Light".to_string()
        ),
        "{page}"
    );
    let page = ledger_page_at("/?look=solarized&theme=dark");
    assert_eq!(theme_switch(&page).0, "/?look=solarized", "{page}");
}

#[test]
fn a_one_sided_look_renders_its_side_whatever_the_theme_says() {
    for (look, scheme) in [("nord", "dark"), ("nord-snow-storm", "light")] {
        for theme in ["", "&theme=light", "&theme=dark"] {
            let target = format!("/?look={look}{theme}");
            let page = ledger_page_at(&target);
            assert!(
                page.contains(&format!("<html lang=\"en\" data-look=\"{look}\">")),
                "{target}: no theme pin written: {page}"
            );
            assert!(
                page.contains(&format!(
                    "<meta name=\"color-scheme\" content=\"{scheme}\">"
                )),
                "{target}: {page}"
            );
        }
    }
}

#[test]
fn a_one_sided_look_shows_its_side_as_a_fixed_icon_and_links_keep_the_theme() {
    for (look, note, kept, side) in [
        ("nord", "Dark only", "theme=light", "theme=dark"),
        ("nord-snow-storm", "Light only", "theme=dark", "theme=light"),
    ] {
        // The query pins the side the look is not, which is what a Theme switch link would flip.
        let page = ledger_page_at(&format!("/?look={look}&{kept}&tz=60"));
        let element = theme_element(&page);
        assert!(!element.contains("<a"), "{page}");
        assert!(
            element.contains(&format!(
                "<span role=\"img\" aria-label=\"Theme: {note}\" title=\"{note}\">"
            )),
            "{page}"
        );
        // The same drawing the two-sided switch shows for that side.
        let (_, _, icon) = theme_switch_parts(&ledger_page_at(&format!("/?{side}")));
        assert_eq!(icon_in(element), icon, "{page}");
        assert!(!page.contains("Switch to"), "{page}");
        let hrefs: Vec<String> = look_menu(&page).into_iter().map(|e| e.0).collect();
        assert_eq!(hrefs.len(), 12, "{page}");
        for href in hrefs {
            assert!(href.contains(&format!("{kept}&amp;tz=60")), "{href}");
        }
    }
}

#[test]
fn the_header_switch_names_auto_and_links_to_light() {
    let page = ledger_page_at("/");
    assert_eq!(
        theme_switch(&page),
        (
            "/?theme=light".to_string(),
            "Theme: Auto. Switch to Light".to_string()
        ),
        "{page}"
    );
}

#[test]
fn the_header_switch_names_light_and_links_to_dark() {
    let page = ledger_page_at("/?theme=light");
    assert_eq!(
        theme_switch(&page),
        (
            "/?theme=dark".to_string(),
            "Theme: Light. Switch to Dark".to_string()
        ),
        "{page}"
    );
}

#[test]
fn the_header_switch_names_dark_and_links_to_the_plain_page() {
    let page = ledger_page_at("/?theme=dark");
    assert_eq!(
        theme_switch(&page),
        ("/".to_string(), "Theme: Dark. Switch to Auto".to_string()),
        "{page}"
    );
}

#[test]
fn the_header_switch_keeps_the_other_parameters_in_order() {
    let page = ledger_page_at("/?a=1&theme=dark&b");
    assert_eq!(theme_switch(&page).0, "/?a=1&amp;b", "{page}");
    let page = ledger_page_at("/?a=1");
    assert_eq!(theme_switch(&page).0, "/?a=1&amp;theme=light", "{page}");
    let page = ledger_page_at("/?x&theme=light&%zz&=x&theme=dark");
    assert_eq!(
        theme_switch(&page).0,
        "/?x&amp;%zz&amp;=x&amp;theme=dark",
        "{page}"
    );
}

#[test]
fn the_header_switch_escapes_the_parameters_it_echoes() {
    let page = ledger_page_at("/?q=\"><b>&x='&y=%22%3E");
    let (href, _) = theme_switch(&page);
    assert_eq!(
        href, "/?q=&quot;&gt;&lt;b&gt;&amp;x=&#39;&amp;y=%22%3E&amp;theme=light",
        "{page}"
    );
    assert!(!page.contains("<b>"), "{page}");
}

#[test]
fn the_explanation_page_has_the_switch() {
    let root = scratch("theme-switch-absent");
    let dashboard = Dashboard::start(&root, &["--listen", "127.0.0.1:0"]);
    let response = dashboard.get("/?theme=light");
    let page = body_of(&response);
    assert_eq!(
        theme_switch(page),
        (
            "/?theme=dark".to_string(),
            "Theme: Light. Switch to Dark".to_string()
        ),
        "{page}"
    );
    assert!(
        visible_text(page).contains("Katabatic Projects Events"),
        "{page}"
    );
}

#[test]
fn running_says_plainly_that_nothing_is_running_when_no_slot_is_busy() {
    let page = root_page_of_status(&status_with(2, idle_slots(2)));
    assert_eq!(section_text(&page, "Running"), "Nothing is running.");
}

#[test]
fn running_has_a_card_per_busy_slot_naming_project_issue_and_kind() {
    let status = Status {
        children: vec![
            unstarted(child_status(1, "demo", 0, "work", Some("42"))),
            unstarted(child_status(2, "other", 2, "research", None)),
        ],
        ..status_with(
            3,
            vec![
                busy_slot(0, "demo", 1),
                idle_slot(1),
                busy_slot(2, "other", 2),
            ],
        )
    };
    let page = root_page_of_status(&status);
    assert_eq!(
        pill_texts(&page, "Running"),
        ["demo #42 work", "other claiming research"]
    );
}

#[test]
fn running_lists_a_leftover_holding_a_slot_with_no_kind() {
    let status = Status {
        children: vec![unstarted(child_status(3, "demo", 0, "work", Some("99")))],
        leftovers: vec![
            leftover_status(3, "demo", 1, Some("17")),
            leftover_status(4, "demo", 2, None),
        ],
        ..status_with(
            3,
            vec![
                busy_slot(0, "demo", 3),
                busy_slot(1, "demo", 3),
                busy_slot(2, "demo", 4),
            ],
        )
    };
    let page = root_page_of_status(&status);
    assert_eq!(
        pill_texts(&page, "Running"),
        ["demo #99 work", "demo #17", "demo claiming"]
    );
}

/// A Status of one Child, demo #42 in slot 0, waiting out a limit that resets at `reset`.
fn waiting_status(reset: Option<&str>) -> Status {
    let child = ChildStatus {
        waiting: Some(WaitingStatus {
            reset: reset.map(str::to_string),
        }),
        ..unstarted(child_status(1, "demo", 0, "work", Some("42")))
    };
    Status {
        children: vec![child],
        ..status_with(1, vec![busy_slot(0, "demo", 1)])
    }
}

#[test]
fn a_waiting_child_says_when_its_limit_resets_in_utc() {
    let page = root_page_of_status(&waiting_status(Some("2026-01-02T04:00:00Z")));
    assert_eq!(
        pill_texts(&page, "Running"),
        ["demo #42 work waiting out a limit, resets 04:00"]
    );
}

#[test]
fn a_waiting_childs_reset_is_shown_at_the_tz_offset() {
    let page = page_of_status(&waiting_status(Some("2026-01-02T23:30:00Z")), "/?tz=60");
    assert_eq!(
        pill_texts(&page, "Running"),
        ["demo #42 work waiting out a limit, resets 00:30"]
    );
}

#[test]
fn a_waiting_child_without_a_reset_says_no_time() {
    let page = root_page_of_status(&waiting_status(None));
    assert_eq!(
        pill_texts(&page, "Running"),
        ["demo #42 work waiting out a limit"]
    );
}

#[test]
fn a_waiting_childs_unparseable_reset_is_shown_as_reported_and_escaped() {
    let page = root_page_of_status(&waiting_status(Some("<b>soon")));
    assert_eq!(
        pill_texts(&page, "Running"),
        ["demo #42 work waiting out a limit, resets <b>soon"]
    );
    assert!(!page.contains("<b>soon"), "{page}");
}

/// The page at `path` for `status` as the real writer wrote it, served beside `events`.
fn seeded_page_of_status(status: &Status, events: &[(&str, Event)], path: &str) -> String {
    let root = scratch("ledger-events");
    status::write(&root, fixed_status_time(), status).unwrap();
    seed_events(&root, events);
    page_of(&Dashboard::start(&root, &["--listen", "127.0.0.1:0"]), path)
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

#[test]
fn running_is_ordered_by_start_oldest_first() {
    let status = Status {
        children: vec![
            child_status(1, "demo", 0, "work", Some("10")),
            child_status(2, "demo", 1, "work", Some("20")),
            child_status(3, "demo", 2, "work", Some("30")),
        ],
        ..status_with(
            3,
            vec![
                busy_slot(0, "demo", 1),
                busy_slot(1, "demo", 2),
                busy_slot(2, "demo", 3),
            ],
        )
    };
    let page = seeded_root_page_of_status(
        &status,
        &[
            (&rfc3339_ago(3_600), child_started("demo", 1, 2, "work")),
            (&rfc3339_ago(7_200), child_started("demo", 2, 3, "work")),
            (&rfc3339_ago(600), child_started("demo", 0, 1, "work")),
        ],
    );
    let issues: Vec<_> = pill_texts(&page, "Running")
        .iter()
        .map(|card| card.split(' ').nth(1).unwrap().to_string())
        .collect();
    assert_eq!(issues, ["#30", "#20", "#10"]);
}

#[test]
fn a_card_says_how_long_ago_its_child_started() {
    let status = Status {
        children: vec![
            child_status(1, "demo", 0, "work", Some("10")),
            child_status(2, "demo", 1, "work", Some("20")),
        ],
        ..status_with(2, vec![busy_slot(0, "demo", 1), busy_slot(1, "demo", 2)])
    };
    let page = seeded_root_page_of_status(
        &status,
        &[
            (
                &rfc3339_ago(2 * 3_600 + 60),
                child_started("demo", 0, 1, "work"),
            ),
            // A start in the future (a clock set back) is as recent as one can be.
            (&rfc3339_ago(-3_600), child_started("demo", 1, 2, "work")),
        ],
    );
    assert_eq!(
        pill_texts(&page, "Running"),
        ["demo #10 work 2h 1m", "demo #20 work 0s"]
    );
}

#[test]
fn a_live_child_with_no_events_falls_back_to_the_start_its_status_record_gives() {
    let status = Status {
        children: vec![
            ChildStatus {
                started: rfc3339_ago(600),
                ..child_status(1, "demo", 0, "work", Some("10"))
            },
            ChildStatus {
                started: rfc3339_ago(3 * 3_600),
                ..child_status(2, "demo", 1, "work", Some("20"))
            },
        ],
        ..status_with(2, vec![busy_slot(0, "demo", 1), busy_slot(1, "demo", 2)])
    };
    let page = root_page_of_status(&status);
    assert_eq!(
        pill_texts(&page, "Running"),
        ["demo #20 work 3h 0m", "demo #10 work 10m"]
    );
}

#[test]
fn a_leftover_is_matched_to_its_events_child_by_project_and_id_not_by_slot() {
    let status = Status {
        children: vec![child_status(3, "demo", 1, "work", Some("99"))],
        leftovers: vec![
            leftover_status(9, "demo", 0, Some("5")),
            leftover_status(3, "demo", 2, Some("17")),
        ],
        ..status_with(
            3,
            vec![
                busy_slot(0, "demo", 9),
                busy_slot(1, "demo", 3),
                busy_slot(2, "demo", 3),
            ],
        )
    };
    // The dead Katabatic ran id 3 on Slot 5; the live one reused id 3 on Slot 1.
    let page = seeded_root_page_of_status(
        &status,
        &[
            (&rfc3339_ago(5 * 3_600), child_started("demo", 5, 3, "work")),
            (
                &rfc3339_ago(3_600),
                with_child_id(child_started("demo", 1, 3, "work"), &child_id_of(0x33)),
            ),
        ],
    );
    assert_eq!(
        pill_texts(&page, "Running"),
        ["demo #17 5h 0m", "demo #99 work 1h 0m", "demo #5"]
    );
}

/// The Running section's HTML for one busy Child whose Events are `events`.
fn running_card_with_events(events: &[(&str, Event)]) -> String {
    let page = seeded_root_page_of_status(&demo_running_status(), events);
    section_html(&page, "Running").to_string()
}

#[test]
fn a_running_card_chip_shows_the_phase_of_its_latest_box_started() {
    let card = running_card_with_events(&[
        (&rfc3339_ago(600), child_started("demo", 0, 1, "work")),
        (
            &rfc3339_ago(500),
            box_started_in("demo", 1, Some("initial")),
        ),
    ]);
    assert!(
        card.contains("<span class=\"chip\">initial pass</span>"),
        "{card}"
    );
    assert!(!card.contains("busy"), "{card}");
}

#[test]
fn a_running_card_chip_says_the_child_is_building_its_box_image() {
    let card = running_card_with_events(&[
        (&rfc3339_ago(600), child_started("demo", 0, 1, "work")),
        (&rfc3339_ago(500), image_build_event(true, "demo", 1)),
    ]);
    assert!(
        card.contains("<span class=\"chip\">building its Box image</span>"),
        "{card}"
    );
}

#[test]
fn a_child_building_its_box_image_after_claiming_shows_the_build_instead_of_its_pass() {
    let (t600, t500, t400) = (rfc3339_ago(600), rfc3339_ago(500), rfc3339_ago(400));
    let page = seeded_root_page_of_status(
        &demo_running_status(),
        &[
            (&t600, child_started("demo", 0, 1, "work")),
            (&t500, box_started_in("demo", 1, Some("fix"))),
            (&t400, image_build_event(true, "demo", 1)),
        ],
    );
    assert_eq!(
        pill_texts(&page, "Slots"),
        ["demo #10 · work · building its Box image"]
    );
    let running = section_html(&page, "Running");
    assert!(
        running.contains("<span class=\"chip\">building its Box image</span>"),
        "{running}"
    );
    assert!(!running.contains("fix pass"), "{running}");
}

#[test]
fn a_finished_build_or_a_first_box_takes_the_building_words_off_both_cards() {
    let (t600, t500, t400, t300) = (
        rfc3339_ago(600),
        rfc3339_ago(500),
        rfc3339_ago(400),
        rfc3339_ago(300),
    );
    let started = (t600.as_str(), child_started("demo", 0, 1, "work"));
    let building = (t500.as_str(), image_build_event(true, "demo", 1));
    let finished = (t400.as_str(), image_build_event(false, "demo", 1));
    let first_box = (t300.as_str(), box_started_in("demo", 1, Some("initial")));
    let cases = [
        (
            vec![started.clone(), building.clone(), finished],
            "demo #10 · work",
            None,
        ),
        (
            vec![started.clone(), building.clone(), first_box],
            "demo #10 · work · initial pass",
            Some("initial pass"),
        ),
    ];
    for (events, slot_card, chip) in cases {
        let page = seeded_root_page_of_status(&demo_running_status(), &events);
        assert_eq!(pill_texts(&page, "Slots"), [slot_card]);
        let running = section_html(&page, "Running");
        assert!(!running.contains("building its Box image"), "{running}");
        assert_eq!(
            running.contains(&format!(
                "<span class=\"chip\">{}</span>",
                chip.unwrap_or("-")
            )),
            chip.is_some(),
            "{running}"
        );
    }
}

#[test]
fn a_recover_child_building_its_image_says_so_though_it_has_no_pass() {
    let page = seeded_root_page_of_status(
        &Status {
            children: vec![child_status(1, "demo", 0, "recover", Some("10"))],
            ..status_with(1, vec![busy_slot(0, "demo", 1)])
        },
        &[
            (&rfc3339_ago(600), child_started("demo", 0, 1, "recover")),
            (&rfc3339_ago(500), image_build_event(true, "demo", 1)),
        ],
    );
    assert_eq!(
        pill_texts(&page, "Slots"),
        ["demo #10 · recover · building its Box image"]
    );
}

#[test]
fn a_running_card_chip_follows_a_later_box_started() {
    let card = running_card_with_events(&[
        (&rfc3339_ago(600), child_started("demo", 0, 1, "work")),
        (
            &rfc3339_ago(500),
            box_started_in("demo", 1, Some("initial")),
        ),
        (
            &rfc3339_ago(400),
            box_started_in("demo", 1, Some("conflict-resolve")),
        ),
    ]);
    assert!(
        card.contains("<span class=\"chip\">resolving conflicts</span>"),
        "{card}"
    );
    assert!(!card.contains("initial"), "{card}");
}

#[test]
fn a_running_card_chip_numbers_a_fix_pass() {
    let card = running_card_with_events(&[
        (&rfc3339_ago(600), child_started("demo", 0, 1, "work")),
        (
            &rfc3339_ago(500),
            box_started_in("demo", 1, Some("fix-pass-2")),
        ),
    ]);
    assert!(
        card.contains("<span class=\"chip\">fix pass 2</span>"),
        "{card}"
    );
}

#[test]
fn a_running_card_chip_shows_an_unknown_phase_as_reported() {
    let card = running_card_with_events(&[
        (&rfc3339_ago(600), child_started("demo", 0, 1, "work")),
        (
            &rfc3339_ago(500),
            box_started_in("demo", 1, Some("fix-pass-x")),
        ),
    ]);
    assert!(
        card.contains("<span class=\"chip\">fix-pass-x</span>"),
        "{card}"
    );
}

/// Child 1 in Slot 0 as a recover Child: `recover` in the status and in its started event.
fn running_recover_card(phase: &str) -> String {
    let status = Status {
        children: vec![child_status(1, "demo", 0, "recover", Some("10"))],
        ..status_with(1, vec![busy_slot(0, "demo", 1)])
    };
    let page = seeded_root_page_of_status(
        &status,
        &[
            (&rfc3339_ago(600), child_started("demo", 0, 1, "recover")),
            (&rfc3339_ago(500), box_started_in("demo", 1, Some(phase))),
        ],
    );
    section_html(&page, "Running").to_string()
}

#[test]
fn a_running_recover_card_has_no_chip() {
    for phase in ["recover", "initial"] {
        let card = running_recover_card(phase);
        assert!(!card.contains("chip"), "{phase}: {card}");
        assert!(card.contains("<em>recover</em>"), "{phase}: {card}");
    }
}

#[test]
fn a_running_card_with_no_box_started_has_no_chip() {
    let card =
        running_card_with_events(&[(&rfc3339_ago(600), child_started("demo", 0, 1, "work"))]);
    assert!(!card.contains("chip"), "{card}");
    assert!(
        card.contains("<em>work</em> <span class=\"since\""),
        "{card}"
    );
}

#[test]
fn a_running_card_with_a_newest_box_started_lacking_a_phase_has_no_chip() {
    let card = running_card_with_events(&[
        (&rfc3339_ago(600), child_started("demo", 0, 1, "work")),
        (
            &rfc3339_ago(500),
            box_started_in("demo", 1, Some("initial")),
        ),
        (&rfc3339_ago(400), box_started_in("demo", 1, None)),
    ]);
    assert!(!card.contains("chip"), "{card}");
}

#[test]
fn a_running_card_chip_escapes_the_phase() {
    let card = running_card_with_events(&[
        (&rfc3339_ago(600), child_started("demo", 0, 1, "work")),
        (
            &rfc3339_ago(500),
            box_started_in("demo", 1, Some("<b>x</b>")),
        ),
    ]);
    assert!(
        card.contains("<span class=\"chip\">&lt;b&gt;x&lt;/b&gt;</span>"),
        "{card}"
    );
    assert!(!card.contains("<b>x"), "{card}");
}

/// The Slots section's card texts for one busy Child whose Events are `events`.
fn slot_texts_with_events(events: &[(&str, Event)]) -> Vec<String> {
    let page = seeded_root_page_of_status(&demo_running_status(), events);
    pill_texts(&page, "Slots")
}

#[test]
fn a_slot_card_names_the_pass_after_the_issue_and_kind() {
    let texts = slot_texts_with_events(&[
        (&rfc3339_ago(600), child_started("demo", 0, 1, "work")),
        (
            &rfc3339_ago(500),
            box_started_in("demo", 1, Some("initial")),
        ),
    ]);
    assert_eq!(texts, ["demo #10 · work · initial pass"]);
}

#[test]
fn a_slot_card_numbers_a_fix_pass_and_words_a_conflict_resolve() {
    for (phase, words) in [
        ("fix-pass-2", "fix pass 2"),
        ("conflict-resolve", "resolving conflicts"),
    ] {
        let texts = slot_texts_with_events(&[
            (&rfc3339_ago(600), child_started("demo", 0, 1, "work")),
            (&rfc3339_ago(500), box_started_in("demo", 1, Some(phase))),
        ]);
        assert_eq!(texts, [format!("demo #10 · work · {words}")]);
    }
}

#[test]
fn a_slot_card_escapes_an_unknown_phase() {
    let page = seeded_root_page_of_status(
        &demo_running_status(),
        &[
            (&rfc3339_ago(600), child_started("demo", 0, 1, "work")),
            (
                &rfc3339_ago(500),
                box_started_in("demo", 1, Some("<b>x</b>")),
            ),
        ],
    );
    let slots = section_html(&page, "Slots");
    assert!(
        slots.contains("work · &lt;b&gt;x&lt;/b&gt;</span>"),
        "{slots}"
    );
    assert!(!slots.contains("<b>x"), "{slots}");
}

#[test]
fn a_slot_card_of_a_recover_child_or_one_with_no_box_names_no_pass() {
    let recover_status = Status {
        children: vec![child_status(1, "demo", 0, "recover", Some("10"))],
        ..status_with(1, vec![busy_slot(0, "demo", 1)])
    };
    let recover = seeded_root_page_of_status(
        &recover_status,
        &[
            (&rfc3339_ago(600), child_started("demo", 0, 1, "recover")),
            (
                &rfc3339_ago(500),
                box_started_in("demo", 1, Some("initial")),
            ),
        ],
    );
    assert_eq!(pill_texts(&recover, "Slots"), ["demo #10 · recover"]);
    let no_box =
        slot_texts_with_events(&[(&rfc3339_ago(600), child_started("demo", 0, 1, "work"))]);
    assert_eq!(no_box, ["demo #10 · work"]);
}

/// The Slots section's card texts for a Child still claiming (no issue), whose Events are
/// `events`.
fn claiming_slot_texts_with_events(events: &[(&str, Event)]) -> Vec<String> {
    let status = Status {
        children: vec![child_status(1, "demo", 0, "work", None)],
        ..status_with(1, vec![busy_slot(0, "demo", 1)])
    };
    let page = seeded_root_page_of_status(&status, events);
    pill_texts(&page, "Slots")
}

#[test]
fn a_slot_card_says_a_claiming_child_is_building_its_box_image() {
    let texts = claiming_slot_texts_with_events(&[
        (&rfc3339_ago(600), child_started("demo", 0, 1, "work")),
        (&rfc3339_ago(500), image_build_event(true, "demo", 1)),
    ]);
    assert_eq!(texts, ["demo claiming · work · building its Box image"]);
}

fn slot_width_of(page: &str) -> usize {
    let (_, rest) = page.split_once("--slot-width: ").unwrap();
    rest.split_once("ch").unwrap().0.parse().unwrap()
}

#[test]
fn the_slot_width_counts_the_pass_text() {
    let page = seeded_root_page_of_status(
        &demo_running_status(),
        &[
            (&rfc3339_ago(600), child_started("demo", 0, 1, "work")),
            (
                &rfc3339_ago(500),
                box_started_in("demo", 1, Some("fix-pass-2")),
            ),
        ],
    );
    // "#10 · work · fix pass 2" is 25.4ch at the glyph bounds, so 26ch; without the pass the
    // line is 12ch, and the bold name 5.9ch.
    assert_eq!(slot_width_of(&page), 26, "{page}");
    assert!(
        slot_width_of(&page) >= "#10 · work · fix pass 2".chars().count(),
        "{page}"
    );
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

#[test]
fn a_slot_card_says_waiting_on_ci_after_the_pass() {
    let texts = slot_texts_with_events(&[
        (&rfc3339_ago(600), child_started("demo", 0, 1, "work")),
        (
            &rfc3339_ago(500),
            box_started_in("demo", 1, Some("fix-pass-1")),
        ),
        (
            &rfc3339_ago(400),
            waiting_on_ci_in(1, "https://forge.test/pull/7", None),
        ),
    ]);
    assert_eq!(texts, ["demo #10 · work · fix pass 1 · waiting on CI"]);
}

#[test]
fn the_slot_width_counts_the_waiting_on_ci_text() {
    let page = seeded_root_page_of_status(
        &demo_running_status(),
        &[
            (&rfc3339_ago(600), child_started("demo", 0, 1, "work")),
            (
                &rfc3339_ago(500),
                box_started_in("demo", 1, Some("fix-pass-2")),
            ),
            (
                &rfc3339_ago(400),
                waiting_on_ci_in(1, "https://forge.test/pull/7", None),
            ),
        ],
    );
    let line = "#10 · work · fix pass 2 · waiting on CI";
    assert!(slot_width_of(&page) >= line.chars().count(), "{page}");
}

/// The Running card of a `fix-pass-1` Child waiting on CI for `pr_url`, its run `run_url`.
fn waiting_running_card(pr_url: &str, run_url: Option<&str>) -> String {
    running_card_with_events(&[
        (&rfc3339_ago(600), child_started("demo", 0, 1, "work")),
        (
            &rfc3339_ago(500),
            box_started_in("demo", 1, Some("fix-pass-1")),
        ),
        (&rfc3339_ago(400), waiting_on_ci_in(1, pr_url, run_url)),
    ])
}

#[test]
fn a_running_card_says_waiting_on_ci_after_the_pass_and_links_the_run() {
    let card = waiting_running_card(
        "https://forge.test/pull/7",
        Some("https://forge.test/runs/9"),
    );
    assert!(
        card.contains(
            "<span class=\"chip\">fix pass 1</span> <span class=\"ci\"><a href=\"https://forge.test/runs/9\" target=\"_blank\" rel=\"noopener noreferrer\">waiting on CI<span class=\"visually-hidden\"> (opens in a new tab)</span></a></span>"
        ),
        "{card}"
    );
    assert!(!card.contains("pull/7"), "{card}");
}

#[test]
fn a_running_cards_ci_link_does_not_nest_in_the_card_link() {
    let card = waiting_running_card(
        "https://forge.test/pull/7",
        Some("https://forge.test/runs/9"),
    );
    assert!(
        card.contains("<div class=\"card\"><span class=\"run-line\">"),
        "{card}"
    );
    assert!(
        card.contains("<a class=\"card-open\" href=\"/?open="),
        "{card}"
    );
    assert_eq!(card.matches("<a ").count(), 2, "{card}");
}

#[test]
fn a_running_card_links_the_pr_while_no_run_is_known() {
    let card = waiting_running_card("https://forge.test/pull/7", None);
    assert!(
        card.contains("<span class=\"ci\"><a href=\"https://forge.test/pull/7\""),
        "{card}"
    );
}

#[test]
fn a_running_cards_ci_link_escapes_its_url() {
    let card = waiting_running_card("https://forge.test/pull/7", Some("https://x.test/\"><b>"));
    assert!(
        card.contains("<a href=\"https://x.test/&quot;&gt;&lt;b&gt;\""),
        "{card}"
    );
    assert!(!card.contains("x.test/\""), "{card}");
}

#[test]
fn a_running_card_links_no_url_that_is_not_http() {
    let card = waiting_running_card("javascript:alert(1)", Some("ftp://x.test/run"));
    assert!(
        card.contains("<span class=\"ci\">waiting on CI</span>"),
        "{card}"
    );
    assert!(!card.contains("javascript"), "{card}");
    assert!(!card.contains("ftp:"), "{card}");
    assert_eq!(card.matches("<a ").count(), 1, "{card}");
    let run_only = waiting_running_card("javascript:alert(1)", Some("https://x.test/run"));
    assert!(
        run_only.contains("<a href=\"https://x.test/run\""),
        "{run_only}"
    );
}

/// The Child page of Child 1 of `demo`, which started and then reported `waiting_on_ci_in`.
fn waiting_child_page(pr_url: &str, run_url: Option<&str>, later: Vec<(&str, Event)>) -> String {
    let mut events = vec![
        ("2026-01-02T03:00:00Z", child_started("demo", 0, 1, "work")),
        ("2026-01-02T03:05:00Z", waiting_on_ci_in(1, pr_url, run_url)),
    ];
    events.extend(later);
    body_of(&seeded_page(&events, &format!("/child/{}", child_id_of(1)))).to_string()
}

#[test]
fn a_childs_page_gives_a_waiting_child_a_ci_line_linking_the_run() {
    let page = waiting_child_page(
        "https://forge.test/pull/7",
        Some("https://forge.test/runs/9"),
        vec![],
    );
    assert!(
        page.contains("<dt>CI</dt><dd>waiting on CI run <a href=\"https://forge.test/runs/9\""),
        "{page}"
    );
    assert!(!page.contains("pull/7"), "{page}");
}

#[test]
fn a_childs_page_links_the_pr_while_no_run_is_known_and_no_url_that_is_not_http() {
    let page = waiting_child_page("https://forge.test/pull/7", None, vec![]);
    assert!(
        page.contains("<dt>CI</dt><dd>waiting on CI for <a href=\"https://forge.test/pull/7\""),
        "{page}"
    );
    let inert = waiting_child_page("javascript:alert(1)", Some("ftp://x.test/<b>"), vec![]);
    assert!(
        inert.contains("<dt>CI</dt><dd>waiting on CI</dd>"),
        "{inert}"
    );
    assert!(
        !inert.contains("javascript:") && !inert.contains("ftp:"),
        "{inert}"
    );
}

#[test]
fn a_childs_page_has_no_ci_line_after_a_later_box_started_or_the_end() {
    let after_box = waiting_child_page(
        "https://forge.test/pull/7",
        None,
        vec![(
            "2026-01-02T03:06:00Z",
            box_started_in("demo", 1, Some("fix-pass-1")),
        )],
    );
    assert!(!after_box.contains("<dt>CI</dt>"), "{after_box}");
    let ended = waiting_child_page(
        "https://forge.test/pull/7",
        None,
        vec![(
            "2026-01-02T03:06:00Z",
            child_ended_event("demo", 1, "/logs/a.log", None, &[]),
        )],
    );
    assert!(!ended.contains("<dt>CI</dt>"), "{ended}");
}

#[test]
fn neither_card_says_waiting_on_ci_once_the_next_box_starts() {
    let page = seeded_root_page_of_status(
        &demo_running_status(),
        &[
            (&rfc3339_ago(600), child_started("demo", 0, 1, "work")),
            (
                &rfc3339_ago(500),
                box_started_in("demo", 1, Some("initial")),
            ),
            (
                &rfc3339_ago(400),
                waiting_on_ci_in(1, "https://forge.test/pull/7", None),
            ),
            (
                &rfc3339_ago(300),
                box_started_in("demo", 1, Some("fix-pass-1")),
            ),
        ],
    );
    assert_eq!(pill_texts(&page, "Slots"), ["demo #10 · work · fix pass 1"]);
    let card = section_html(&page, "Running");
    assert!(!card.contains("waiting on CI"), "{card}");
    assert!(!card.contains("forge.test"), "{card}");
}

#[test]
fn a_slot_card_with_no_pass_still_says_waiting_on_ci() {
    let texts = slot_texts_with_events(&[
        (&rfc3339_ago(600), child_started("demo", 0, 1, "work")),
        (
            &rfc3339_ago(400),
            waiting_on_ci_in(1, "https://forge.test/pull/7", None),
        ),
    ]);
    assert_eq!(texts, ["demo #10 · work · waiting on CI"]);
}

#[test]
fn a_waiting_on_ci_written_while_the_ledger_is_open_shows_on_both_cards_until_the_next_box() {
    let root = scratch("ledger-live-ci");
    status::write(&root, fixed_status_time(), &demo_running_status()).unwrap();
    let mut writer = Writer::new(&root, Vec::new()).unwrap();
    let write = |writer: &mut Writer<Vec<u8>>, ago, event: &Event| {
        writer
            .write(parse_rfc3339(&rfc3339_ago(ago)).unwrap(), event)
            .unwrap();
    };
    write(&mut writer, 600, &child_started("demo", 0, 1, "work"));
    write(
        &mut writer,
        500,
        &box_started_in("demo", 1, Some("initial")),
    );
    let dashboard = Dashboard::start(&root, &["--listen", "127.0.0.1:0"]);
    let before = page_of(&dashboard, "/");
    assert!(!before.contains("waiting on CI"), "{before}");
    let ci = waiting_on_ci_in(
        1,
        "https://forge.test/pull/7",
        Some("https://forge.test/runs/9"),
    );
    write(&mut writer, 400, &ci);
    let waiting = page_of(&dashboard, "/");
    assert_eq!(
        pill_texts(&waiting, "Slots"),
        ["demo #10 · work · initial pass · waiting on CI"]
    );
    assert!(
        section_html(&waiting, "Running").contains("<a href=\"https://forge.test/runs/9\""),
        "{waiting}"
    );
    write(
        &mut writer,
        300,
        &box_started_in("demo", 1, Some("fix-pass-1")),
    );
    let after = page_of(&dashboard, "/");
    assert!(!after.contains("waiting on CI"), "{after}");
}

#[test]
fn the_slot_width_counts_the_building_text() {
    let page = seeded_root_page_of_status(
        &demo_running_status(),
        &[
            (&rfc3339_ago(600), child_started("demo", 0, 1, "work")),
            (&rfc3339_ago(500), image_build_event(true, "demo", 1)),
        ],
    );
    // "#10 · work · building its Box image" is 38.1ch at the glyph bounds, so 39ch.
    assert_eq!(slot_width_of(&page), 39, "{page}");
}

#[test]
fn a_box_started_while_the_ledger_is_open_shows_on_both_cards_on_the_next_fetch() {
    let root = scratch("ledger-live-box");
    status::write(&root, fixed_status_time(), &demo_running_status()).unwrap();
    let mut writer = Writer::new(&root, Vec::new()).unwrap();
    let started = parse_rfc3339(&rfc3339_ago(600)).unwrap();
    writer
        .write(started, &child_started("demo", 0, 1, "work"))
        .unwrap();
    let dashboard = Dashboard::start(&root, &["--listen", "127.0.0.1:0"]);
    let before = page_of(&dashboard, "/");
    assert_eq!(pill_texts(&before, "Slots"), ["demo #10 · work"]);
    assert!(!section_html(&before, "Running").contains("chip"));
    writer
        .write(
            parse_rfc3339(&rfc3339_ago(500)).unwrap(),
            &box_started_in("demo", 1, Some("fix-pass-2")),
        )
        .unwrap();
    let after = page_of(&dashboard, "/");
    assert_eq!(
        pill_texts(&after, "Slots"),
        ["demo #10 · work · fix pass 2"]
    );
    assert!(
        section_html(&after, "Running").contains("<span class=\"chip\">fix pass 2</span>"),
        "{after}"
    );
}

#[test]
fn a_leftover_card_chip_shows_the_phase_of_its_matched_events_child() {
    let page = seeded_root_page_of_status(
        &leftover_demo_status(),
        &[
            (&rfc3339_ago(600), child_started("demo", 5, 3, "work")),
            (
                &rfc3339_ago(500),
                box_started_in("demo", 3, Some("fix-pass-1")),
            ),
        ],
    );
    let card = section_html(&page, "Running");
    assert!(
        card.contains("<span class=\"chip\">fix pass 1</span>"),
        "{card}"
    );
    assert_eq!(pill_texts(&page, "Slots"), ["demo #17 · fix pass 1"]);
}

#[test]
fn a_leftover_card_whose_newest_box_started_is_recover_has_no_chip() {
    let page = seeded_root_page_of_status(
        &leftover_demo_status(),
        &[
            (&rfc3339_ago(600), child_started("demo", 5, 3, "work")),
            (
                &rfc3339_ago(500),
                box_started_in("demo", 3, Some("recover")),
            ),
        ],
    );
    let card = section_html(&page, "Running");
    assert!(card.contains("#17"), "{card}");
    assert!(!card.contains("chip"), "{card}");
}

#[test]
fn a_leftover_card_of_a_recover_child_has_no_chip() {
    let page = seeded_root_page_of_status(
        &leftover_demo_status(),
        &[
            (&rfc3339_ago(600), child_started("demo", 5, 3, "recover")),
            (
                &rfc3339_ago(500),
                box_started_in("demo", 3, Some("initial")),
            ),
        ],
    );
    let card = section_html(&page, "Running");
    assert!(card.contains("#17"), "{card}");
    assert!(!card.contains("chip"), "{card}");
    assert_eq!(pill_texts(&page, "Slots"), ["demo #17"]);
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

fn running_with_child_log(log: Option<&[u8]>) -> String {
    section_text(&page_with_child_log(log), "Running")
}

#[test]
fn a_running_cards_link_covers_its_line_and_not_its_peek() {
    let page = page_with_child_log(Some(b"one\ntwo\n"));
    let cards: Vec<_> = section_html(&page, "Running")
        .split("<li")
        .skip(1)
        .collect();
    assert_eq!(cards.len(), 1, "{page}");
    let card = cards[0];
    let at = card.find("<a href=\"").unwrap_or_else(|| panic!("{card}"));
    let line = card.find("<span class=\"run-line\">").unwrap();
    let peek = card.find("<pre class=\"peek\">").unwrap();
    let close = card.find("</a>").unwrap();
    assert!(at < line && line < close && close < peek, "{card}");
    assert_eq!(card.matches("<a ").count(), 1, "{card}");
    assert!(!card.contains("chip"), "{card}");
    let since = card
        .split("<span class=\"since\" data-since=")
        .nth(1)
        .unwrap_or_else(|| panic!("{card}"));
    let since = &since[..since.find("</span>").unwrap_or_else(|| panic!("{card}"))];
    assert!(since.ends_with("\">10m"), "{card}");
}

#[test]
fn a_linked_running_cards_overlay_covers_its_line_and_not_its_peek() {
    let status = Status {
        projects: vec![tracked_project("demo", "github")],
        ..demo_running_status()
    };
    let path = scratch("linked-peek").join("child.log");
    fs::write(&path, b"one\ntwo\n").unwrap();
    let started = (
        "2026-01-02T03:04:05Z",
        with_child_log(child_started("demo", 0, 1, "work"), path.to_str().unwrap()),
    );
    let page = seeded_root_page_of_status(&status, &[started]);
    let running = section_html(&page, "Running");
    let open = running
        .find("<div class=\"card\">")
        .unwrap_or_else(|| panic!("{running}"));
    let close = open
        + running[open..]
            .find("</div>")
            .unwrap_or_else(|| panic!("{running}"));
    let line = running.find("<span class=\"run-line\">").unwrap();
    let overlay = running.find("<a class=\"card-open\"").unwrap();
    let overlay_end = running[overlay..].find("</a>").unwrap() + overlay;
    let peek = running.find("<pre class=\"peek\">").unwrap();
    assert!(open < line && line < overlay, "{running}");
    assert!(overlay < overlay_end && overlay_end < close, "{running}");
    assert!(close < peek, "{running}");
}

#[test]
fn a_running_card_carries_the_epoch_second_it_started() {
    let started = ("2026-01-02T03:04:05Z", child_started("demo", 0, 1, "work"));
    let page = seeded_root_page_of_status(&demo_running_status(), &[started]);
    assert!(
        section_html(&page, "Running").contains("<span class=\"since\" data-since=\"1767323045\">"),
        "{page}"
    );
}

#[test]
fn an_unmatched_running_card_has_the_same_line_without_a_link() {
    let page = root_page_of_status(&demo_running_status());
    let running = section_html(&page, "Running");
    assert!(!running.contains("<a "), "{running}");
    assert!(running.contains("<span class=\"run-line\">"), "{running}");
}

#[test]
fn a_github_projects_child_links_its_issue_and_another_trackers_does_not() {
    let status = Status {
        children: vec![
            child_status(1, "demo", 0, "work", Some("42")),
            child_status(2, "other", 1, "work", Some("17")),
        ],
        projects: vec![
            tracked_project("demo", "github"),
            tracked_project("other", "gitlab"),
        ],
        ..status_with(2, vec![busy_slot(0, "demo", 1), busy_slot(1, "other", 2)])
    };
    let page = root_page_of_status(&status);
    let running = section_html(&page, "Running");
    assert!(
        running.contains(
            "<a href=\"https://github.com/owner/repo/issues/42\" target=\"_blank\" rel=\"noopener noreferrer\">#42<span class=\"visually-hidden\"> (opens in a new tab)</span></a>"
        ),
        "{running}"
    );
    assert!(running.contains("#17"), "{running}");
    assert!(!running.contains("/issues/17"), "{running}");
}

#[test]
fn a_linked_issue_does_not_nest_in_a_running_cards_own_link() {
    let status = Status {
        projects: vec![tracked_project("demo", "github")],
        ..demo_running_status()
    };
    let started = ("2026-01-02T03:04:05Z", child_started("demo", 0, 1, "work"));
    let page = seeded_root_page_of_status(&status, &[started]);
    let running = section_html(&page, "Running");
    assert!(
        running.contains(
            "<a href=\"https://github.com/owner/repo/issues/10\" target=\"_blank\" rel=\"noopener noreferrer\">#10<span class=\"visually-hidden\"> (opens in a new tab)</span></a>"
        ),
        "{running}"
    );
    assert!(
        running.contains("<a class=\"card-open\" href=\"/?open="),
        "{running}"
    );
    // No anchor opens inside another: each opens after the last has closed.
    let mut depth = 0;
    for piece in running.split('<') {
        if piece.starts_with("a ") {
            depth += 1;
            assert_eq!(depth, 1, "{running}");
        } else if piece.starts_with("/a>") {
            depth -= 1;
        }
    }
}

#[test]
fn an_open_history_row_with_a_linked_issue_labels_its_link_close_child_log() {
    let (started, ended) = (ago(300), ago(100));
    let root = root_with_events(&[
        history_started(started, "alpha", 1, "work"),
        history_ended(ended, "alpha", 1, 11, "complete"),
    ]);
    let status = Status {
        projects: vec![tracked_project("alpha", "github")],
        ..status_with(1, idle_slots(1))
    };
    status::write(&root, fixed_status_time(), &status).unwrap();
    let page = root_page_of_root_at(&root, &format!("/?open={}", child_id_of(1)));
    let section = section_html(&page, "History");
    assert!(
        section.contains("<a data-open href=\"/\" aria-label=\"Close Child log\">work</a>"),
        "{section}"
    );
    assert!(!section.contains("Open Child log"), "{section}");
}

#[test]
fn a_card_peeks_at_the_last_three_lines_of_its_child_log() {
    let running = running_with_child_log(Some(b"one\ntwo\nthree\nfour\nfive\n"));
    assert_eq!(running, "demo #10 work 10m three four five");
}

#[test]
fn a_peek_shows_markup_in_a_log_line_as_text() {
    let running = running_with_child_log(Some(b"<b>bold</b> & \"quoted\"\n"));
    assert!(
        running.ends_with("10m <b>bold</b> & \"quoted\""),
        "{running}"
    );
}

#[test]
fn a_peek_reads_only_the_last_four_kib_and_drops_the_partial_line_it_starts_in() {
    let mut log = b"first\nsecond\n".to_vec();
    log.extend(std::iter::repeat_n(b'x', 5_000));
    log.extend_from_slice(b"\ntail one\n");
    let running = running_with_child_log(Some(&log));
    assert_eq!(running, "demo #10 work 10m tail one");
}

#[test]
fn a_peek_is_dropped_when_the_last_four_kib_hold_no_line_break() {
    let mut log = b"first\n".to_vec();
    log.extend(std::iter::repeat_n(b'x', 5_000));
    let running = running_with_child_log(Some(&log));
    assert_eq!(running, "demo #10 work 10m");
}

// A claimed Child that has not started yet has no Child log, so it has nothing to peek at.
#[test]
fn a_child_with_no_child_log_has_no_peek() {
    let status = Status {
        children: vec![unstarted(child_status(1, "demo", 0, "work", Some("10")))],
        ..status_with(1, vec![busy_slot(0, "demo", 1)])
    };
    let claimed = child_claimed_event("demo", 0, 1, "10");
    let page = seeded_page_of_status(&status, &[("2026-01-02T03:00:00Z", claimed)], "/");
    assert_eq!(section_text(&page, "Running"), "demo #10 work");
    assert!(!page.contains("<pre"), "{page}");
}

#[test]
fn a_missing_or_empty_child_log_has_no_peek() {
    for log in [None, Some(&b""[..])] {
        let running = running_with_child_log(log);
        assert_eq!(running, "demo #10 work 10m");
    }
}

#[test]
fn a_blank_child_log_has_no_peek() {
    for log in [&b"\n"[..], b"\n\n", b"  \n\n"] {
        let page = page_with_child_log(Some(log));
        assert!(!page.contains("class=\"peek\""), "{page}");
    }
}

#[test]
fn a_child_log_that_is_a_directory_has_no_peek() {
    let page = page_with_child_log_at(&scratch("peek-dir"));
    assert_eq!(section_text(&page, "Running"), "demo #10 work 10m");
    assert!(!page.contains("class=\"peek\""), "{page}");
}

#[test]
fn a_leftover_card_peeks_at_its_events_childs_log() {
    let path = scratch("peek").join("child.log");
    fs::write(&path, b"one\ntwo\n").unwrap();
    let at = rfc3339_ago(600);
    let started = (
        at.as_str(),
        with_child_log(child_started("demo", 5, 3, "work"), path.to_str().unwrap()),
    );
    let page = seeded_root_page_of_status(&leftover_demo_status(), &[started]);
    assert_eq!(section_text(&page, "Running"), "demo #17 10m one two");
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

/// The `/` page of the Dashboard serving `root`.
fn root_page_of_root(root: &PathBuf) -> String {
    root_page_of_root_at(root, "/")
}

/// The page at `path` of the Dashboard serving `root`.
fn root_page_of_root_at(root: &PathBuf, path: &str) -> String {
    let dashboard = dashboard_serving(root, path);
    let response = dashboard.get(path);
    assert!(response.starts_with("HTTP/1.1 200"), "{response}");
    body_of(&response).to_string()
}

#[test]
fn the_history_lists_children_by_when_they_ended_newest_first() {
    let root = root_with_events(&[
        history_started(ago(700), "eps", 5, "work"),
        history_started(ago(600), "alpha", 1, "work"),
        history_started(ago(300), "beta", 2, "work"),
        history_started(ago(250), "gamma", 3, "work"),
        history_started(ago(240), "delta", 4, "work"),
        history_ended(ago(200), "beta", 2, 22, "complete"),
        history_ended(ago(150), "delta", 4, 44, "complete"),
        history_ended(ago(150), "gamma", 3, 33, "complete"),
        history_ended(ago(100), "alpha", 1, 11, "complete"),
        // Closed by a leftover event, so placed by the time it was gone, not by its row's own end.
        (
            ago(50),
            Event::LeftoverChildGone {
                project: "eps".into(),
                slot: 1,
                child: 5,
                child_id: Some(child_id_of(5)),
                child_log: "/logs/eps-5.log".into(),
                issue: Some("55".into()),
            },
        ),
    ]);
    let page = root_page_of_root(&root);
    let rows = pill_texts(&page, "History");
    assert_eq!(rows.len(), 5, "{rows:?}");
    // Those that ended together keep start order: gamma started before delta.
    for (row, wanted) in rows.iter().zip([
        "eps #55 work",
        "alpha #11 work",
        "gamma #33 work",
        "delta #44 work",
        "beta #22 work",
    ]) {
        assert!(row.contains(wanted), "{wanted}: {rows:?}");
    }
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

/// The issue numbers of the History rows a page shows, in order.
fn history_numbers(page: &str) -> Vec<u32> {
    pill_texts(page, "History")
        .iter()
        .map(|row| {
            let number = row.split('#').nth(1).unwrap_or_else(|| panic!("{row}"));
            number.split(' ').next().unwrap().parse().unwrap()
        })
        .collect()
}

#[test]
fn the_history_shows_a_hundred_children_and_an_older_link_to_the_next_hundred() {
    let root = root_with_events(&demo_children(250));
    let dashboard = Dashboard::start(&root, &["--listen", "127.0.0.1:0"]);
    let page = body_of(&dashboard.get("/")).to_string();
    assert_eq!(
        history_numbers(&page),
        (1150..1250).rev().collect::<Vec<_>>()
    );
    let href = older_href(&page).unwrap_or_else(|| panic!("{page}"));
    let second = body_of(&dashboard.get(&href)).to_string();
    assert_eq!(
        history_numbers(&second),
        (1050..1150).rev().collect::<Vec<_>>()
    );
    let third = body_of(&dashboard.get(&older_href(&second).unwrap())).to_string();
    assert_eq!(
        history_numbers(&third),
        (1000..1050).rev().collect::<Vec<_>>()
    );
    assert_eq!(older_href(&third), None, "{third}");
}

/// The issue numbers of every page from the first, following the Older link to the end.
fn paged_history_numbers(dashboard: &Dashboard, first: &str) -> Vec<Vec<u32>> {
    let mut pages = Vec::new();
    let mut path = Some(first.to_string());
    while let Some(next) = path {
        let page = body_of(&dashboard.get(&next)).to_string();
        pages.push(history_numbers(&page));
        path = older_href(&page);
        assert!(pages.len() < 50, "the Older link never ends");
    }
    pages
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
    let dashboard = Dashboard::start(&root, &["--listen", "127.0.0.1:0"]);
    let everything = paged_history_numbers(&dashboard, "/?size=1000").concat();
    assert_eq!(
        everything,
        [101, 102, 103, 106, 107, 110, 108, 104, 105, 109],
        "the newest ended first, ties by identity"
    );
    for size in 1..=4 {
        let pages = paged_history_numbers(&dashboard, &format!("/?size={size}"));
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
    let dashboard = Dashboard::start(&root, &["--listen", "127.0.0.1:0"]);
    let shown = |query: &str| history_numbers(body_of(&dashboard.get(&format!("/{query}")))).len();
    assert_eq!(shown("?size=5000"), 1000);
    assert_eq!(shown("?size=99999999999999999999999"), 1000);
    assert_eq!(shown("?size=7"), 7);
    for bad in ["0", "", "-5", "ten", "7.5"] {
        assert_eq!(shown(&format!("?size={bad}")), 100, "size={bad}");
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
    let dashboard = Dashboard::start(&root, &["--listen", "127.0.0.1:0"]);
    let first = history_numbers(body_of(&dashboard.get("/")));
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
        let page = body_of(&dashboard.get(&format!("/?before={bad}"))).to_string();
        assert_eq!(history_numbers(&page), first, "before={bad}");
    }
}

#[test]
fn the_history_older_link_keeps_every_other_parameter_and_the_last_page_has_none() {
    let root = root_with_events(&demo_children(30));
    let dashboard = Dashboard::start(&root, &["--listen", "127.0.0.1:0"]);
    let query = format!(
        "?project=demo&failed=1&look=ledger&theme=dark&tz=60&size=10&open={}&junk",
        child_id_of(5)
    );
    let page = body_of(&dashboard.get(&format!("/{query}"))).to_string();
    assert_eq!(
        history_numbers(&page),
        Vec::<u32>::new(),
        "all complete: {page}"
    );
    let query = query.replace("&failed=1", "");
    let page = body_of(&dashboard.get(&format!("/{query}"))).to_string();
    assert_eq!(
        history_numbers(&page),
        (1020..1030).rev().collect::<Vec<_>>()
    );
    let href = older_href(&page).unwrap_or_else(|| panic!("{page}"));
    assert_eq!(href, format!("/{query}&before={}", child_id_of(20)));
    // A filter chosen on an older page starts History over from its newest row.
    let second = body_of(&dashboard.get(&href)).to_string();
    assert_eq!(
        history_numbers(&second),
        (1010..1020).rev().collect::<Vec<_>>()
    );
    // The heading row: Events, All, the Project, failures only.
    let filters = &hrefs(&second, "History")[..4];
    assert_eq!(filters[0], "/events");
    for link in &filters[1..] {
        assert!(
            link.contains("size=10") && !link.contains("before="),
            "{link}"
        );
    }
    // The last page, and a page that fills exactly, have no link.
    let last = format!("/?project=demo&size=10&before={}", child_id_of(10));
    let last = body_of(&dashboard.get(&last)).to_string();
    assert_eq!(
        history_numbers(&last),
        (1000..1010).rev().collect::<Vec<_>>()
    );
    assert_eq!(older_href(&last), None, "{last}");
    let exact = body_of(&dashboard.get("/?size=30")).to_string();
    assert_eq!(history_numbers(&exact).len(), 30);
    assert_eq!(older_href(&exact), None, "{exact}");
}

#[test]
fn a_known_before_with_nothing_older_says_so_instead_of_that_no_child_finished() {
    let root = root_with_events(&demo_children(30));
    let dashboard = Dashboard::start(&root, &["--listen", "127.0.0.1:0"]);
    let page =
        body_of(&dashboard.get(&format!("/?before={}&theme=dark", child_id_of(0)))).to_string();
    let section = section_html(&page, "History");
    assert!(!section.contains("No Child has finished yet."), "{section}");
    assert!(
        section.contains("<p>No older Child. <a href=\"/?theme=dark\">Newest</a></p>"),
        "{section}"
    );
    // The History stylesheet strips link decoration from `> p:first-of-type a`, so "Newest" must
    // follow the filter paragraph or it would lose its underline.
    let newest = section.find("<p>No older Child.").unwrap();
    assert!(section[..newest].contains("<p>"), "{section}");
}

#[test]
fn the_history_older_link_is_marked_for_the_script_and_serves_the_older_page_plain() {
    let root = root_with_events(&demo_children(150));
    let dashboard = Dashboard::start(&root, &["--listen", "127.0.0.1:0"]);
    let page = body_of(&dashboard.get("/?theme=dark&size=20")).to_string();
    let link = format!(
        "<a data-older href=\"/?theme=dark&amp;size=20&amp;before={}\">Older</a>",
        child_id_of(130)
    );
    // Inside the section the script refreshes, below the rows, so a refresh swaps it with them.
    let section = section_html(&page, "History");
    assert!(
        section
            .trim_end()
            .ends_with(&format!("</ul>\n<p>{link}</p>")),
        "{section}"
    );
    // The script's click handler loads it in place unless History is capped, when the browser
    // loads the older page and keeps its own history; a refresh of that page keeps `before`
    // with the rest of the query.
    let script = dashboard.get("/");
    assert!(
        script.contains("link.hasAttribute('data-older')"),
        "{script}"
    );
    assert!(script.contains("loadOlder(link)"), "{script}");
    assert!(script.contains("[data-capped]"), "{script}");
    assert!(
        script.contains("location.search.slice(1).split('&')"),
        "{script}"
    );
    // A plain GET of the link, as a browser with the script off sends it, serves the older page.
    let older = body_of(&dashboard.get(&older_href(&page).unwrap())).to_string();
    assert_eq!(
        history_numbers(&older),
        (1110..1130).rev().collect::<Vec<_>>()
    );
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

#[test]
fn through_renders_the_history_down_to_that_child_whatever_the_size_under_one_heading_a_day() {
    let logs = scratch("through-logs");
    let root = root_with_events(&children_four_to_a_day(60, &logs));
    let dashboard = Dashboard::start(&root, &["--listen", "127.0.0.1:0"]);
    let page =
        body_of(&dashboard.get(&format!("/?size=20&through={}", child_id_of(10)))).to_string();
    assert_eq!(
        history_numbers(&page),
        (1010..1060).rev().collect::<Vec<_>>()
    );
    // Children 10 to 59 start on the third to the fifteenth day, four to a day.
    let section = section_html(&page, "History");
    assert_eq!(section.matches("<h3>").count(), 13, "{section}");
}

#[test]
fn through_with_an_open_child_deep_in_the_rows_shows_that_childs_log() {
    let logs = scratch("through-open");
    fs::write(logs.join("demo-15.log"), "deep log line\n").unwrap();
    let root = root_with_events(&children_four_to_a_day(60, &logs));
    let dashboard = Dashboard::start(&root, &["--listen", "127.0.0.1:0"]);
    let page = body_of(&dashboard.get(&format!(
        "/?size=20&through={}&open={}",
        child_id_of(10),
        child_id_of(15)
    )))
    .to_string();
    let section = section_html(&page, "History");
    assert_eq!(section.matches("<pre data-log=\"").count(), 1, "{section}");
    let row = section
        .split("<li ")
        .find(|row| row.contains(&format!("data-key=\"{}\"", child_id_of(15))))
        .unwrap_or_else(|| panic!("{section}"));
    assert!(row.contains("<pre data-log=\""), "{row}");
}

#[test]
fn paging_the_history_leaves_the_projects_it_offers_those_of_every_ended_child() {
    let mut events = vec![
        history_started(ago(200_000), "zeta", 900, "work"),
        history_ended(ago(199_990), "zeta", 900, 9, "complete"),
    ];
    events.extend(demo_children(120));
    let root = root_with_events(&events);
    let dashboard = Dashboard::start(&root, &["--listen", "127.0.0.1:0"]);
    for path in ["/", "/?size=10"] {
        let page = body_of(&dashboard.get(path)).to_string();
        assert!(!page.contains("zeta #"), "{path}: zeta is on an older page");
        assert!(
            hrefs(&page, "History")
                .iter()
                .any(|href| href.ends_with("project=zeta")),
            "{path}: {page}"
        );
    }
}

#[test]
fn the_history_filters_to_the_project_in_the_query() {
    let root = root_with_events(&[
        history_started(ago(600), "alpha", 1, "work"),
        history_started(ago(300), "beta", 2, "work"),
        history_ended(ago(200), "beta", 2, 22, "complete"),
        history_ended(ago(100), "alpha", 1, 11, "complete"),
    ]);
    let page = root_page_of_root_at(&root, "/?project=beta");
    let rows = pill_texts(&page, "History");
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert!(rows[0].contains("beta #22 work"), "{rows:?}");
}

#[test]
fn the_history_with_failed_1_shows_only_failures() {
    let mut neutral = child_ended_event("alpha", 3, "/logs/alpha-3.log", None, &[]);
    let Event::ChildEnded { issue, reason, .. } = &mut neutral else {
        unreachable!("not a ChildEnded event")
    };
    *issue = Some("33".into());
    *reason = Some("nothing-to-do".into());
    let neutral = (ago(100), neutral);
    let root = root_with_events(&[
        history_started(ago(900), "alpha", 1, "work"),
        history_started(ago(800), "alpha", 2, "work"),
        history_started(ago(700), "alpha", 3, "work"),
        history_ended(ago(300), "alpha", 1, 11, "complete"),
        history_ended(ago(200), "alpha", 2, 22, "failed"),
        neutral,
    ]);
    let page = root_page_of_root_at(&root, "/?failed=1");
    let rows = pill_texts(&page, "History");
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert!(rows[0].contains("alpha #22 work"), "{rows:?}");

    let page = root_page_of_root_at(&root, "/?failed=true");
    assert_eq!(pill_texts(&page, "History").len(), 3, "only 1 turns it on");
}

#[test]
fn the_history_filters_by_project_and_failure_together_before_capping_at_100() {
    let mut lines = Vec::new();
    // 201 failures (the page holds 100) of alpha, under three newer rows that each miss one of the filters.
    for child in 0..201u32 {
        let back = 10_000 - u64::from(child) * 10;
        lines.push(history_started(ago(back + 5), "alpha", child, "work"));
        lines.push(history_ended(
            ago(back),
            "alpha",
            child,
            1000 + child,
            "failed",
        ));
    }
    for (child, project, outcome) in [
        (500, "alpha", "complete"),
        (501, "beta", "failed"),
        (502, "beta", "complete"),
    ] {
        lines.push(history_started(ago(60), project, child, "work"));
        lines.push(history_ended(ago(50), project, child, 2000, outcome));
    }
    let root = root_with_events(&lines);

    let page = root_page_of_root_at(&root, "/?project=alpha&failed=1");
    let rows = pill_texts(&page, "History");
    assert_eq!(rows.len(), 100, "{}", rows.len());
    assert!(rows[0].contains("alpha #1200 work failed"), "{}", rows[0]);
    assert!(rows[99].contains("alpha #1101 work failed"), "{}", rows[99]);
    assert!(!page.contains("#2000 "), "{page}");
}

/// A History of one finished Child in each of `alpha` and `beta`; alpha's failed.
fn two_project_history() -> PathBuf {
    root_with_events(&[
        history_started(ago(600), "alpha", 1, "work"),
        history_started(ago(300), "beta", 2, "work"),
        history_ended(ago(200), "beta", 2, 22, "complete"),
        history_ended(ago(100), "alpha", 1, 11, "failed"),
    ])
}

#[test]
fn the_history_links_each_project_and_failures_keeping_the_other_parameters() {
    let root = two_project_history();
    let page = root_page_of_root_at(&root, "/?tz=+02:00&theme=dark&open=x/1/y");
    assert_eq!(
        hrefs(&page, "History")[..5],
        [
            "/events",
            "/?tz=+02:00&amp;theme=dark&amp;open=x/1/y",
            "/?tz=+02:00&amp;theme=dark&amp;open=x/1/y&amp;project=alpha",
            "/?tz=+02:00&amp;theme=dark&amp;open=x/1/y&amp;project=beta",
            "/?tz=+02:00&amp;theme=dark&amp;open=x/1/y&amp;failed=1",
        ],
        "{page}"
    );
    let section = section_html(&page, "History");
    assert_eq!(section.matches("<p>").count(), 1, "{section}");
    assert!(
        section.contains("<p><a href=\"/events\">All events</a> <a href="),
        "{section}"
    );
    for label in ["All", "alpha", "beta", "failures only"] {
        assert!(section.contains(&format!(">{label}</a>")), "{section}");
    }
}

/// The labels of the History links marked as the current filter.
fn active_filters(page: &str) -> Vec<String> {
    section_html(page, "History")
        .split("<a ")
        .skip(1)
        .filter(|link| {
            link.split('>')
                .next()
                .unwrap()
                .contains("aria-current=\"true\"")
        })
        .map(|link| {
            let text = link.split_once('>').unwrap().1;
            text.split('<').next().unwrap().to_string()
        })
        .collect()
}

#[test]
fn the_history_marks_the_active_filters() {
    let root = two_project_history();
    let active = |path| active_filters(&root_page_of_root_at(&root, path));
    assert_eq!(active("/"), ["All"]);
    assert_eq!(active("/?project=beta"), ["beta"]);
    assert_eq!(active("/?failed=1"), ["All", "failures only"]);
    assert_eq!(
        active("/?project=alpha&failed=1"),
        ["alpha", "failures only"]
    );
    assert_eq!(active("/?failed=true"), ["All"]);
}

#[test]
fn the_active_failures_link_drops_failed_and_all_projects_drops_project() {
    let root = two_project_history();
    let page = root_page_of_root_at(&root, "/?theme=dark&project=alpha&failed=1");
    assert_eq!(
        hrefs(&page, "History")[..5],
        [
            "/events",
            "/?theme=dark&amp;failed=1",
            "/?theme=dark&amp;failed=1&amp;project=alpha",
            "/?theme=dark&amp;failed=1&amp;project=beta",
            "/?theme=dark&amp;project=alpha",
        ],
        "{page}"
    );
}

#[test]
fn the_project_links_stay_when_one_is_chosen_and_a_non_plain_name_has_none() {
    let root = root_with_events(&[
        history_started(ago(600), "alpha", 1, "work"),
        history_started(ago(300), "a b", 2, "work"),
        history_ended(ago(200), "a b", 2, 22, "complete"),
        history_ended(ago(100), "alpha", 1, 11, "complete"),
    ]);
    let page = root_page_of_root_at(&root, "/?project=alpha");
    let links = hrefs(&page, "History");
    assert_eq!(links.len(), 5, "{links:?}");
    assert!(links[2].ends_with("project=alpha"), "{links:?}");
    assert!(
        links[4].contains("open=01945f2c-0000-7000-8000-000000000001"),
        "{links:?}"
    );
}

#[test]
fn a_filter_that_matches_nothing_says_so_and_keeps_the_links() {
    let root = two_project_history();
    let page = root_page_of_root_at(&root, "/?project=beta&failed=1");
    let section = section_text(&page, "History");
    assert!(section.contains("No finished Child matches."), "{section}");
    assert!(!section.contains("No Child has finished yet."), "{section}");
    assert!(pill_texts(&page, "History").is_empty());
    assert_eq!(hrefs(&page, "History").len(), 5, "{page}");

    let page = root_page_of_root_at(&root, "/?project=nobody");
    assert!(page.contains("No finished Child matches."), "{page}");
}

#[test]
fn the_history_leaves_out_children_that_never_started_and_ends_leftovers() {
    let root = root_with_events(&[
        history_started(ago(900), "alpha", 1, "work"),
        (
            ago(300),
            Event::LeftoverChildGone {
                project: "alpha".into(),
                slot: 1,
                child: 1,
                child_id: Some(child_id_of(1)),
                child_log: "/logs/alpha-1.log".into(),
                issue: Some("5".into()),
            },
        ),
        (ago(200), child_not_started_event("beta", 9)),
    ]);
    let page = root_page_of_root(&root);
    let rows = pill_texts(&page, "History");
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert!(rows[0].contains("alpha #5 work"), "{rows:?}");
    assert!(!page.contains("beta"), "{page}");
}

#[test]
fn the_history_groups_rows_under_today_and_yesterday() {
    let day = seconds_now() / 86_400;
    let today_noon = day * 86_400 + 43_200;
    let root = root_with_events(&[
        history_started(today_noon - 60, "alpha", 2, "work"),
        history_ended(today_noon, "alpha", 2, 11, "complete"),
        history_started(today_noon - 86_400 - 60, "beta", 1, "work"),
        history_ended(today_noon - 86_400, "beta", 1, 22, "complete"),
    ]);
    let text = section_text(&root_page_of_root(&root), "History");
    let position = |needle: &str| {
        text.find(needle)
            .unwrap_or_else(|| panic!("no {needle} in {text}"))
    };
    // The server reads its own clock; if UTC midnight passed meanwhile, alpha's day is
    // already Yesterday there.
    if seconds_now() / 86_400 != day {
        assert!(position("Yesterday") < position("alpha #11"), "{text}");
        return;
    }
    assert!(position("Today") < position("alpha #11"), "{text}");
    assert!(position("alpha #11") < position("Yesterday"), "{text}");
    assert!(position("Yesterday") < position("beta #22"), "{text}");
}

#[test]
fn the_history_headings_follow_the_finish_day_so_each_day_appears_once() {
    let day = seconds_now() / 86_400;
    let midnight = day * 86_400;
    // Both start yesterday; child 2 finishes yesterday and child 1 today, so only a finish-day
    // heading separates them.
    let root = root_with_events(&[
        history_started(midnight - 3_600, "alpha", 1, "work"),
        history_started(midnight - 1_800, "alpha", 2, "work"),
        history_ended(midnight - 900, "alpha", 2, 22, "complete"),
        history_ended(midnight + 60, "alpha", 1, 11, "complete"),
    ]);
    let text = section_text(&root_page_of_root(&root), "History");
    // The server reads its own clock; if UTC midnight passed meanwhile, the days shifted.
    if seconds_now() / 86_400 != day {
        return;
    }
    assert_eq!(text.matches("Today").count(), 1, "{text}");
    assert_eq!(text.matches("Yesterday").count(), 1, "{text}");
    assert!(text.find("Today") < text.find("alpha #11"), "{text}");
    assert!(text.find("alpha #11") < text.find("Yesterday"), "{text}");
    assert!(text.find("Yesterday") < text.find("alpha #22"), "{text}");
}

#[test]
fn the_history_dates_and_times_are_at_the_requested_offset() {
    // Far from today, so the heading is a weekday whatever the server's clock says.
    let epoch_of_2020_01_15 = 1_579_046_400;
    let root = root_with_events(&[
        history_started(epoch_of_2020_01_15 + 23 * 3600 + 1200, "alpha", 1, "work"),
        history_ended(
            epoch_of_2020_01_15 + 23 * 3600 + 1800,
            "alpha",
            1,
            11,
            "complete",
        ),
    ]);
    let dashboard = Dashboard::start(&root, &["--listen", "127.0.0.1:0"]);
    let history_at = |path: &str| {
        let response = dashboard.get(path);
        assert!(response.starts_with("HTTP/1.1 200"), "{response}");
        let body = body_of(&response);
        (
            section_text(body, "History"),
            section_html(body, "History").to_string(),
        )
    };
    let (utc, utc_html) = history_at("/");
    assert!(utc.contains("Wednesday 15 January"), "{utc}");
    assert!(
        utc_html.contains("title=\"started 23:20\">23:30</time>"),
        "{utc_html}"
    );
    let (east, east_html) = history_at("/?tz=60");
    assert!(east.contains("Thursday 16 January"), "{east}");
    assert!(
        east_html.contains("title=\"started 00:20\">00:30</time>"),
        "{east_html}"
    );
}

#[test]
fn the_history_links_an_http_pull_request_and_not_a_javascript_one() {
    let ended = |child: u32, url: &str| {
        let mut event = child_ended_event(
            "demo",
            u64::from(child),
            &format!("/logs/demo-{child}.log"),
            Some("complete"),
            &[],
        );
        let Event::ChildEnded { pr_url, .. } = &mut event else {
            unreachable!("not a ChildEnded event")
        };
        *pr_url = Some(url.into());
        (ago(10), event)
    };
    let root = root_with_events(&[
        history_started(ago(20), "demo", 1, "work"),
        history_started(ago(20), "demo", 2, "work"),
        ended(1, "https://example.test/pull/1"),
        ended(2, "javascript:alert(1)"),
    ]);
    let page = root_page_of_root(&root);
    let history = section_html(&page, "History");
    assert!(
        history.contains("<a data-pr href=\"https://example.test/pull/1\" target=\"_blank\" rel=\"noopener noreferrer\">PR<span class=\"visually-hidden\"> (opens in a new tab)</span></a>"),
        "{history}"
    );
    assert_eq!(history.matches(">PR<span").count(), 1, "{history}");
    assert!(!history.contains("javascript"), "{history}");
}

/// A Status with a Project, so the Headline and Projects sections both have something to show.
fn a_status_with_a_project() -> Status {
    status_of_projects(vec![project_status("demo")])
}

/// The `/` page of a Dashboard over a State root whose status file decodes and whose Events
/// database `prepare` sets up (or leaves out).
fn root_page_over_database(label: &str, prepare: impl FnOnce(&Path)) -> String {
    let root = scratch(label);
    status::write(&root, fixed_status_time(), &a_status_with_a_project()).unwrap();
    prepare(&root);
    root_page_of_root(&root)
}

/// What a History that explains in place shows: the explanation, no rows, and the status file's
/// sections still rendered.
fn assert_history_explains(page: &str, explanation: &str) {
    let text = section_text(page, "History");
    assert!(text.contains(explanation), "{text}");
    assert!(pill_texts(page, "History").is_empty(), "{page}");
    assert!(!text.contains("No Child has finished yet."), "{text}");
    assert!(has_section(page, "Headline"), "{page}");
    assert!(has_section(page, "Projects"), "{page}");
}

#[test]
fn the_history_with_no_events_database_says_so_and_the_rest_of_the_ledger_stands() {
    let page = root_page_over_database("history-no-database", |_| {});
    assert_history_explains(&page, "No Events database");
}

#[test]
fn the_history_over_a_database_that_cannot_be_opened_says_why() {
    let page = root_page_over_database("history-unopenable", |root| {
        fs::write(
            root.join("katabatic.db"),
            "this is not a database".repeat(100),
        )
        .unwrap();
    });
    assert_history_explains(&page, "The Events database cannot be opened: ");
}

#[test]
fn the_history_over_a_database_without_its_views_names_them() {
    let page = root_page_over_database("history-no-views", |root| {
        let db = rusqlite::Connection::open(root.join("katabatic.db")).unwrap();
        db.execute_batch("CREATE TABLE unrelated (x)").unwrap();
    });
    assert_history_explains(&page, "lacks the events_v1 and children_v1 views");
}

#[test]
fn the_projects_page_shows_the_status_files_cards_whatever_the_events_database_is() {
    let projects_page = |label: &str, prepare: &dyn Fn(&Path)| {
        let root = scratch(label);
        status::write(&root, fixed_status_time(), &a_status_with_a_project()).unwrap();
        prepare(&root);
        let dashboard = dashboard_with_actions_at(&root);
        let response = dashboard.get("/projects");
        assert!(response.starts_with("HTTP/1.1 200"), "{label}: {response}");
        // Each start makes its own token, and each State root its own name.
        let (before, rest) = body_of(&response)
            .split_once("name=\"token\" value=\"")
            .unwrap();
        let token = rest.split_once('"').unwrap().0;
        (before.to_string() + &rest.replace(token, "")).replace(&root.display().to_string(), "ROOT")
    };
    let healthy = projects_page("projects-healthy-database", &|root| {
        let db = rusqlite::Connection::open(root.join("katabatic.db")).unwrap();
        db.execute_batch(
            "CREATE TABLE e (x); CREATE VIEW events_v1 AS SELECT * FROM e; \
             CREATE VIEW children_v1 AS SELECT * FROM e",
        )
        .unwrap();
    });
    assert!(healthy.contains(CARD), "{healthy}");
    type Prepare<'a> = &'a dyn Fn(&Path);
    let shapes: [(&str, Prepare); 2] = [
        ("projects-no-database", &|_| {}),
        ("projects-no-views", &|root| {
            let db = rusqlite::Connection::open(root.join("katabatic.db")).unwrap();
            db.execute_batch("CREATE TABLE unrelated (x)").unwrap();
        }),
    ];
    for (label, prepare) in shapes {
        assert_eq!(projects_page(label, prepare), healthy, "{label}");
    }
}

#[test]
fn the_history_follows_the_ledger_when_the_status_file_decodes() {
    let root = root_with_events(&[
        history_started(ago(20), "demo", 1, "work"),
        history_ended(ago(10), "demo", 1, 7, "complete"),
    ]);
    status::write(&root, fixed_status_time(), &a_status_with_a_project()).unwrap();
    let page = root_page_of_root(&root);
    assert!(has_section(&page, "Headline"), "{page}");
    assert!(
        page.find(&section_open("Projects")).unwrap()
            < page.find(&section_open("History")).unwrap(),
        "{page}"
    );
    assert_eq!(pill_texts(&page, "History").len(), 1, "{page}");
}

#[test]
fn the_history_escapes_what_the_events_say() {
    let root = root_with_events(&[
        history_started(ago(20), "<script>p</script>", 1, "<i>k</i>"),
        history_ended(ago(10), "<script>p</script>", 1, 7, "<b>done</b>"),
    ]);
    let page = root_page_of_root(&root);
    let history = section_html(&page, "History");
    assert!(!history.contains("<script>"), "{history}");
    assert!(!history.contains("<i>"), "{history}");
    assert!(!history.contains("<b>"), "{history}");
    let text = section_text(&page, "History");
    assert!(text.contains("<script>p</script> #7 <i>k</i>"), "{text}");
    assert!(text.contains("<b>done</b>"), "{text}");
}

const HALF_HOUR: i64 = 1_800;

fn unix_now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64
}

/// Start of the half hour now falls in.
fn current_half_hour() -> i64 {
    unix_now().div_euclid(HALF_HOUR) * HALF_HOUR
}

/// `HH:MM–HH:MM UTC` for the half hour starting at `start`.
fn half_hour_range(start: i64) -> String {
    half_hour_range_at(start, None)
}

/// The half hour starting at `start` as the page labels it: UTC, or at `tz` minutes east of UTC.
fn half_hour_range_at(start: i64, tz: Option<i64>) -> String {
    let clock = |secs: i64| {
        let of_day = (secs + tz.unwrap_or(0) * 60).rem_euclid(86_400);
        format!("{:02}:{:02}", of_day / 3_600, of_day % 3_600 / 60)
    };
    let suffix = if tz.is_some() { "" } else { " UTC" };
    format!("{}–{}{suffix}", clock(start), clock(start + HALF_HOUR))
}

/// The Last 24 hours page for `events` (see `write_events`), served beside a status file whose Pool
/// has `pool` Slots.
fn usage_page(events: &[(i64, Event)], pool: u64) -> String {
    let root = scratch("usage");
    write_events(&root, events);
    status::write(
        &root,
        fixed_status_time(),
        &status_with(pool, idle_slots(pool)),
    )
    .unwrap();
    root_page_in(&root)
}

/// Writes `events`, each as of its Unix time, in time order through the writer under `root`.
fn write_events(root: &Path, events: &[(i64, Event)]) {
    // A Katabatic that has run and recorded nothing yet still has a database.
    drop(
        katabatic::events_database::open(&root.join(katabatic::events_database::FILE_NAME))
            .unwrap(),
    );
    let mut sorted: Vec<_> = events.iter().collect();
    sorted.sort_by_key(|(at, _)| *at);
    seed_events_at(
        root,
        sorted.into_iter().map(|(at, event)| {
            (
                UNIX_EPOCH + Duration::from_secs(u64::try_from(*at).unwrap()),
                event,
            )
        }),
    );
}

/// The identity is the Project's and the number's together: Children of different Projects share
/// a number, and the database keys them by identity.
fn usage_child_id(project: &str, child: u64) -> String {
    format!("{project}-{child}")
}

fn usage_started(at: i64, project: &str, child: u64) -> (i64, Event) {
    (
        at,
        with_child_id(
            child_started(project, 1, child, "work"),
            &usage_child_id(project, child),
        ),
    )
}

fn usage_ended(at: i64, project: &str, child: u64) -> (i64, Event) {
    let log = format!("/var/lib/katabatic/projects/{project}/logs/child-{child}.log");
    (
        at,
        with_child_id(
            child_ended_event(project, child, &log, Some("complete"), &[]),
            &usage_child_id(project, child),
        ),
    )
}

/// The `<li>` of the bar for the half hour starting at `start`.
fn bar_item(page: &str, start: i64) -> String {
    let range = format!("{}:", half_hour_range(start));
    section_html(page, "Last 24 hours")
        .split("<li")
        .skip(1)
        .map(|item| format!("<li{}", item.split("</li>").next().unwrap()))
        .find(|item| visible_text(item).starts_with(&range))
        .unwrap_or_else(|| panic!("no bar for {range} in {page}"))
}

/// The text of the bar for the half hour starting at `start`.
fn bar_text(page: &str, start: i64) -> String {
    visible_text(&bar_item(page, start))
}

/// The `(data-colour, height)` of each fill in the bar for the half hour starting at `start`.
/// Like `colours_of`, reads attributes because a colour and a height have no visible text.
fn fills_of(page: &str, start: i64) -> Vec<(String, String)> {
    let item = bar_item(page, start);
    let attribute = |fill: &str, name: &str| {
        let value = fill.split_once(name).unwrap().1;
        value.split('"').next().unwrap().to_string()
    };
    item.split("<i ")
        .skip(1)
        .map(|fill| {
            (
                attribute(fill, "data-colour=\""),
                attribute(fill, "height:").trim_end_matches('%').to_string(),
            )
        })
        .collect()
}

#[test]
fn a_finished_child_fills_each_whole_past_half_hour_it_ran_through() {
    let current = current_half_hour();
    let page = usage_page(
        &[
            usage_started(current - 4 * HALF_HOUR, "demo", 1),
            usage_ended(current - 2 * HALF_HOUR - 900, "demo", 1),
        ],
        2,
    );
    assert_eq!(
        bar_text(&page, current - 4 * HALF_HOUR),
        format!(
            "{}: 1.0 busy Slots (demo 1.0)",
            half_hour_range(current - 4 * HALF_HOUR)
        )
    );
    assert_eq!(
        bar_text(&page, current - 3 * HALF_HOUR),
        format!(
            "{}: 0.5 busy Slots (demo 0.5)",
            half_hour_range(current - 3 * HALF_HOUR)
        )
    );
}

#[test]
fn usage_still_renders_when_the_status_file_cannot_be_shown() {
    let current = current_half_hour();
    let start = current - 3 * HALF_HOUR;
    let root = scratch("usage-without-status");
    write_events(
        &root,
        &[
            usage_started(start, "demo", 1),
            usage_ended(start + 900, "demo", 1),
        ],
    );
    let page = root_page_in(&root);
    assert!(
        visible_text(&page).contains("No status file in this State root"),
        "{page}"
    );
    assert_eq!(
        bar_text(&page, start),
        format!("{}: 0.5 busy Slots (demo 0.5)", half_hour_range(start))
    );
    // No Pool size, so measured against the busiest half hour, which is this one.
    let heights: Vec<_> = fills_of(&page, start)
        .into_iter()
        .map(|fill| fill.1)
        .collect();
    assert_eq!(heights, ["100.00"]);
}

#[test]
fn the_last_24_hours_read_no_events_file() {
    let start = current_half_hour() - 3 * HALF_HOUR;
    let root = scratch("usage-no-events-files");
    write_events(
        &root,
        &[
            usage_started(start, "demo", 1),
            usage_ended(start + 900, "demo", 1),
        ],
    );
    plant_events_file(&root);
    let page = root_page_in(&root);
    assert!(!page.contains(BOGUS_EVENT), "{page}");
    assert_eq!(
        bar_text(&page, start),
        format!("{}: 0.5 busy Slots (demo 0.5)", half_hour_range(start))
    );
}

#[test]
fn the_last_24_hours_with_no_events_database_say_so_and_the_status_files_parts_stand() {
    let page = root_page_over_database("usage-no-database", |_| {});
    let text = section_text(&page, "Last 24 hours");
    assert!(text.contains("No Events database"), "{text}");
    assert!(pill_texts(&page, "Last 24 hours").is_empty(), "{page}");
    assert!(has_section(&page, "Headline"), "{page}");
    assert!(has_section(&page, "Slots"), "{page}");

    let root = scratch("usage-no-database-no-status");
    let page = root_page_in(&root);
    let text = section_text(&page, "Last 24 hours");
    assert!(text.contains("No Events database"), "{text}");
    assert!(pill_texts(&page, "Last 24 hours").is_empty(), "{page}");
    assert!(
        visible_text(&page).contains("No status file in this State root"),
        "{page}"
    );
}

#[test]
fn a_running_child_counts_up_to_the_request() {
    let current = current_half_hour();
    let page = usage_page(&[usage_started(current - 3 * HALF_HOUR, "demo", 1)], 2);
    for back in [3, 2, 1] {
        let start = current - back * HALF_HOUR;
        assert_eq!(
            bar_text(&page, start),
            format!("{}: 1.0 busy Slots (demo 1.0)", half_hour_range(start))
        );
    }
}

#[test]
fn two_projects_sharing_a_half_hour_each_get_their_own_value() {
    let current = current_half_hour();
    let start = current - 3 * HALF_HOUR;
    let page = usage_page(
        &[
            usage_started(start, "alpha", 1),
            usage_ended(start + HALF_HOUR, "alpha", 1),
            usage_started(start, "beta", 1),
            usage_ended(start + 900, "beta", 1),
        ],
        4,
    );
    assert_eq!(
        bar_text(&page, start),
        format!(
            "{}: 1.5 busy Slots (alpha 1.0, beta 0.5)",
            half_hour_range(start)
        )
    );
}

#[test]
fn bars_are_measured_against_the_pool_in_each_projects_colour() {
    let start = current_half_hour() - 3 * HALF_HOUR;
    let root = scratch("usage-fills");
    write_events(
        &root,
        &[
            usage_started(start, "alpha", 1),
            usage_ended(start + HALF_HOUR, "alpha", 1),
            usage_started(start, "beta", 1),
            usage_ended(start + 900, "beta", 1),
        ],
    );
    let status = Status {
        projects: vec![project_status("alpha"), project_status("beta")],
        ..status_with(4, idle_slots(4))
    };
    status::write(&root, fixed_status_time(), &status).unwrap();
    let page = root_page_in(&root);
    let colours: Vec<String> = colours_of(&page, "Projects")
        .into_iter()
        .map(|colour| colour.expect("a colour on each project"))
        .collect();
    assert_eq!(
        fills_of(&page, start),
        [
            (colours[0].clone(), "25.00".to_string()),
            (colours[1].clone(), "12.50".to_string()),
        ]
    );
}

#[test]
fn half_hours_before_the_oldest_event_have_no_data_and_stay_out_of_the_mean() {
    let current = current_half_hour();
    let start = current - 30 * HALF_HOUR;
    let page = usage_page(
        &[
            usage_started(start, "demo", 1),
            usage_ended(start + 10 * HALF_HOUR, "demo", 1),
        ],
        2,
    );
    for before in [1, 16] {
        let at = start - before * HALF_HOUR;
        assert_eq!(
            bar_text(&page, at),
            format!("{}: no data", half_hour_range(at))
        );
    }
    assert_eq!(
        bar_text(&page, current - HALF_HOUR),
        format!("{}: 0.0 busy Slots", half_hour_range(current - HALF_HOUR))
    );
    assert_eq!(pill_texts(&page, "Last 24 hours").len(), 48);
    // Ten of 31 recorded half hours are busy, so 10/31 or, if a half hour ends during the
    // request, 10/32 both read 0.3; counting the empty ones before would read 10/48 = 0.2.
    let text = section_text(&page, "Last 24 hours");
    assert!(
        text.starts_with(&format!(
            "busiest half hour {}, 1.0 · average 0.3 Slots",
            half_hour_range(start + 9 * HALF_HOUR)
        )),
        "{text}"
    );
}

#[test]
fn only_half_hours_before_the_oldest_event_are_marked_for_hatching() {
    let current = current_half_hour();
    let start = current - 6 * HALF_HOUR;
    let page = usage_page(
        &[
            usage_started(start, "demo", 1),
            usage_ended(start + HALF_HOUR, "demo", 1),
        ],
        2,
    );
    let marked = |at: i64| bar_item(&page, at).contains("data-no-data");
    for before in [1, 5, 40] {
        assert!(marked(start - before * HALF_HOUR), "{before} before");
    }
    for after in [0, 1, 5] {
        assert!(!marked(start + after * HALF_HOUR), "{after} after");
    }
}

#[test]
fn the_summary_names_the_busiest_half_hour_and_the_mean_to_one_decimal() {
    let current = current_half_hour();
    let busiest = current - 20 * HALF_HOUR;
    let page = usage_page(
        &[
            usage_started(current - 50 * HALF_HOUR, "alpha", 9),
            usage_ended(current - 50 * HALF_HOUR + 60, "alpha", 9),
            usage_started(current - 40 * HALF_HOUR, "alpha", 1),
            usage_ended(current - 10 * HALF_HOUR, "alpha", 1),
            usage_started(busiest, "alpha", 2),
            usage_ended(busiest + 1_200, "alpha", 2),
            usage_started(busiest, "beta", 1),
            usage_ended(busiest + HALF_HOUR, "beta", 1),
        ],
        4,
    );
    // Totals sum to 30 + 2/3 + 1 = 31.667 over 48 half hours, all with data, so a half hour
    // ending during the request swaps one 0.0 bucket for another and leaves the mean alone.
    let text = section_text(&page, "Last 24 hours");
    assert!(
        text.starts_with(&format!(
            "busiest half hour {}, 2.7 · average 0.7 Slots",
            half_hour_range(busiest)
        )),
        "{text}"
    );
}

#[test]
fn with_no_events_the_section_says_no_usage_was_recorded() {
    let page = usage_page(&[], 2);
    let text = section_text(&page, "Last 24 hours");
    assert!(text.starts_with("no usage recorded yet"), "{text}");
    assert!(!text.starts_with("no usage recorded yet."), "{text}");
    assert!(!text.contains("busy Slots ("), "{text}");
    assert_eq!(pill_texts(&page, "Last 24 hours").len(), 48);
}

#[test]
fn project_names_in_the_last_24_hours_are_escaped() {
    let start = current_half_hour() - 2 * HALF_HOUR;
    let page = usage_page(
        &[
            usage_started(start, "<b>odd&", 1),
            usage_ended(start + HALF_HOUR, "<b>odd&", 1),
        ],
        2,
    );
    assert!(bar_text(&page, start).ends_with("(<b>odd& 1.0)"), "{page}");
    assert!(
        !section_html(&page, "Last 24 hours").contains("<b>"),
        "{page}"
    );
}

#[test]
fn the_header_says_times_are_utc_unless_tz_is_usable() {
    let says_utc = |page: &str| visible_text(page).contains("Times are in UTC.");
    assert!(says_utc(&ledger_page_at("/")));
    assert!(!says_utc(&ledger_page_at("/?tz=60")));
    assert!(!says_utc(&ledger_page_at("/?tz=-300&theme=dark")));
    for path in ["/?tz=abc", "/?tz=", "/?tz=+60", "/?tz=841", "/?tz=-721"] {
        assert!(says_utc(&ledger_page_at(path)), "{path}");
    }
}

#[test]
fn the_explanation_page_header_also_says_times_are_utc_unless_tz_is_usable() {
    let root = scratch("tz-explanation");
    let dashboard = Dashboard::start(&root, &["--listen", "127.0.0.1:0"]);
    let says_utc = |path: &str| {
        let response = dashboard.get(path);
        visible_text(body_of(&response)).contains("Times are in UTC.")
    };
    assert!(says_utc("/"));
    assert!(says_utc("/?tz=abc"));
    assert!(!says_utc("/?tz=60"));
}

#[test]
fn bars_are_labelled_at_the_tz_offset_over_the_same_utc_half_hours() {
    let start = current_half_hour() - 3 * HALF_HOUR;
    let root = scratch("usage-tz");
    write_events(
        &root,
        &[
            usage_started(start, "alpha", 1),
            usage_ended(start + HALF_HOUR, "alpha", 1),
        ],
    );
    let dashboard = Dashboard::start(&root, &["--listen", "127.0.0.1:0"]);
    for tz in [60, -90, 345] {
        let response = dashboard.get(&format!("/?tz={tz}"));
        let page = body_of(&response);
        let text = visible_text(section_html(page, "Last 24 hours"));
        let label = format!("{}: 1.0 busy Slots", half_hour_range_at(start, Some(tz)));
        assert!(text.contains(&label), "tz={tz}: {text}");
        assert!(!text.contains("UTC"), "tz={tz}: {text}");
        // The summary names the busiest half hour on the offset's clock.
        let summary = format!(
            "busiest half hour {}, 1.0 · average",
            half_hour_range_at(start, Some(tz))
        );
        assert!(text.starts_with(&summary), "tz={tz}: {text}");
    }
}

/// The clock times in the Last 24 hours axis, in order.
fn axis_labels(page: &str) -> Vec<String> {
    let section = section_html(page, "Last 24 hours");
    let axis = section
        .split("</ol>")
        .nth(1)
        .expect("no axis after the bars");
    axis.split("<span>")
        .skip(1)
        .map(|label| label.split("</span>").next().unwrap().to_string())
        .collect()
}

#[test]
fn the_axis_reads_the_window_start_and_every_six_hours_after_it_ending_in_now() {
    let root = scratch("usage-axis");
    write_events(&root, &[]);
    let dashboard = Dashboard::start(&root, &["--listen", "127.0.0.1:0"]);
    for tz in [None, Some(60), Some(-90), Some(345)] {
        let path = tz.map_or("/".to_string(), |tz| format!("/?tz={tz}"));
        let before = current_half_hour();
        let response = dashboard.get(&path);
        let labels = axis_labels(body_of(&response));
        // A request landing across a half-hour boundary may have seen either window.
        let expected = |now: i64| {
            let start = now - 47 * HALF_HOUR;
            let at = |hours: i64| {
                let range = half_hour_range_at(start + hours * 3_600, tz);
                range[..5].to_string()
            };
            vec![at(0), at(6), at(12), at(18), "now".to_string()]
        };
        assert!(
            labels == expected(before) || labels == expected(current_half_hour()),
            "{path}: {labels:?}"
        );
    }
}

/// The text inside the first `<section aria-label="Open Child">`, if the page has one.
fn open_child_section(page: &str) -> Option<&str> {
    let start = page.find("<section aria-label=\"Open Child\" data-part=\"open-child\">")?;
    let rest = &page[start..];
    Some(&rest[..rest.find("</section>")?])
}

#[test]
fn an_open_key_opens_the_child_with_a_tab_for_its_child_log_then_each_pass_log() {
    let at = "2026-01-02T03:00:00Z";
    let events = [
        (at, child_started("demo", 0, 1, "work")),
        (
            "2026-01-02T03:00:05Z",
            box_started_event("demo", 1, "/logs/pass-a.log"),
        ),
        (
            "2026-01-02T03:00:10Z",
            box_started_event("demo", 1, "/logs/pass-b.log"),
        ),
    ];
    let status = busy_demo_status();
    let page = seeded_page_of_status(
        &status,
        &events,
        "/?open=01945f2c-0000-7000-8000-000000000001",
    );
    let section = open_child_section(&page).unwrap_or_else(|| panic!("{page}"));
    let hrefs: Vec<&str> = section
        .split("<a href=\"")
        .skip(1)
        .map(|rest| rest.split('"').next().unwrap())
        .collect();
    assert_eq!(
        hrefs,
        [
            "/?open=01945f2c-0000-7000-8000-000000000001&amp;tab=0".to_string(),
            "/?open=01945f2c-0000-7000-8000-000000000001&amp;tab=1".to_string(),
            "/?open=01945f2c-0000-7000-8000-000000000001&amp;tab=2".to_string(),
            "/".to_string(),
        ]
    );
    assert!(section.contains("aria-current=\"page\""), "{section}");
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

/// The labels of the tabs in an open Child section carrying `aria-current="page"`.
fn current_tabs(section: &str) -> Vec<&str> {
    section
        .split("<a ")
        .skip(1)
        .filter(|a| {
            a.split('>')
                .next()
                .unwrap()
                .contains("aria-current=\"page\"")
        })
        .map(|a| a.split('>').nth(1).unwrap().split('<').next().unwrap())
        .collect()
}

fn two_pass_child_page(query: &str) -> String {
    let at = "2026-01-02T03:00:00Z";
    let events = [
        (at, child_started("demo", 0, 1, "work")),
        (
            "2026-01-02T03:00:05Z",
            box_started_event("demo", 1, "/logs/pass-a.log"),
        ),
        (
            "2026-01-02T03:00:10Z",
            box_started_event("demo", 1, "/logs/pass-b.log"),
        ),
    ];
    let status = busy_demo_status();
    seeded_page_of_status(
        &status,
        &events,
        &format!("/?open=01945f2c-0000-7000-8000-000000000001{query}"),
    )
}

#[test]
fn the_tab_key_selects_a_tab_and_a_bad_one_falls_back_to_the_child_log() {
    let page = two_pass_child_page("&tab=2");
    let section = open_child_section(&page).unwrap();
    assert_eq!(current_tabs(section), ["Pass log 2"], "{section}");
    let page = two_pass_child_page("&tab=01");
    let section = open_child_section(&page).unwrap();
    assert_eq!(current_tabs(section), ["Pass log 1"], "{section}");
    for tab in ["9", "-1", "x", "", "1.0", "0"] {
        let page = two_pass_child_page(&format!("&tab={tab}"));
        let section = open_child_section(&page).unwrap();
        assert_eq!(current_tabs(section), ["Child log"], "{tab}: {section}");
    }
}

/// A page with one Child whose Child log is `log`, opened at `query` (starting `&`), plus its section.
fn open_child_with_log(log: &[u8], query: &str) -> String {
    let at = "2026-01-02T03:00:00Z";
    let dir = scratch("open-child-log");
    let path = dir.join("child.log");
    fs::write(&path, log).unwrap();
    let started = with_child_log(child_started("demo", 0, 1, "work"), path.to_str().unwrap());
    let status = busy_demo_status();
    seeded_page_of_status(
        &status,
        &[(at, started)],
        &format!("/?open=01945f2c-0000-7000-8000-000000000001{query}"),
    )
}

/// The escaped text inside the open log's `<pre data-log="...">`, if the section has one.
fn open_log_text(section: &str) -> Option<&str> {
    let rest = section.split("<pre data-log=\"").nth(1)?;
    let (_, rest) = rest.split_once("\">")?;
    rest.split("</pre>").next()
}

/// The `(kind, escaped text)` rows of the open log's readable view, if the section has one.
fn readable_rows(section: &str) -> Option<Vec<(String, String)>> {
    let rest = section.split("<ol aria-label=\"Readable log\"").nth(1)?;
    let list = rest.split("</ol>").next()?;
    Some(
        list.split("<li data-kind=\"")
            .skip(1)
            .map(|item| {
                let (kind, rest) = item.split_once("\">").unwrap();
                (
                    kind.to_string(),
                    rest.split("</li>").next().unwrap().to_string(),
                )
            })
            .collect(),
    )
}

/// The page section for a finished Child whose only Pass log holds `lines`, opened on that log.
fn open_pass_log_section(name: &str, lines: &[serde_json::Value]) -> String {
    let text: String = lines.iter().map(|line| format!("{line}\n")).collect();
    open_pass_log_text_section(name, &text)
}

fn open_pass_log_text_section(name: &str, text: &str) -> String {
    open_log_section_with(name, text, "&tab=1")
}

/// Like `open_pass_log_text_section`, with `query_tail` as the rest of the page's query.
fn open_log_section_with(name: &str, text: &str, query_tail: &str) -> String {
    let dir = scratch(name);
    let (child_log, pass_log) = (dir.join("child.log"), dir.join("pass.log"));
    fs::write(&child_log, "child text\n").unwrap();
    fs::write(&pass_log, text).unwrap();
    let events = ended_child_events(&child_log, &pass_log);
    let status = idle_status();
    let page = seeded_page_of_status(
        &status,
        &events,
        &format!("/?open=01945f2c-0000-7000-8000-000000000001{query_tail}"),
    );
    open_child_section(&page)
        .unwrap_or_else(|| panic!("{page}"))
        .to_string()
}

fn owned_rows(rows: &[(&str, String)]) -> Vec<(String, String)> {
    rows.iter()
        .map(|(kind, text)| (kind.to_string(), text.clone()))
        .collect()
}

#[test]
fn an_open_pass_log_reads_as_rows_by_default() {
    let long_command = "x".repeat(500);
    let long_result = "é".repeat(300);
    let section = open_pass_log_section(
        "readable-rows",
        &[
            serde_json::json!({"type":"system","subtype":"init","model":"opus"}),
            serde_json::json!({"type":"assistant","message":{"content":[
                {"type":"text","text":"on it"},
                {"type":"tool_use","name":"Read","input":{"file_path":"/a/b.rs"}},
                {"type":"tool_use","name":"Bash","input":{"command":long_command}},
                {"type":"tool_use","name":"Task","input":{}}
            ]}}),
            serde_json::json!({"type":"user","message":{"content":[
                {"type":"tool_result","content":"two   words\nhere"},
                {"type":"tool_result","content":long_result}
            ]}}),
            serde_json::json!({"type":"system","subtype":"task_started","description":"dig"}),
            serde_json::json!({"type":"system","subtype":"task_notification","model":"haiku","summary":"done"}),
            serde_json::json!({"type":"result","subtype":"success"}),
        ],
    );
    assert!(!section.contains("data-log"), "{section}");
    let rows = readable_rows(&section).unwrap_or_else(|| panic!("{section}"));
    let tool_call = format!("→ Bash  {}", "x".repeat(400 - "→ Bash  ".chars().count()));
    let expected = owned_rows(&[
        ("system", "system init · opus".to_string()),
        ("speech", "on it".to_string()),
        ("tool-call", "→ Read  /a/b.rs".to_string()),
        ("tool-call", tool_call),
        ("tool-call", "→ Task".to_string()),
        ("tool-result", "← two words here".to_string()),
        (
            "tool-result",
            format!("← {}", "é".repeat(240 - "← ".chars().count())),
        ),
        ("system", "subagent task_started · dig".to_string()),
        (
            "system",
            "subagent task_notification · haiku · done".to_string(),
        ),
        ("system", "result success".to_string()),
    ]);
    assert_eq!(rows, expected, "{section}");
}

#[test]
fn readable_rows_name_thinking_and_read_every_tool_result_shape() {
    let section = open_pass_log_section(
        "readable-shapes",
        &[
            serde_json::json!({"type":"assistant","message":{"content":[
                {"type":"thinking","thinking":"hmm"}
            ]}}),
            serde_json::json!({"type":"user","message":{"content":[
                {"type":"tool_result","content":[
                    {"type":"text","text":"a  b"},
                    {"type":"image"},
                    {"type":"text","text":"c"}
                ]},
                {"type":"tool_result","content":7},
                {"type":"tool_result"}
            ]}}),
        ],
    );
    let rows = readable_rows(&section).unwrap_or_else(|| panic!("{section}"));
    let expected = owned_rows(&[
        ("thinking", "(thinking)".to_string()),
        ("tool-result", "← a b c".to_string()),
        ("tool-result", "← 7".to_string()),
        ("tool-result", "←".to_string()),
    ]);
    assert_eq!(rows, expected, "{section}");
}

#[test]
fn readable_pass_logs_drop_noise_and_keep_lines_that_are_not_events_as_written() {
    let section = open_pass_log_text_section(
        "readable-noise",
        concat!(
            "starting up\n",
            "{\"type\":\"system\",\"subtype\":\"thinking_tokens\"}\n",
            "{\"type\":\"spindrift_op\",\"op\":1}\n",
            "{\"type\":\"tool_progress\"}\n",
            "[1, 2]\n",
            "{\"type\":\"result\",\"subtype\":\"success\"}\n",
        ),
    );
    let expected = owned_rows(&[
        ("written", "starting up".to_string()),
        ("written", "[1, 2]".to_string()),
        ("system", "result success".to_string()),
    ]);
    assert_eq!(readable_rows(&section), Some(expected), "{section}");
}

#[test]
fn a_readable_pass_log_caught_mid_write_shows_no_row_for_its_unfinished_last_line() {
    let section = open_pass_log_text_section(
        "readable-mid-write",
        concat!(
            "{\"type\":\"result\",\"subtype\":\"success\"}\n",
            "{\"type\":\"assistant\",\"mess",
        ),
    );
    let expected = owned_rows(&[("system", "result success".to_string())]);
    assert_eq!(readable_rows(&section), Some(expected), "{section}");
}

#[test]
fn readable_rows_skip_empty_strings_when_picking_what_to_show() {
    let section = open_pass_log_section(
        "readable-empty",
        &[
            serde_json::json!({"type":"assistant","message":{"content":[
                {"type":"tool_use","name":"Bash","input":{"description":"","command":"ls"}}
            ]}}),
            serde_json::json!({"type":"system","subtype":"init","model":"","description":""}),
            serde_json::json!({"type":"system","subtype":"task_progress","description":"","summary":"half"}),
        ],
    );
    let expected = owned_rows(&[
        ("tool-call", "→ Bash  ls".to_string()),
        ("system", "system init".to_string()),
        ("system", "subagent task_progress · half".to_string()),
    ]);
    assert_eq!(readable_rows(&section), Some(expected), "{section}");
}

#[test]
fn the_readable_view_escapes_everything_taken_from_the_log() {
    let section = open_pass_log_section(
        "readable-escape",
        &[
            serde_json::json!({"type":"assistant","message":{"content":[
                {"type":"text","text":"<b>\"hi\"</b>"},
                {"type":"tool_use","name":"<i>\"T\"","input":{"command":"echo <u>"}}
            ]}}),
            serde_json::json!({"type":"user","message":{"content":"<s>"}}),
        ],
    );
    let expected = owned_rows(&[
        ("speech", "&lt;b&gt;&quot;hi&quot;&lt;/b&gt;".to_string()),
        (
            "tool-call",
            "→ &lt;i&gt;&quot;T&quot;  echo &lt;u&gt;".to_string(),
        ),
        ("tool-result", "&lt;s&gt;".to_string()),
    ]);
    assert_eq!(readable_rows(&section), Some(expected), "{section}");
    assert!(
        !section.contains("<b>") && !section.contains("<i>"),
        "{section}"
    );
}

const JSON_LOG: &str = "{\"type\":\"result\",\"subtype\":\"success\"}\n";

#[test]
fn log_raw_shows_the_pass_log_as_written_and_an_unknown_value_is_ignored() {
    let raw = open_log_section_with("toggle-raw", JSON_LOG, "&tab=1&log=raw");
    assert_eq!(
        open_log_text(&raw),
        Some("{&quot;type&quot;:&quot;result&quot;,&quot;subtype&quot;:&quot;success&quot;}\n"),
        "{raw}"
    );
    assert_eq!(readable_rows(&raw), None, "{raw}");

    let unknown = open_log_section_with("toggle-unknown", JSON_LOG, "&tab=1&log=fancy");
    assert_eq!(
        readable_rows(&unknown),
        Some(owned_rows(&[("system", "result success".to_string())])),
        "{unknown}"
    );
}

/// The `(text, href)` of the open log's view toggle, if the section offers one.
fn view_toggle(section: &str) -> Option<(String, String)> {
    let before = section.split("\" class=\"view\">").next()?;
    let href = before.rsplit("<a href=\"").next()?;
    let rest = section.split("\" class=\"view\">").nth(1)?;
    section.contains("class=\"view\"").then(|| {
        (
            rest.split("</a>").next().unwrap().to_string(),
            href.to_string(),
        )
    })
}

#[test]
fn a_link_in_the_bar_names_the_other_view_and_the_choice_survives_the_other_links() {
    let readable = open_log_section_with("toggle-link", JSON_LOG, "&tab=1");
    let (text, href) = view_toggle(&readable).unwrap_or_else(|| panic!("{readable}"));
    assert_eq!(text, "as written", "{readable}");
    for part in [
        "open=01945f2c-0000-7000-8000-000000000001",
        "tab=1",
        "log=raw",
    ] {
        assert!(href.contains(part), "{part} in {href}");
    }

    let raw = open_log_section_with("toggle-link-raw", JSON_LOG, "&tab=1&log=raw");
    let (text, href) = view_toggle(&raw).unwrap_or_else(|| panic!("{raw}"));
    assert_eq!(text, "readable", "{raw}");
    for part in ["open=01945f2c-0000-7000-8000-000000000001", "tab=1"] {
        assert!(href.contains(part), "{part} in {href}");
    }
    assert!(!href.contains("log="), "{href}");

    let kept = raw.matches("log=raw").count();
    assert_eq!(kept, 3, "Close and two tabs keep it: {raw}");
}

#[test]
fn the_toggle_is_offered_only_for_a_pass_log_with_a_json_object_line() {
    for (name, text, tail) in [
        ("toggle-plain", "just text\n[1, 2]\n", "&tab=1"),
        ("toggle-plain-raw", "just text\n[1, 2]\n", "&tab=1&log=raw"),
    ] {
        let section = open_log_section_with(name, text, tail);
        assert_eq!(view_toggle(&section), None, "{name}: {section}");
    }

    for query in ["", "&log=raw"] {
        let page = open_child_with_log(JSON_LOG.as_bytes(), query);
        let section = open_child_section(&page).unwrap_or_else(|| panic!("{page}"));
        assert_eq!(view_toggle(section), None, "child{query}: {section}");
        assert_eq!(readable_rows(section), None, "child{query}: {section}");
        assert_eq!(
            open_log_text(section),
            Some("{&quot;type&quot;:&quot;result&quot;,&quot;subtype&quot;:&quot;success&quot;}\n"),
            "child{query}: {section}"
        );
    }
}

#[test]
fn the_as_written_view_escapes_everything_taken_from_the_log() {
    let line = "{\"type\":\"assistant\",\"message\":{\"content\":[{\"type\":\"text\",\"text\":\"<b>hi</b>\"}]}}\n";
    let section = open_log_section_with("toggle-escape", line, "&tab=1&log=raw");
    assert!(!section.contains("<b>"), "{section}");
    assert_eq!(
        open_log_text(&section),
        Some(
            "{&quot;type&quot;:&quot;assistant&quot;,&quot;message&quot;:{&quot;content&quot;:[{&quot;type&quot;:&quot;text&quot;,&quot;text&quot;:&quot;&lt;b&gt;hi&lt;/b&gt;&quot;}]}}\n"
        ),
        "{section}"
    );
}

#[test]
fn the_open_log_names_the_log_url_a_script_can_follow_by_byte_range() {
    let at = "2026-01-02T03:00:00Z";
    let root = scratch("open-child-follow");
    let log = root.join("child.log");
    fs::write(&log, "0123456789\n").unwrap();
    let started = with_child_log(child_started("demo", 0, 1, "work"), log.to_str().unwrap());
    status::write(&root, fixed_status_time(), &busy_demo_status()).unwrap();
    seed_events(&root, &[(at, started)]);
    let dashboard = Dashboard::start(&root, &["--listen", "127.0.0.1:0"]);
    let page = body_of(&dashboard.get("/?open=01945f2c-0000-7000-8000-000000000001")).to_string();
    let section = open_child_section(&page).unwrap_or_else(|| panic!("{page}"));
    let url = section
        .split("<pre data-log=\"")
        .nth(1)
        .and_then(|rest| rest.split('"').next())
        .unwrap_or_else(|| panic!("{section}"));
    assert!(url.starts_with("/log"), "{url}");
    let response = dashboard.request(&format!(
        "GET {url} HTTP/1.1\r\nHost: localhost\r\nRange: bytes=-4\r\nConnection: close\r\n\r\n"
    ));
    assert!(response.starts_with("HTTP/1.1 206"), "{response}");
    assert_eq!(body_of(&response), "789\n");
}

#[test]
fn the_open_tab_shows_the_last_64_kib_of_its_log_escaped_from_a_whole_line() {
    let mut log: String = (0..7000).map(|i| format!("line {i:05}\n")).collect();
    log.push_str("tail <b> & more\n");
    let page = open_child_with_log(log.as_bytes(), "");
    let section = open_child_section(&page).unwrap();
    let body = open_log_text(section).unwrap_or_else(|| panic!("{section}"));
    let lines: Vec<&str> = body.lines().collect();
    assert_eq!(lines.last(), Some(&"tail &lt;b&gt; &amp; more"), "{body}");
    assert!(lines.len() > 5000 && lines.len() < 6000, "{}", lines.len());
    assert!(
        lines[..lines.len() - 1]
            .iter()
            .all(|l| l.len() == 10 && l.starts_with("line ")),
        "the first line is a whole one: {:?}",
        &lines[..2]
    );
    assert!(!section.contains("line 00000"), "{section}");
}

#[test]
fn a_pass_log_tab_shows_its_own_log_on_disk_escaped() {
    let at = "2026-01-02T03:00:00Z";
    let dir = scratch("open-pass-log");
    let child_log = dir.join("child.log");
    let pass_a = dir.join("pass-a.log");
    let pass_b = dir.join("pass-b.log");
    fs::write(&child_log, "child text\n").unwrap();
    fs::write(&pass_a, "first pass\n").unwrap();
    fs::write(&pass_b, "second <pass> text\n").unwrap();
    let started = with_child_log(
        child_started("demo", 0, 1, "work"),
        child_log.to_str().unwrap(),
    );
    let events = [
        (at, started),
        (at, box_started_event("demo", 1, pass_a.to_str().unwrap())),
        (at, box_started_event("demo", 1, pass_b.to_str().unwrap())),
    ];
    let status = busy_demo_status();
    let page = seeded_page_of_status(
        &status,
        &events,
        "/?open=01945f2c-0000-7000-8000-000000000001&tab=2",
    );
    let section = open_child_section(&page).unwrap_or_else(|| panic!("{page}"));
    assert_eq!(
        open_log_text(section),
        Some("second &lt;pass&gt; text\n"),
        "{section}"
    );
    assert!(!section.contains("first pass"), "{section}");
}

#[test]
fn an_open_log_that_is_present_but_cannot_be_read_shows_unreadable() {
    let at = "2026-01-02T03:00:00Z";
    let directory = scratch("open-unreadable");
    let started = with_child_log(
        child_started("demo", 0, 1, "work"),
        directory.to_str().unwrap(),
    );
    let status = busy_demo_status();
    let page = seeded_page_of_status(
        &status,
        &[(at, started)],
        "/?open=01945f2c-0000-7000-8000-000000000001",
    );
    let section = open_child_section(&page).unwrap_or_else(|| panic!("{page}"));
    assert!(
        section.contains("<p><span class=\"unreadable\">unreadable</span></p>"),
        "{section}"
    );
    assert!(!section.contains("<pre>"), "{section}");
}

#[test]
fn a_log_longer_than_the_window_with_no_line_break_shows_the_whole_window() {
    let log = format!("{}END <tail>", "x".repeat(70 * 1024));
    let page = open_child_with_log(log.as_bytes(), "");
    let section = open_child_section(&page).unwrap();
    let body = open_log_text(section).unwrap_or_else(|| panic!("{section}"));
    assert!(body.ends_with("xxxEND &lt;tail&gt;"), "{section}");
    assert!(body.len() > 60 * 1024, "{}", body.len());
}

/// The open section of a Child started at `at` whose logs are all absent, with log removal on.
fn open_absent_logs(at: &str, tab: usize) -> String {
    let mut status = busy_demo_status();
    status.katabatic.log_removal = Some(LogRemoval { days: 1 });
    let events = [
        (
            at,
            with_child_log(child_started("demo", 0, 1, "work"), "/gone/child.log"),
        ),
        (at, box_started_event("demo", 1, "/gone/pass.log")),
    ];
    let page = seeded_page_of_status(
        &status,
        &events,
        &format!("/?open=01945f2c-0000-7000-8000-000000000001&tab={tab}"),
    );
    open_child_section(&page)
        .unwrap_or_else(|| panic!("{page}"))
        .to_string()
}

#[test]
fn an_absent_child_log_is_pruned_in_place_when_removal_is_on_and_the_event_is_old() {
    let section = open_absent_logs("2000-01-01T00:00:00Z", 0);
    assert!(
        section.contains("<p><span class=\"pruned\">pruned</span></p>"),
        "{section}"
    );
    assert!(!section.contains("<pre>"), "{section}");
}

#[test]
fn an_absent_log_is_missing_in_place_when_the_event_is_new_and_a_pass_log_is_never_pruned() {
    let section = open_absent_logs("2999-01-01T00:00:00Z", 0);
    assert!(
        section.contains("<p><span class=\"missing\">missing</span></p>"),
        "{section}"
    );
    let section = open_absent_logs("2000-01-01T00:00:00Z", 1);
    assert!(
        section.contains("<p><span class=\"missing\">missing</span></p>"),
        "{section}"
    );
}

// A claimed Child that has not started yet has no Child log.
#[test]
fn an_open_child_with_no_child_log_shows_none_in_place() {
    let claimed = child_claimed_event("demo", 0, 1, "42");
    let page = seeded_page_of_status(
        &busy_demo_status(),
        &[("2026-01-02T03:00:00Z", claimed)],
        "/?open=01945f2c-0000-7000-8000-000000000001",
    );
    let section = open_child_section(&page).unwrap_or_else(|| panic!("{page}"));
    assert_eq!(current_tabs(section), ["Child log (none)"], "{section}");
    assert!(section.contains("<p>none</p>"), "{section}");
    assert!(!section.contains("<pre>"), "{section}");
}

/// The `href` of each link in the named section, in order, as written in the markup.
fn hrefs(page: &str, label: &str) -> Vec<String> {
    section_html(page, label)
        .split("href=\"")
        .skip(1)
        .map(|rest| rest.split('"').next().unwrap().to_string())
        .collect()
}

/// A Status with one busy Slot holding `demo`'s Child 1, working issue 42.
fn busy_demo_status() -> Status {
    Status {
        children: vec![child_status(1, "demo", 0, "work", Some("42"))],
        ..status_with(1, vec![busy_slot(0, "demo", 1)])
    }
}

fn one_busy_demo_child(at: &str) -> (Status, Vec<(&str, Event)>) {
    (
        busy_demo_status(),
        vec![(at, child_started("demo", 0, 1, "work"))],
    )
}

#[test]
fn a_busy_slot_card_and_its_running_card_link_to_open_that_child() {
    let at = rfc3339_ago(600);
    let (status, events) = one_busy_demo_child(&at);
    let page = seeded_root_page_of_status(&status, &events);
    let link = "/?open=01945f2c-0000-7000-8000-000000000001".to_string();
    assert_eq!(hrefs(&page, "Slots"), std::slice::from_ref(&link), "{page}");
    assert_eq!(hrefs(&page, "Running"), [link], "{page}");
    assert_eq!(pill_texts(&page, "Slots"), ["demo #42 · work"]);
    assert_eq!(pill_texts(&page, "Running"), ["demo #42 work 10m"]);
}

#[test]
fn every_slot_card_running_card_and_history_row_carries_its_key() {
    let started = rfc3339_ago(600);
    let ended = rfc3339_ago(300);
    let status = Status {
        children: vec![child_status(1, "demo", 0, "work", Some("42"))],
        ..status_with(2, vec![busy_slot(0, "demo", 1), idle_slot(1)])
    };
    let events = [
        (started.as_str(), child_started("demo", 0, 1, "work")),
        (started.as_str(), child_started("demo", 1, 2, "work")),
        (
            ended.as_str(),
            child_ended_event("demo", 2, "/logs/demo-2.log", Some("complete"), &[]),
        ),
    ];
    let page = seeded_root_page_of_status(&status, &events);
    let slots = section_html(&page, "Slots");
    assert!(slots.contains(" data-key=\"0\">"), "{slots}");
    assert!(slots.contains("<li data-key=\"1\">free</li>"), "{slots}");
    let running = running_with_nested(&page);
    assert!(
        running.contains(&format!(" data-key=\"{}\">", child_id_of(1))),
        "{running}"
    );
    let history = section_html(&page, "History");
    assert!(
        history.contains(&format!(" data-key=\"{}\">", child_id_of(2))),
        "{history}"
    );
    assert_eq!(history.matches("data-key=").count(), 1, "{history}");
}

#[test]
fn the_links_keep_the_other_parameters_drop_tab_and_replace_open() {
    let at = rfc3339_ago(600);
    let (status, events) = one_busy_demo_child(&at);
    let page = seeded_page_of_status(&status, &events, "/?theme=dark&tab=2&open=other&junk");
    let link = "/?theme=dark&amp;junk&amp;open=01945f2c-0000-7000-8000-000000000001".to_string();
    assert_eq!(hrefs(&page, "Slots"), std::slice::from_ref(&link), "{page}");
    assert_eq!(hrefs(&page, "Running"), [link], "{page}");
}

#[test]
fn a_busy_slot_with_no_events_child_has_no_link() {
    let status = busy_demo_status();
    let page = seeded_root_page_of_status(&status, &[]);
    assert!(hrefs(&page, "Slots").is_empty(), "{page}");
    assert!(hrefs(&page, "Running").is_empty(), "{page}");
    assert_eq!(pill_texts(&page, "Slots"), ["demo #42 · work"]);
}

#[test]
fn a_busy_slot_whose_child_id_is_not_plain_has_no_link() {
    let at = rfc3339_ago(600);
    let status = Status {
        children: vec![child_status(1, "a&b", 0, "work", Some("42"))],
        ..status_with(1, vec![busy_slot(0, "a&b", 1)])
    };
    let page = seeded_root_page_of_status(
        &status,
        &[(
            &at,
            with_child_id(child_started("a&b", 0, 1, "work"), "not plain"),
        )],
    );
    assert!(hrefs(&page, "Slots").is_empty(), "{page}");
    assert!(hrefs(&page, "Running").is_empty(), "{page}");
    assert_eq!(pill_texts(&page, "Slots"), ["a&b #42 · work"]);
}

#[test]
fn a_history_row_links_to_open_its_child_keeping_the_other_parameters_and_dropping_tab() {
    let (started, ended) = (ago(300), ago(100));
    let root = root_with_events(&[
        history_started(started, "alpha", 1, "work"),
        history_ended(ended, "alpha", 1, 11, "complete"),
    ]);
    let page = root_page_of_root_at(&root, "/?theme=dark&tab=2&open=other&junk");
    let link = "/?theme=dark&amp;junk&amp;open=01945f2c-0000-7000-8000-000000000001";
    let section = section_html(&page, "History");
    let row = section.split("<li").nth(1).unwrap();
    assert!(
        row.contains(&format!("<a data-open href=\"{link}\">")) && row.matches("<a ").count() == 1,
        "{row}"
    );
}

/// A finished Child's events at 2026-01-02 whose logs are `child_log` and `pass_log`.
fn ended_child_events(child_log: &Path, pass_log: &Path) -> Vec<(&'static str, Event)> {
    let at = "2026-01-02T03:00:00Z";
    let (child_log, pass_log) = (child_log.to_str().unwrap(), pass_log.to_str().unwrap());
    let mut ended = child_ended_event("demo", 1, child_log, Some("complete"), &[pass_log]);
    let Event::ChildEnded { issue, .. } = &mut ended else {
        unreachable!("not a ChildEnded event")
    };
    *issue = Some("7".into());
    let events = vec![
        (
            at,
            with_child_log(child_started("demo", 0, 1, "work"), child_log),
        ),
        (
            "2026-01-02T03:00:05Z",
            box_started_event("demo", 1, pass_log),
        ),
        ("2026-01-02T03:05:00Z", ended),
    ];
    events
}

#[test]
fn opening_a_finished_child_shows_its_tabs_and_the_selected_log() {
    let dir = scratch("open-ended");
    let (child_log, pass_log) = (dir.join("child.log"), dir.join("pass.log"));
    fs::write(&child_log, "child <text>\n").unwrap();
    fs::write(&pass_log, "pass text\n").unwrap();
    let events = ended_child_events(&child_log, &pass_log);
    let status = idle_status();
    let page = seeded_page_of_status(
        &status,
        &events,
        "/?open=01945f2c-0000-7000-8000-000000000001",
    );
    let section = open_child_section(&page).unwrap_or_else(|| panic!("{page}"));
    assert_eq!(current_tabs(section), ["Child log"], "{section}");
    assert!(section.contains("Pass log 1"), "{section}");
    assert_eq!(
        open_log_text(section),
        Some("child &lt;text&gt;\n"),
        "{section}"
    );
    let page = seeded_page_of_status(
        &status,
        &events,
        "/?open=01945f2c-0000-7000-8000-000000000001&tab=1",
    );
    let section = open_child_section(&page).unwrap_or_else(|| panic!("{page}"));
    assert_eq!(current_tabs(section), ["Pass log 1"], "{section}");
    assert_eq!(open_log_text(section), Some("pass text\n"), "{section}");
}

#[test]
fn a_finished_childs_absent_logs_show_pruned_or_missing_as_for_a_running_one() {
    let status = status_with_removal(Some(1));
    let gone = |at: &str, tab: usize, status: &Status| {
        let ended = format!("{}05:00Z", &at[..14]);
        let events = [
            (
                at,
                with_child_log(child_started("demo", 0, 1, "work"), "/gone/child.log"),
            ),
            (at, box_started_event("demo", 1, "/gone/pass.log")),
            (
                ended.as_str(),
                child_ended_event(
                    "demo",
                    1,
                    "/gone/child.log",
                    Some("complete"),
                    &["/gone/pass.log"],
                ),
            ),
        ];
        let page = seeded_page_of_status(
            status,
            &events,
            &format!("/?open=01945f2c-0000-7000-8000-000000000001&tab={tab}"),
        );
        open_child_section(&page)
            .unwrap_or_else(|| panic!("{page}"))
            .to_string()
    };
    let old = "2000-01-01T00:00:00Z";
    let section = gone(old, 0, &status);
    assert!(
        section.contains("<span class=\"pruned\">pruned</span>"),
        "{section}"
    );
    let section = gone(old, 1, &status);
    assert!(
        section.contains("<span class=\"missing\">missing</span>"),
        "{section}"
    );
    let section = gone("2999-01-01T00:00:00Z", 0, &status);
    assert!(
        section.contains("<span class=\"missing\">missing</span>"),
        "{section}"
    );
}

#[test]
fn a_history_row_whose_child_id_is_not_plain_has_no_link() {
    let (started_at, started) = history_started(ago(300), "alpha", 1, "work");
    let (ended_at, ended) = history_ended(ago(100), "alpha", 1, 11, "complete");
    let root = root_with_events(&[
        (started_at, with_child_id(started, "not plain")),
        (ended_at, with_child_id(ended, "not plain")),
    ]);
    let page = root_page_of_root(&root);
    let links = hrefs(&page, "History");
    assert!(
        links.iter().all(|link| !link.contains("open=")),
        "{links:?}"
    );
    assert_eq!(pill_texts(&page, "History").len(), 1, "{page}");
}

#[test]
fn the_running_section_sits_between_last_24_hours_and_history() {
    let page = usage_page(&[], 1);
    let at = |label: &str| {
        page.find(&section_open(label))
            .unwrap_or_else(|| panic!("no {label} section in {page}"))
    };
    assert!(at("Last 24 hours") < at("Running"), "{page}");
    assert!(at("Running") < at("History"), "{page}");
}

/// A Running section's HTML up to the next top-level section, so nested sections stay inside it.
fn running_with_nested(page: &str) -> &str {
    let start = page.find(&section_open("Running")).unwrap();
    let rest = &page[start..];
    let end = rest.find(&section_open("History")).unwrap_or(rest.len());
    &rest[..end]
}

#[test]
fn an_open_key_opens_a_running_child_inside_its_card_in_place_of_its_peek() {
    let dir = scratch("open-in-card");
    let log = dir.join("child.log");
    fs::write(&log, "one\ntwo\n").unwrap();
    let at = rfc3339_ago(600);
    let (status, started) = one_busy_demo_child(&at);
    let events: Vec<_> = started
        .into_iter()
        .map(|(at, event)| (at, with_child_log(event, log.to_str().unwrap())))
        .collect();
    let page = seeded_page_of_status(
        &status,
        &events,
        "/?open=01945f2c-0000-7000-8000-000000000001",
    );
    let running = running_with_nested(&page);
    let card = running.split("<li data-colour").nth(1).unwrap();
    let logs = card
        .find("<ul aria-label=\"Logs\">")
        .unwrap_or_else(|| panic!("{page}"));
    assert!(card.contains("<pre data-log=\""), "{card}");
    assert!(!card.contains("class=\"peek\""), "{card}");
    assert_eq!(
        card[..logs].matches("<a ").count(),
        1,
        "only the card's close link before the tabs: {card}"
    );
    assert!(
        card[..logs].contains("<a href=\"/\" aria-label=\"Close Child log\">"),
        "{card}"
    );
    // The inlined ledger.js follows the log by this selector, so the markup it names must render.
    assert!(
        page.contains("[data-part=\"open-child\"] pre[data-log]"),
        "{page}"
    );
    // The readable view is kept across a refresh by this one.
    assert!(
        page.contains("[data-part=\"open-child\"] ol[data-readable]"),
        "{page}"
    );
    // The script follows the readable list by asking `/log` for the readable form.
    assert!(page.contains("'Log-View': 'readable'"), "{page}");
    let section = open_child_section(&page).unwrap_or_else(|| panic!("{page}"));
    assert!(section.contains("<pre data-log"), "{section}");
    assert_eq!(
        page.matches("<ul aria-label=\"Logs\">").count(),
        1,
        "{page}"
    );
}

#[test]
fn an_unopened_running_card_keeps_its_peek_and_has_no_logs() {
    let dir = scratch("unopened-card");
    let log = dir.join("child.log");
    fs::write(&log, "one\ntwo\n").unwrap();
    let at = rfc3339_ago(600);
    let (status, started) = one_busy_demo_child(&at);
    let events: Vec<_> = started
        .into_iter()
        .map(|(at, event)| (at, with_child_log(event, log.to_str().unwrap())))
        .collect();
    let page = seeded_page_of_status(&status, &events, "/?open=demo/1/elsewhere");
    assert!(page.contains("<pre class=\"peek\">"), "{page}");
    assert!(!page.contains("<ul aria-label=\"Logs\">"), "{page}");
}

#[test]
fn no_open_child_section_renders_outside_the_running_card() {
    let at = rfc3339_ago(600);
    let (status, events) = one_busy_demo_child(&at);
    let page = seeded_page_of_status(
        &status,
        &events,
        "/?open=01945f2c-0000-7000-8000-000000000001",
    );
    let running = running_with_nested(&page);
    assert_eq!(
        running
            .matches("<section aria-label=\"Open Child\" data-part=\"open-child\">")
            .count(),
        1
    );
    assert_eq!(
        page.matches("<section aria-label=\"Open Child\" data-part=\"open-child\">")
            .count(),
        1
    );
    // A key naming no Running card or History row opens nothing.
    let idle = idle_status();
    let page = seeded_page_of_status(
        &idle,
        &events,
        "/?open=01945f2c-0000-7000-8000-000000000001",
    );
    assert!(
        !page.contains("<section aria-label=\"Open Child\" data-part=\"open-child\">"),
        "{page}"
    );
    assert!(!page.contains("<ul aria-label=\"Logs\">"), "{page}");
}

/// Two finished `demo` Children, 1 (issue 7) ending before 2 (issue 8), so 2 is the first row.
fn two_finished_work_children() -> Vec<(&'static str, Event)> {
    let ended = |child: u64, issue: &str| {
        let log = format!("/var/lib/katabatic/projects/demo/logs/child-{child}.log");
        let mut event = child_ended_event("demo", child, &log, Some("complete"), &[]);
        let Event::ChildEnded { issue: field, .. } = &mut event else {
            unreachable!("not a ChildEnded event")
        };
        *field = Some(issue.into());
        event
    };
    let events = vec![
        ("2026-01-02T03:00:00Z", child_started("demo", 1, 1, "work")),
        ("2026-01-02T03:05:00Z", ended(1, "7")),
        ("2026-01-02T03:10:00Z", child_started("demo", 1, 2, "work")),
        ("2026-01-02T03:15:00Z", ended(2, "8")),
    ];
    events
}

fn idle_status() -> Status {
    status_with(1, idle_slots(1))
}

/// The History section's HTML with nested sections kept, ending at History's own `</section>`.
fn history_with_nested(page: &str) -> &str {
    let start = page.find(&section_open("History")).unwrap();
    let mut depth = 0;
    let mut at = start;
    loop {
        let rest = &page[at..];
        let close = rest
            .find("</section>")
            .unwrap_or_else(|| panic!("History never closes: {page}"));
        match rest.find("<section") {
            Some(open) if open < close => {
                depth += 1;
                at += open + "<section".len();
            }
            _ => {
                depth -= 1;
                at += close + "</section>".len();
                if depth == 0 {
                    return &page[start..at];
                }
            }
        }
    }
}

#[test]
fn opening_a_finished_child_puts_its_logs_in_history_after_its_row_and_before_the_next() {
    let events = two_finished_work_children();
    let page = seeded_page_of_status(
        &idle_status(),
        &events,
        "/?open=01945f2c-0000-7000-8000-000000000002",
    );
    let history = history_with_nested(&page);
    let logs = history
        .find("<ul aria-label=\"Logs\">")
        .unwrap_or_else(|| panic!("{page}"));
    assert!(logs > history.find(">#8 work<").unwrap(), "{history}");
    assert!(logs < history.find(">#7 work<").unwrap(), "{history}");
    assert_eq!(
        page.matches("<ul aria-label=\"Logs\">").count(),
        1,
        "{page}"
    );
    let open_child = "<section aria-label=\"Open Child\" data-part=\"open-child\">";
    assert_eq!(page.matches(open_child).count(), 1, "{page}");
    assert_eq!(history.matches(open_child).count(), 1, "{history}");
}

#[test]
fn a_finished_child_recorded_twice_opens_only_its_first_history_row() {
    let mut events = two_finished_work_children();
    let (started, ended) = (events[2].clone(), events[3].clone());
    events.extend([started, ended]);
    let page = seeded_page_of_status(
        &idle_status(),
        &events,
        "/?open=01945f2c-0000-7000-8000-000000000002",
    );
    assert_eq!(
        page.matches("<ul aria-label=\"Logs\">").count(),
        1,
        "{page}"
    );
}

#[test]
fn only_the_open_history_row_is_marked_open() {
    let events = two_finished_work_children();
    let page = seeded_page_of_status(
        &idle_status(),
        &events,
        "/?open=01945f2c-0000-7000-8000-000000000002",
    );
    let history = history_with_nested(&page);
    assert_eq!(history.matches("class=\"open\"").count(), 1, "{history}");
    let marked = history.find("class=\"open\"").unwrap();
    assert!(marked < history.find(">#8 work<").unwrap(), "{history}");
    assert!(marked < history.find("<ul aria-label=\"Logs\">").unwrap());
    let page = seeded_page_of_status(&idle_status(), &events, "/");
    assert!(!page.contains("class=\"open\""), "{page}");
}

#[test]
fn the_open_running_cards_line_and_close_keep_the_theme_while_its_slot_pill_still_opens() {
    let at = rfc3339_ago(600);
    let (status, events) = one_busy_demo_child(&at);
    let page = seeded_page_of_status(
        &status,
        &events,
        "/?theme=dark&tab=1&open=01945f2c-0000-7000-8000-000000000001",
    );
    let card = running_with_nested(&page)
        .split("<li data-colour")
        .nth(1)
        .unwrap();
    assert!(
        card.contains("<a href=\"/?theme=dark\" class=\"close\">Close</a>"),
        "{card}"
    );
    let before_line = card.split("<span class=\"run-line\">").next().unwrap();
    assert!(
        before_line.ends_with("<a href=\"/?theme=dark\" aria-label=\"Close Child log\">"),
        "{card}"
    );
    assert_eq!(
        hrefs(&page, "Slots"),
        ["/?theme=dark&amp;open=01945f2c-0000-7000-8000-000000000001".to_string()],
        "{page}"
    );
}

#[test]
fn the_open_history_row_links_to_close_and_other_rows_to_their_own_open() {
    let events = two_finished_work_children();
    let page = seeded_page_of_status(
        &idle_status(),
        &events,
        "/?theme=dark&tab=0&open=01945f2c-0000-7000-8000-000000000002",
    );
    let history = history_with_nested(&page);
    let row = |issue: &str| {
        let label = history.find(&format!(">#{issue} work<")).unwrap();
        let start = history[..label].rfind("href=\"").unwrap() + "href=\"".len();
        history[start..label].split('"').next().unwrap()
    };
    assert_eq!(row("8"), "/?theme=dark", "{history}");
    assert_eq!(
        row("7"),
        "/?theme=dark&amp;open=01945f2c-0000-7000-8000-000000000001",
        "{history}"
    );
}

#[test]
fn the_open_child_section_has_a_close_link_after_its_logs_that_goes_to_the_bare_page() {
    let events = two_finished_work_children();
    let page = seeded_page_of_status(
        &idle_status(),
        &events,
        "/?open=01945f2c-0000-7000-8000-000000000002",
    );
    let section = open_child_section(&page).unwrap_or_else(|| panic!("{page}"));
    let close = section
        .find("<a href=\"/\" class=\"close\">Close</a>")
        .unwrap_or_else(|| panic!("{section}"));
    assert!(close > section.find("</ul>").unwrap());
}

#[test]
fn close_and_the_view_toggle_sit_in_the_same_row_as_the_log_tabs() {
    let section = open_log_section_with("tabs-row", JSON_LOG, "&tab=1");
    let row = section
        .split("<div class=\"tabs\">")
        .nth(1)
        .and_then(|rest| rest.split("</div>").next())
        .unwrap_or_else(|| panic!("{section}"));
    for part in [
        "<ul aria-label=\"Logs\">",
        "class=\"view\"",
        "class=\"close\">Close</a>",
    ] {
        assert!(row.contains(part), "{part} in {row}");
    }
    assert!(
        row.find("</ul>").unwrap() < row.find("class=\"view\"").unwrap(),
        "{row}"
    );
}

/// A child-ended for `issue` of `project` with a web pull request and, if given, a
/// `settleReason`.
fn history_settled(
    at: u64,
    project: &str,
    child: u32,
    issue: u32,
    outcome: &str,
    reason: Option<&str>,
) -> (u64, Event) {
    let (at, mut event) = history_ended(at, project, child, issue, outcome);
    let Event::ChildEnded {
        pr_url,
        settle_reason,
        ..
    } = &mut event
    else {
        unreachable!("not a ChildEnded event")
    };
    *pr_url = Some(format!("https://example.test/pull/{issue}"));
    *settle_reason = reason.map(Into::into);
    (at, event)
}

#[test]
fn the_history_names_what_became_of_a_pull_request_by_its_settle_reason() {
    let mut events = Vec::new();
    let reasons = [
        (1, Some("merged")),
        (2, Some("auto-merge-enqueued")),
        (3, Some("manual")),
        (4, Some("merge-blocked")),
        (5, None),
        (6, Some("brand-new")),
        (7, Some("merge-guard-hit")),
        (8, Some("merge-guard-check-error")),
        (9, Some("tuning-provenance")),
    ];
    for (child, reason) in reasons {
        events.push(history_started(ago(900), "demo", child, "work"));
        events.push(history_settled(
            ago(800 - u64::from(child)),
            "demo",
            child,
            child,
            "complete",
            reason,
        ));
    }
    let page = root_page_of_root(&root_with_events(&events));
    let history = section_html(&page, "History");
    let outcome_of = |child: u32| {
        let row = history
            .split("<li")
            .find(|row| row.contains(&format!("/pull/{child}\"")))
            .unwrap();
        let start = row.find("<span data-outcome").unwrap();
        let end = start + row[start..].find("</span>").unwrap() + "</span>".len();
        row[start..end].to_string()
    };
    assert_eq!(
        outcome_of(1),
        "<span data-outcome data-settle=\"success\" title=\"merged\">merged</span>"
    );
    assert_eq!(
        outcome_of(2),
        "<span data-outcome data-settle=\"warning\" title=\"auto-merge-enqueued\">auto-merge queued</span>"
    );
    assert_eq!(
        outcome_of(3),
        "<span data-outcome data-settle=\"warning\" title=\"manual\">left open</span>"
    );
    assert_eq!(
        outcome_of(4),
        "<span data-outcome data-settle=\"warning\" title=\"merge-blocked\">left open</span>"
    );
    assert_eq!(outcome_of(5), "<span data-outcome>complete</span>");
    assert_eq!(
        outcome_of(6),
        "<span data-outcome title=\"brand-new\">complete</span>"
    );
    for (child, reason) in [
        (7, "merge-guard-hit"),
        (8, "merge-guard-check-error"),
        (9, "tuning-provenance"),
    ] {
        assert_eq!(
            outcome_of(child),
            format!(
                "<span data-outcome data-settle=\"warning\" title=\"{reason}\">left open</span>"
            )
        );
    }
}

/// A research Child's `child-ended` for issue `100 + child`: no pull request, a `verdict` settle
/// and the verdict in `why`.
fn history_verdict(at: u64, project: &str, child: u32, why: &str) -> (u64, Event) {
    let (at, mut event) = history_ended(at, project, child, 100 + child, "complete");
    settle_as_verdict(&mut event, why);
    (at, event)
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

/// The outcome span of the History row of issue `100 + child`.
fn history_outcome_span(history: &str, child: u32) -> String {
    let row = history
        .split("<li")
        .find(|row| row.contains(&format!("#{}", 100 + child)))
        .unwrap();
    let start = row.find("<span data-outcome").unwrap();
    let end = start + row[start..].find("</span>").unwrap() + "</span>".len();
    row[start..end].to_string()
}

#[test]
fn a_research_childs_verdict_is_its_outcome_in_the_history() {
    let mut events = Vec::new();
    for (child, word) in [(1, "recommend"), (2, "reject"), (3, "unclear")] {
        events.push(history_started(ago(900), "demo", child, "research"));
        events.push(history_verdict(
            ago(800 - u64::from(child)),
            "demo",
            child,
            &format!("verdict {word}"),
        ));
    }
    let page = root_page_of_root(&root_with_events(&events));
    let history = section_html(&page, "History");
    for (child, tone, word) in [
        (1, "success", "recommend"),
        (2, "muted", "reject"),
        (3, "warning", "unclear"),
    ] {
        assert_eq!(
            history_outcome_span(history, child),
            format!("<span data-outcome data-settle=\"{tone}\" title=\"verdict\">{word}</span>")
        );
    }
    assert_eq!(history.matches("data-tone=\"success\"").count(), 3);
}

#[test]
fn an_outcome_that_is_not_complete_keeps_its_own_word_and_gets_no_settle_title() {
    let page = root_page_of_root(&root_with_events(&[
        history_started(ago(900), "demo", 1, "work"),
        history_settled(ago(800), "demo", 1, 21, "failed", Some("manual")),
    ]));
    let history = section_html(&page, "History");
    let row = history
        .split("<li")
        .find(|row| row.contains("/pull/21\""))
        .unwrap();
    let start = row.find("<span data-outcome").unwrap();
    let end = start + row[start..].find("</span>").unwrap() + "</span>".len();
    assert_eq!(&row[start..end], "<span data-outcome>failed</span>");
}

#[test]
fn a_late_merge_turns_left_open_and_queued_rows_into_merged_later() {
    let merged = |at: u64, project: &str, issue: u32| {
        let event = Event::PrMerged {
            project: project.into(),
            slot: None,
            child: None,
            child_id: None,
            issue: issue.to_string(),
            pr_url: None,
            late: true,
        };
        (at, event)
    };
    let mut events = Vec::new();
    let rows = [
        (1, "demo", 11, "manual"),
        (2, "demo", 12, "auto-merge-enqueued"),
        (3, "demo", 13, "merged"),
        (4, "demo", 14, "manual"),
        (5, "other", 15, "manual"),
    ];
    for (child, project, issue, reason) in rows {
        events.push(history_started(ago(900), project, child, "work"));
        events.push(history_settled(
            ago(800),
            project,
            child,
            issue,
            "complete",
            Some(reason),
        ));
    }
    events.push(merged(ago(100), "demo", 11));
    events.push(merged(ago(100), "demo", 12));
    events.push(merged(ago(100), "demo", 13));
    // Another Project's issue 14 and another issue of the same Project do not count.
    events.push(merged(ago(100), "other", 14));
    events.push(merged(ago(100), "demo", 15));
    let page = root_page_of_root(&root_with_events(&events));
    let history = section_html(&page, "History");
    let outcome_of = |issue: u32| {
        let row = history
            .split("<li")
            .find(|row| row.contains(&format!("/pull/{issue}\"")))
            .unwrap();
        let start = row.find("<span data-outcome").unwrap();
        row[start..start + row[start..].find("</span>").unwrap()].to_string()
    };
    let shown = |issue: u32| {
        let cell = outcome_of(issue);
        cell[cell.find('>').unwrap() + 1..].to_string()
    };
    assert_eq!(shown(11), "merged later");
    assert!(outcome_of(11).contains("data-settle=\"success\""));
    assert!(outcome_of(11).contains("title=\"manual\""));
    assert_eq!(shown(12), "merged later");
    assert_eq!(shown(13), "merged");
    assert_eq!(shown(14), "left open");
    assert_eq!(shown(15), "left open");
}

#[test]
fn failures_only_does_not_list_a_pull_request_left_open() {
    let root = root_with_events(&[
        history_started(ago(900), "demo", 1, "work"),
        history_started(ago(800), "demo", 2, "work"),
        history_settled(ago(700), "demo", 1, 11, "complete", Some("manual")),
        history_ended(ago(600), "demo", 2, 12, "failed"),
    ]);
    let page = root_page_of_root_at(&root, "/?failed=1");
    let rows = pill_texts(&page, "History");
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert!(rows[0].contains("#12"), "{rows:?}");
    let all = root_page_of_root(&root);
    assert!(section_html(&all, "History").contains("data-tone=\"success\""));
}

#[test]
fn the_settle_colours_come_after_the_row_tones_so_they_win_the_tie() {
    let page = root_page_of_root(&root_with_events(&[]));
    let at = |needle: &str| page.find(needle).unwrap_or_else(|| panic!("{needle}"));
    let tone = at("[data-tone=\"failure\"] [data-outcome]");
    let warning = at("[data-outcome][data-settle=\"warning\"] { color: var(--warning); }");
    assert!(tone < warning);
    at("[data-outcome][data-settle=\"success\"] { color: var(--success); }");
}

#[test]
fn an_unknown_verdict_word_shows_as_written_in_a_neutral_tone() {
    let page = root_page_of_root(&root_with_events(&[
        history_started(ago(900), "demo", 1, "research"),
        history_verdict(ago(800), "demo", 1, "verdict defer"),
        history_started(ago(900), "demo", 2, "research"),
        history_verdict(ago(790), "demo", 2, "verdict <b>"),
    ]));
    let history = section_html(&page, "History");
    assert_eq!(
        history_outcome_span(history, 1),
        "<span data-outcome data-settle=\"neutral\" title=\"verdict\">defer</span>"
    );
    assert_eq!(
        history_outcome_span(history, 2),
        "<span data-outcome data-settle=\"neutral\" title=\"verdict\">&lt;b&gt;</span>"
    );
    assert_eq!(history.matches("data-tone=\"success\"").count(), 2);

    let at = |needle: &str| page.find(needle).unwrap_or_else(|| panic!("{needle}"));
    let row_tone = at("[data-tone=\"success\"] [data-outcome]");
    let muted = at("[data-outcome][data-settle=\"muted\"] { color: var(--muted); }");
    let neutral = at("[data-outcome][data-settle=\"neutral\"] { color: inherit; }");
    assert!(row_tone < muted && row_tone < neutral);
}

#[test]
fn a_research_child_that_failed_shows_as_failed_in_the_history() {
    let mut events = vec![
        history_started(ago(900), "demo", 1, "research"),
        history_ended(ago(800), "demo", 1, 101, "failed"),
        history_started(ago(900), "demo", 2, "research"),
        history_ended(ago(790), "demo", 2, 102, "failed"),
    ];
    // A `verdict` settle reason does not make a failed Child a verdict.
    settle_as_verdict(&mut events[3].1, "verdict recommend");
    let page = root_page_of_root(&root_with_events(&events));
    let history = section_html(&page, "History");
    for child in [1, 2] {
        assert_eq!(
            history_outcome_span(history, child),
            "<span data-outcome>failed</span>"
        );
    }
    assert_eq!(history.matches("data-tone=\"failure\"").count(), 2);
    assert_eq!(history.matches("data-tone=\"success\"").count(), 0);
}

#[test]
fn failures_only_leaves_out_every_verdict_but_keeps_a_failed_child() {
    let mut events = Vec::new();
    for (child, word) in [
        (1, "recommend"),
        (2, "reject"),
        (3, "unclear"),
        (4, "defer"),
    ] {
        events.push(history_started(ago(900), "demo", child, "research"));
        events.push(history_verdict(
            ago(800 - u64::from(child)),
            "demo",
            child,
            &format!("verdict {word}"),
        ));
    }
    events.push(history_started(ago(900), "demo", 5, "research"));
    events.push(history_ended(ago(700), "demo", 5, 105, "failed"));
    let root = root_with_events(&events);
    let rows = pill_texts(&root_page_of_root_at(&root, "/?failed=1"), "History");
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert!(rows[0].contains("#105"), "{rows:?}");
    let all = root_page_of_root(&root);
    assert_eq!(pill_texts(&all, "History").len(), 5);
}

#[test]
fn a_research_childs_page_names_its_verdict_as_its_outcome() {
    let mut ended = child_ended_event("demo", 7, "/logs/child-7.log", Some("complete"), &[]);
    settle_as_verdict(&mut ended, "verdict reject");
    let events = [
        (
            "2026-01-02T03:04:05Z",
            child_started("demo", 1, 7, "research"),
        ),
        ("2026-01-02T03:04:11Z", ended),
    ];
    let response = seeded_page(&events, &format!("/child/{}", child_id_of(7)));
    assert!(response.starts_with("HTTP/1.1 200"), "{response}");
    let body = body_of(&response);
    assert!(
        body.contains("<dt>Outcome</dt><dd data-outcome data-tone=\"success\">reject</dd>"),
        "{body}"
    );
}

#[test]
fn a_projects_palette_position_is_the_same_under_every_look() {
    let status = Status {
        children: vec![child_status(1, "demo", 0, "work", Some("10"))],
        projects: ["demo", "other", "extra", "more", "again", "tenth"]
            .map(project_status)
            .to_vec(),
        ..status_with(2, vec![busy_slot(0, "demo", 1), idle_slot(1)])
    };
    let dashboard = dashboard_of_status_at(fixed_status_time(), &status);

    let neutral = page_of(&dashboard, "/");
    for look in [
        "solarized",
        "catppuccin-frappe",
        "catppuccin-macchiato",
        "catppuccin-mocha",
        "gruvbox",
        "tokyo-night",
        "tokyo-night-storm",
        "tokyo-night-moon",
        "dracula",
        "nord",
        "nord-snow-storm",
    ] {
        let page = page_of(&dashboard, &format!("/?look={look}"));
        for label in ["Projects", "Slots"] {
            let colours = colours_of(&neutral, label);
            assert!(colours.iter().any(Option::is_some), "{label}: {neutral}");
            assert_eq!(colours_of(&page, label), colours, "{look} {label}");
        }
    }
}

#[test]
fn the_header_switch_shows_an_icon_not_words_and_one_per_setting() {
    let icons: Vec<String> = ["/", "/?theme=light", "/?theme=dark"]
        .into_iter()
        .map(|target| {
            let page = ledger_page_at(target);
            let (_, name, icon) = theme_switch_parts(&page);
            assert!(
                theme_element(&page).contains(&format!(" title=\"{name}\"")),
                "{target}: {page}"
            );
            assert!(!visible_text(&page).contains("Theme: "), "{target}: {page}");
            assert!(icon.contains("aria-hidden=\"true\""), "{target}: {icon}");
            assert!(icon.contains("stroke=\"currentColor\""), "{target}: {icon}");
            assert!(!icon.contains("<title"), "{target}: {icon}");
            icon
        })
        .collect();
    assert_ne!(icons[0], icons[1]);
    assert_ne!(icons[1], icons[2]);
    assert_ne!(icons[0], icons[2]);
}

/// A drill-in page for Child 1 whose Child log and two Pass logs exist, with `query` appended.
fn drill_in_with_logs(query: &str) -> String {
    let root = scratch("drill-in-tabs");
    let dir = root.join("projects/demo");
    fs::create_dir_all(&dir).unwrap();
    let logs = ["child.log", "pass-1.log", "pass-2.log"].map(|name| {
        let path = dir.join(name);
        fs::write(&path, format!("text of {name}\n")).unwrap();
        path.to_str().unwrap().to_string()
    });
    seed_events(
        &root,
        &[
            (
                "2026-01-02T03:00:00Z",
                child_started_with_log("demo", 1, &logs[0]),
            ),
            (
                "2026-01-02T03:00:05Z",
                box_started_event("demo", 1, &logs[1]),
            ),
            (
                "2026-01-02T03:00:09Z",
                box_started_event("demo", 1, &logs[2]),
            ),
        ],
    );
    let dashboard = Dashboard::start(&root, &["--listen", "127.0.0.1:0"]);
    let response = dashboard.get(&format!("/child/{}{query}", child_id_of(1)));
    assert!(response.starts_with("HTTP/1.1 200"), "{response}");
    body_of(&response).to_string()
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

/// The Ledger at `target` from a Dashboard whose description names `look` as its default.
fn ledger_page_defaulting_to(look: &str, target: &str) -> String {
    ledger_page_described_by(&description_with_look("default-look", Some(look)), target)
}

/// The Ledger at `target` from a Dashboard started with `--description description`.
fn ledger_page_described_by(description: &Path, target: &str) -> String {
    let root = scratch("default-look-root");
    status::write(&root, fixed_status_time(), &status_with(1, idle_slots(1))).unwrap();
    let dashboard = Dashboard::start(
        &root,
        &[
            "--listen",
            "127.0.0.1:0",
            "--description",
            description.to_str().unwrap(),
        ],
    );
    let response = dashboard.get(target);
    assert!(response.starts_with("HTTP/1.1 200"), "{response}");
    body_of(&response).to_string()
}

#[test]
fn a_drill_ins_logs_are_tabs_with_the_child_log_first_and_tab_selects_one() {
    let body = drill_in_with_logs("?tz=60");
    let tabs = [
        "<a href=\"/child/01945f2c-0000-7000-8000-000000000001?tz=60&amp;tab=0\" aria-current=\"page\">Child log</a>",
        "<a href=\"/child/01945f2c-0000-7000-8000-000000000001?tz=60&amp;tab=1\">Pass log 1</a>",
        "<a href=\"/child/01945f2c-0000-7000-8000-000000000001?tz=60&amp;tab=2\">Pass log 2</a>",
    ];
    let mut from = 0;
    for tab in tabs {
        let at = body[from..]
            .find(tab)
            .unwrap_or_else(|| panic!("{tab}: {body}"));
        from += at + tab.len();
    }
    assert!(body.contains("text of child.log"), "{body}");
    assert!(!body.contains("text of pass-"), "{body}");
    let body = drill_in_with_logs("?tab=2&tz=60");
    assert!(body.contains("text of pass-2.log"), "{body}");
    assert!(!body.contains("text of child.log"), "{body}");
    assert!(
        body.contains("<a href=\"/child/01945f2c-0000-7000-8000-000000000001?tz=60&amp;tab=2\" aria-current=\"page\">Pass log 2</a>"),
        "{body}"
    );
    assert!(!body.contains("class=\"close\""), "{body}");
}

#[test]
fn the_drills_in_log_sits_in_the_child_section_the_script_swaps() {
    let root = scratch("drill-in-follow");
    let log = root.join("child-3.log");
    fs::write(&log, "working\n").unwrap();
    seed_events(
        &root,
        &[(
            "2026-01-02T03:04:05Z",
            child_started_with_log("demo", 3, log.to_str().unwrap()),
        )],
    );
    let dashboard = Dashboard::start(&root, &["--listen", "127.0.0.1:0"]);
    let page = dashboard.get(&format!("/child/{}", child_id_of(3)));
    let page = body_of(&page);
    let child = page
        .find("<section aria-label=\"Child\" data-part=\"child\" data-colour=")
        .unwrap_or_else(|| panic!("no Child section: {page}"));
    let (facts_end, open) = (
        page.find("</dl>").unwrap(),
        page.find("<section aria-label=\"Open Child\" data-part=\"open-child\">")
            .unwrap(),
    );
    let log = page.find("<pre data-log=").unwrap();
    assert!(
        child < facts_end && facts_end < open && open < log,
        "{page}"
    );
    // Both sections close after the log, so the Child section holds it.
    assert!(page[log..].matches("</section>").count() >= 2, "{page}");
    assert!(page.contains("data-since="), "{page}");
    let script = dashboard.get(&format!("/child/{}", child_id_of(3)));
    assert!(script.contains("'[data-part=\"child\"]'"), "{script}");
}

/// A State root whose status file names one Project, and with one event.
fn root_with_a_project_and_an_event() -> PathBuf {
    let root = scratch("list-pages");
    let status = Status {
        projects: vec![project_status("demo")],
        ..status_with(1, idle_slots(1))
    };
    status::write(&root, fixed_status_time(), &status).unwrap();
    let sweep_failed = Event::SweepFailed {
        project: "demo".into(),
        output: None,
    };
    seed_events(&root, &[("2026-01-02T03:04:06Z", sweep_failed)]);
    root
}

#[test]
fn the_list_pages_carry_the_parts_the_script_swaps_and_only_ordinary_links() {
    let root = root_with_a_project_and_an_event();
    for (path, part, selector) in [(
        "/projects",
        " data-part=\"project\" data-colour=\"",
        "'[data-part=\"project\"]'",
    )] {
        let page = root_page_of_root_at(&root, path);
        assert!(page.contains("<script type=\"module\">"), "{path}: {page}");
        assert!(page.contains(part), "{path}: {page}");
        assert!(page.contains(selector), "{path} script lacks {selector}");
        assert!(
            page.contains("<p data-part=\"status-age\""),
            "{path}: {page}"
        );
        let anchors: Vec<&str> = without_script(&page).split("<a ").skip(1).collect();
        assert!(!anchors.is_empty(), "{path}: {page}");
        for anchor in anchors {
            let href = anchor
                .strip_prefix("href=\"")
                .and_then(|rest| rest.split('"').next());
            assert!(
                href.is_some_and(|href| {
                    !href.is_empty() && !href.starts_with('#') && !href.starts_with("javascript:")
                }),
                "{path}: not an ordinary link: <a {anchor}"
            );
        }
        let markup = without_script(&page);
        assert!(!markup.contains(" onclick="), "{path}: {page}");
        assert!(!markup.contains(" onmouse"), "{path}: {page}");
    }
}

#[test]
fn the_list_pages_header_age_carries_the_instant_it_is_measured_from() {
    let root = root_with_a_project_and_an_event();
    let page = root_page_of_root_at(&root, "/projects");
    assert!(
        page.contains("<p data-part=\"status-age\" data-ago=\"1767323045\">Status written "),
        "{page}"
    );
}

/// The page after its script, which names selectors the markup checks must not mistake for markup.
fn without_script(page: &str) -> &str {
    page.split_once("</script>").map_or(page, |(_, rest)| rest)
}

#[test]
fn the_list_pages_script_leaves_their_links_to_the_browser() {
    let root = root_with_a_project_and_an_event();
    let page = root_page_of_root_at(&root, "/projects");
    let script = page.split_once("<script type=\"module\">").unwrap().1;
    let click = script.split("addEventListener('click'").nth(1).unwrap();
    let handler = click.split("\n});").next().unwrap();
    let guard = "if (location.pathname === '/projects' || location.pathname === '/events') return;";
    let guarded = handler
        .find(guard)
        .unwrap_or_else(|| panic!("click handler lacks `{guard}`: {handler}"));
    let parsed = handler.find("new URL(").unwrap();
    assert!(
        guarded < parsed,
        "the guard must precede new URL(: {handler}"
    );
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
fn a_childs_page_lists_its_own_image_build_events_apart_from_the_box_build() {
    let events = [
        ("2026-01-02T03:00:00Z", child_started("demo", 1, 1, "work")),
        ("2026-01-02T03:00:10Z", image_build_event(true, "demo", 1)),
        ("2026-01-02T03:00:20Z", image_build_event(false, "demo", 1)),
        ("2026-01-02T03:00:30Z", image_build_event(true, "demo", 2)),
    ];
    let body = seeded_page(&events, &format!("/child/{}", child_id_of(1)));
    let list = body
        .split("<ul data-image-build>")
        .nth(1)
        .and_then(|rest| rest.split("</ul>").next())
        .unwrap_or_else(|| panic!("no image build list: {body}"));
    let rows: Vec<&str> = list.split("<li data-event").skip(1).collect();
    assert_eq!(rows.len(), 2, "{list}");
    assert!(
        rows[0].contains("<span data-sentence>Child 1 began building its Box image</span>"),
        "{list}"
    );
    assert!(
        rows[1].contains("<span data-sentence>Child 1 finished building its Box image</span>"),
        "{list}"
    );
    assert!(!list.contains("Box build"), "{list}");
    assert!(!list.contains("<a "), "{list}");
    // With its date, as the rest of the page shows times: a Child may run past midnight.
    assert!(
        rows[0].contains("<time datetime=\"2026-01-02T03:00:10Z\">2026-01-02 03:00</time>"),
        "{list}"
    );
}

#[test]
fn a_childs_page_without_an_image_build_has_no_such_list() {
    let events = [("2026-01-02T03:00:00Z", child_started("demo", 1, 1, "work"))];
    let body = seeded_page(&events, &format!("/child/{}", child_id_of(1)));
    assert!(!body.contains("data-image-build"), "{body}");
}

#[test]
fn a_childs_page_whose_image_build_events_cannot_be_read_has_no_such_list() {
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
    let body = dashboard.get(&format!("/child/{}", child_id_of(1)));
    assert!(body.contains("<dt>Pull request</dt>"), "{body}");
    assert!(!body.contains("Box image"), "{body}");
    assert!(!body.contains("data-image-build"), "{body}");
}

#[test]
fn a_plain_projects_card_has_an_anchor_and_history_and_events_links_keeping_only_the_settings() {
    let page = page_of_status(
        &status_of_projects(vec![project_status("demo")]),
        "/projects?look=nord&theme=dark&tz=60&open=x&tab=y&project=z&failed=1&kind=k&routine=r",
    );
    let card = page
        .split(CARD)
        .nth(1)
        .unwrap()
        .split("</article>")
        .next()
        .unwrap();
    assert!(
        page.contains("<article class=\"project\" id=\"demo\""),
        "{page}"
    );
    assert!(
        card.contains(
            "<a href=\"/?look=nord&amp;theme=dark&amp;tz=60&amp;project=demo\">History</a>"
        ),
        "{card}"
    );
    assert!(
        card.contains(
            "<a href=\"/events?look=nord&amp;theme=dark&amp;tz=60&amp;project=demo\">Events</a>"
        ),
        "{card}"
    );
}

#[test]
fn a_plain_projects_card_links_without_settings_to_a_bare_project_filter() {
    let page = page_of_status(
        &status_of_projects(vec![project_status("demo")]),
        "/projects",
    );
    assert!(
        page.contains("<a href=\"/?project=demo\">History</a>"),
        "{page}"
    );
    assert!(
        page.contains("<a href=\"/events?project=demo\">Events</a>"),
        "{page}"
    );
}

#[test]
fn a_non_plain_projects_card_has_no_anchor_or_links_and_is_escaped() {
    let page = page_of_status(
        &status_of_projects(vec![project_status("<b>demo&")]),
        "/projects?look=nord",
    );
    let card = page
        .split(CARD)
        .nth(1)
        .unwrap()
        .split("</article>")
        .next()
        .unwrap();
    assert!(!card.contains("id="), "{card}");
    assert!(!card.contains("<a "), "{card}");
    assert!(card.contains("&lt;b&gt;demo&amp;"), "{card}");
    assert!(!page.contains("<b>demo"), "{page}");
}

#[test]
fn a_page_with_no_look_opens_in_the_default_look_the_description_names() {
    let page = ledger_page_defaulting_to("dracula", "/");
    assert!(
        page.contains("<html lang=\"en\" data-look=\"dracula\">"),
        "{page}"
    );
}

#[test]
fn a_description_naming_the_ledger_or_no_look_opens_in_the_ledgers_own_look() {
    for look in [Some("ledger"), None] {
        let description = description_with_look("ledger-default", look);
        let page = ledger_page_described_by(&description, "/");
        assert!(page.contains("<html lang=\"en\">"), "{look:?}: {page}");
    }
}

#[test]
fn a_look_in_the_query_overrides_the_default_look() {
    let page = ledger_page_defaulting_to("dracula", "/?look=solarized");
    assert!(
        page.contains("<html lang=\"en\" data-look=\"solarized\">"),
        "{page}"
    );
    let page = ledger_page_defaulting_to("dracula", "/?look=ledger");
    assert!(page.contains("<html lang=\"en\">"), "{page}");
}

#[test]
fn an_unknown_look_in_the_query_falls_to_the_default_look() {
    for target in ["/?look=sepia", "/?look=", "/?look=SOLARIZED", "/?look"] {
        let page = ledger_page_defaulting_to("dracula", target);
        assert!(
            page.contains("<html lang=\"en\" data-look=\"dracula\">"),
            "{target}: {page}"
        );
    }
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
    let path = "/projects";
    let response = dashboard.get(path);
    assert!(
        response.contains("<html lang=\"en\" data-look=\"dracula\">"),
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
fn the_look_menu_links_the_default_look_without_look_and_the_ledger_with_it() {
    let page = ledger_page_defaulting_to("dracula", "/?theme=dark");
    let entries = look_menu(&page);
    let href_of = |name: &str| {
        entries
            .iter()
            .find(|entry| entry.1 == name)
            .unwrap_or_else(|| panic!("no {name} in {entries:?}"))
            .0
            .clone()
    };
    assert_eq!(href_of("Dracula"), "/?theme=dark");
    assert_eq!(href_of("Ledger"), "/?theme=dark&amp;look=ledger");
    assert_eq!(href_of("Nord"), "/?theme=dark&amp;look=nord");
    let current: Vec<&str> = entries
        .iter()
        .filter(|entry| entry.2)
        .map(|entry| entry.1.as_str())
        .collect();
    assert_eq!(current, ["Dracula"]);

    let page = ledger_page_defaulting_to("dracula", "/?look=ledger");
    let entries = look_menu(&page);
    assert_eq!(entries[0], ("/?look=ledger".into(), "Ledger".into(), true));
}

#[test]
fn a_one_sided_default_look_behaves_as_any_one_sided_look() {
    let page = ledger_page_defaulting_to("nord", "/?theme=light");
    assert!(
        page.contains("<html lang=\"en\" data-look=\"nord\">"),
        "{page}"
    );
    assert!(page.contains("Dark only"), "{page}");
    assert!(
        look_menu(&page).iter().any(|e| e.0 == "/?theme=light"),
        "{page}"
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

/// The page at `path` a Dashboard serves over a State root `prepare` has set up, with the State
/// root left as it was found.
fn page_over(label: &str, path: &str, prepare: impl FnOnce(&Path)) -> String {
    let root = scratch(label);
    prepare(&root);
    let before = tree(&root);
    let dashboard = Dashboard::start(&root, &["--listen", "127.0.0.1:0"]);
    let response = dashboard.get(path);
    assert_eq!(tree(&root), before, "serving wrote under the State root");
    assert!(response.starts_with("HTTP/1.1 200"), "{response}");
    let body = body_of(&response).to_string();
    assert!(body.contains("<nav"), "the page does not answer: {body}");
    body
}

/// The drill-in of Child 7 over a State root `prepare` has set up.
fn drill_in_over(label: &str, prepare: impl FnOnce(&Path)) -> String {
    page_over(label, &format!("/child/{}", child_id_of(7)), prepare)
}

#[test]
fn a_drill_in_with_no_events_database_says_so() {
    let body = drill_in_over("no-database", |_| {});
    assert!(body.contains("No Events database"), "{body}");
}

#[test]
fn a_drill_in_over_a_database_that_cannot_be_opened_says_why() {
    let body = drill_in_over("unopenable", |root| {
        fs::write(
            root.join("katabatic.db"),
            "this is not a database".repeat(100),
        )
        .unwrap();
    });
    assert!(
        body.contains("The Events database cannot be opened: "),
        "{body}"
    );
    assert!(body.contains("not a database"), "{body}");
}

#[test]
fn a_drill_in_over_a_database_that_fails_a_read_says_it_cannot_be_read() {
    let body = drill_in_over("unreadable", |root| {
        let db = rusqlite::Connection::open(root.join("katabatic.db")).unwrap();
        db.execute_batch(
            "CREATE VIEW events_v1 AS SELECT 1 AS x; CREATE VIEW children_v1 AS SELECT 1 AS x;",
        )
        .unwrap();
    });
    assert!(
        body.contains("The Events database cannot be read: "),
        "{body}"
    );
    assert!(!body.contains("cannot be opened"), "{body}");
}

#[test]
fn a_drill_in_over_a_database_without_its_views_names_them() {
    let body = drill_in_over("no-views", |root| {
        let db = rusqlite::Connection::open(root.join("katabatic.db")).unwrap();
        db.execute_batch("CREATE TABLE unrelated (x)").unwrap();
    });
    assert!(
        body.contains("lacks the <code>events_v1</code> and <code>children_v1</code> views"),
        "{body}"
    );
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
fn links_open_the_child_they_were_made_for_when_two_share_a_number() {
    let second_id = "01945f2c-0000-7000-8000-0000000000b1";
    let first_id = child_id_of(1);
    let (first_ended, second_ended) = (ago(400), ago(100));
    let second = |event| with_child_id(event, second_id);
    let (_, first_started) = history_started(ago(600), "alpha", 1, "work");
    let (_, second_started) = history_started(ago(300), "alpha", 1, "work");
    let (_, first_end) = history_ended(first_ended, "alpha", 1, 11, "complete");
    let (_, second_end) = history_ended(second_ended, "alpha", 1, 22, "complete");
    let root = root_with_events(&[
        (ago(600), first_started),
        (first_ended, first_end),
        (ago(300), second(second_started)),
        (second_ended, second(second_end)),
    ]);
    let dashboard = Dashboard::start(&root, &["--listen", "127.0.0.1:0"]);
    let page = body_of(&dashboard.get("/")).to_string();
    let links = hrefs(&page, "History");
    for (id, issue) in [(second_id, "22"), (first_id.as_str(), "11")] {
        let link = format!("/?open={id}");
        assert!(links.contains(&link), "{links:?}");
        let opened = body_of(&dashboard.get(&link)).to_string();
        let row = section_html(&opened, "History")
            .split("<li")
            .find(|row| row.contains("class=\"open\""))
            .unwrap_or_else(|| panic!("no open row: {opened}"))
            .to_string();
        assert!(row.contains(&format!("#{issue} work")), "{row}");
        let drill_in = body_of(&dashboard.get(&format!("/child/{id}"))).to_string();
        assert!(
            drill_in.contains(&format!("<dd>{issue}</dd>")),
            "{drill_in}"
        );
    }
    let events = api_json(&dashboard, "/api/v0/events");
    let events = events["events"].as_array().unwrap();
    assert_eq!(events.len(), 4, "{events:?}");
    for id in [first_id.as_str(), second_id] {
        let of_child = events.iter().filter(|event| event["childId"] == id).count();
        assert_eq!(of_child, 2, "{id}: {events:?}");
    }
}

#[test]
fn a_running_card_with_no_events_database_explains_the_missing_link_and_keeps_the_status_files_facts()
 {
    let root = scratch("running-no-database");
    status::write(&root, fixed_status_time(), &demo_running_status()).unwrap();
    let at = rfc3339_ago(600);
    seed_events(&root, &[(at.as_str(), child_started("demo", 0, 1, "work"))]);
    for suffix in ["", "-wal", "-shm"] {
        let _ = fs::remove_file(root.join(format!("katabatic.db{suffix}")));
    }
    let page = root_page_of_root(&root);
    let running = section_html(&page, "Running");
    assert!(
        running.contains("No Events database in this State root"),
        "{running}"
    );
    assert!(
        running.contains("<b>demo</b> <span class=\"issue\">#10</span> <em>work</em>"),
        "{running}"
    );
    assert!(!running.contains("<a "), "{running}");
}

#[test]
fn the_running_cards_read_no_events_file() {
    let root = scratch("running-no-events-files");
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
    let page = root_page_of_root(&root);
    let running = section_html(&page, "Running");
    assert!(
        running.contains("<span class=\"chip\">initial pass</span>"),
        "{running}"
    );
    assert!(running.contains("one\ntwo"), "{running}");
    assert!(
        running.contains(&format!("href=\"/?open={}", child_id_of(1))),
        "{running}"
    );
}

/// A State root with live `demo` Child 1 in Slot 0 and an earlier Katabatic's leftover of the
/// same number in Slot 1, each with a `child-started` line; returns the root and the leftover's
/// identity.
fn live_and_leftover_of_one_number(label: &str) -> (PathBuf, String) {
    let status = Status {
        children: vec![child_status(1, "demo", 0, "work", Some("10"))],
        leftovers: vec![leftover_status(1, "demo", 1, Some("5"))],
        ..status_with(2, vec![busy_slot(0, "demo", 1), busy_slot(1, "demo", 1)])
    };
    let root = scratch(label);
    status::write(&root, fixed_status_time(), &status).unwrap();
    let leftover_id = child_id_of(0x51);
    let (old, recent) = (rfc3339_ago(5 * 3_600), rfc3339_ago(600));
    seed_events(
        &root,
        &[
            (
                old.as_str(),
                with_child_id(child_started("demo", 1, 1, "work"), &leftover_id),
            ),
            (recent.as_str(), child_started("demo", 0, 1, "work")),
        ],
    );
    (root, leftover_id)
}

#[test]
fn with_no_events_database_a_leftover_card_links_nothing_and_does_not_take_the_live_childs_record()
{
    let (root, _) = live_and_leftover_of_one_number("leftover-no-database");
    for suffix in ["", "-wal", "-shm"] {
        let _ = fs::remove_file(root.join(format!("katabatic.db{suffix}")));
    }
    let page = root_page_of_root(&root);
    assert_eq!(hrefs(&page, "Running"), Vec::<String>::new(), "{page}");
    assert!(
        section_html(&page, "Running").contains("No Events database"),
        "{page}"
    );
}

#[test]
fn a_leftover_does_not_take_the_live_childs_record_when_the_database_has_no_running_row() {
    let (root, leftover_id) = live_and_leftover_of_one_number("leftover-lagging-database");
    let db = rusqlite::Connection::open(root.join("katabatic.db")).unwrap();
    db.execute("DELETE FROM children WHERE id = ?1", [child_id_of(1)])
        .unwrap();
    drop(db);
    let page = root_page_of_root(&root);
    assert_eq!(
        hrefs(&page, "Running"),
        [format!("/?open={leftover_id}")],
        "{page}"
    );
    assert!(!page.contains("Events database"), "{page}");
}

#[test]
fn a_running_card_opens_the_running_child_not_an_ended_one_of_its_number() {
    let running_id = "01945f2c-0000-7000-8000-0000000000b1";
    let logs = scratch("running-shared-number");
    let (ended_log, running_log) = (logs.join("ended.log"), logs.join("running.log"));
    fs::write(&ended_log, "from the ended child\n").unwrap();
    fs::write(&running_log, "from the running child\n").unwrap();
    let (ended_log, running_log) = (ended_log.to_str().unwrap(), running_log.to_str().unwrap());
    let (first_at, ended_at, second_at) = (rfc3339_ago(900), rfc3339_ago(600), rfc3339_ago(300));
    let events = [
        (
            first_at.as_str(),
            with_child_log(child_started("demo", 0, 1, "work"), ended_log),
        ),
        (
            ended_at.as_str(),
            child_ended_event("demo", 1, ended_log, Some("complete"), &[]),
        ),
        (
            second_at.as_str(),
            with_child_id(
                with_child_log(child_started("demo", 0, 1, "work"), running_log),
                running_id,
            ),
        ),
    ];
    let link = format!("/?open={running_id}");
    let page = seeded_root_page_of_status(&demo_running_status(), &events);
    assert_eq!(
        hrefs(&page, "Running"),
        std::slice::from_ref(&link),
        "{page}"
    );
    let opened = seeded_page_of_status(&demo_running_status(), &events, &link);
    let running = section_html(&opened, "Running");
    assert!(running.contains("from the running child"), "{running}");
    assert!(!running.contains("from the ended child"), "{running}");
}

#[test]
fn the_history_reads_no_events_file() {
    let root = root_with_events(&[
        history_started(ago(20), "demo", 1, "work"),
        history_ended(ago(10), "demo", 1, 7, "complete"),
    ]);
    plant_events_file(&root);
    let page = root_page_of_root(&root);
    let rows = pill_texts(&page, "History");
    assert!(!page.contains(BOGUS_EVENT), "{page}");
    assert_eq!(rows.len(), 1, "{page}");
    assert!(rows[0].contains("demo #7 work"), "{rows:?}");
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
fn a_running_card_offers_an_abort_form_naming_the_child_and_carrying_a_token() {
    let root = scratch("abort-button-running");
    let _lock = katabatic::lock::acquire(&root).unwrap();
    let dashboard = dashboard_with_a_running_child(&root, true);
    let page = body_of(&dashboard.get("/")).to_string();
    let running = section_html(&page, "Running");
    assert!(
        running.contains("<form method=\"post\" action=\"/abort\">"),
        "{running}"
    );
    assert!(
        running.contains(&format!(
            "<input type=\"hidden\" name=\"child\" value=\"{}\">",
            child_id_of(7)
        )),
        "{running}"
    );
    let token = running
        .split_once("<input type=\"hidden\" name=\"token\" value=\"")
        .unwrap_or_else(|| panic!("no token field in {running}"))
        .1
        .split_once('"')
        .unwrap()
        .0;
    assert_eq!(token.len(), 64, "{token}");
    assert!(token.bytes().all(|b| b.is_ascii_hexdigit()), "{token}");
    assert!(
        running.contains(
            "stops mid-work, cleans up its Boxes and hands the issue back for another run. \
             This can't be taken back."
        ),
        "{running}"
    );
    // carryOpen keeps an open confirmation open across refreshes by this label, as the card's
    // text it would otherwise fall back on changes with the elapsed time.
    let dialog_id = format!("abort-{}", child_id_of(7));
    assert!(
        running.contains(&format!(
            "<dialog id=\"{dialog_id}\" aria-label=\"Abort {}\">",
            child_id_of(7)
        )),
        "{running}"
    );
    // The glyph ends the run line, straight after the timer. It names no command: the Ledger's
    // script opens the dialog from `data-abort`.
    let button = format!(
        "<button type=\"button\" class=\"glyph\" aria-label=\"Abort\" data-abort=\"{dialog_id}\"><svg "
    );
    let (before, after) = running
        .split_once(&button)
        .unwrap_or_else(|| panic!("no Abort button in {running}"));
    let timer = before
        .rsplit_once("<span class=\"since\"")
        .unwrap_or_else(|| panic!("no timer before the button in {running}"))
        .1;
    assert_eq!(timer.matches("</span>").count(), 1, "{running}");
    let (drawing, after) = after
        .split_once("</svg></button>")
        .unwrap_or_else(|| panic!("the glyph holds no drawing in {running}"));
    assert!(drawing.contains("aria-hidden=\"true\""), "{running}");
    assert!(!drawing.contains("<title"), "{running}");
    assert!(after.starts_with("</span>"), "{running}");
    assert!(
        running.contains("<button type=\"button\" data-close>Cancel</button>"),
        "{running}"
    );
    assert!(!running.contains("commandfor"), "{running}");
    assert!(!running.contains("command="), "{running}");
    assert!(!running.contains("title="), "{running}");
    assert!(!running.contains("<details"), "{running}");
    assert!(running.contains("Abort this Child"), "{running}");
    assert!(!running.contains("disabled"), "{running}");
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

#[test]
fn with_katabatic_not_running_the_abort_button_is_disabled_and_says_why() {
    let root = scratch("abort-button-stopped");
    let dashboard = dashboard_with_a_running_child(&root, true);
    let page = body_of(&dashboard.get("/")).to_string();
    let running = section_html(&page, "Running");
    assert!(
        running.contains(&format!(
            "<button type=\"button\" class=\"glyph\" aria-label=\"Abort\" data-abort=\"abort-{}\" disabled><svg ",
            child_id_of(7)
        )),
        "{running}"
    );
    // The one-line run line has no room for the reason, so it shows under the card.
    assert!(
        running.contains(&format!(
            "</a></div><p class=\"note\">Katabatic is not running with the State root {}</p><dialog",
            root.display()
        )),
        "{running}"
    );
    assert!(
        running.contains("<button type=\"submit\" disabled>Abort this Child</button>"),
        "{running}"
    );
}

/// The token a browser would send back: the one in the Running card's form.
fn page_token(dashboard: &Dashboard) -> String {
    let page = body_of(&dashboard.get("/")).to_string();
    page.split_once("name=\"token\" value=\"")
        .unwrap_or_else(|| panic!("no token field in {page}"))
        .1
        .split_once('"')
        .unwrap()
        .0
        .to_string()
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

/// The Running section of the Ledger at `/?request=<id>&abort=<Child 7>`, with `events` seeded
/// after the Child's start.
fn running_after_an_abort_was_asked(label: &str, events: &[(&str, Event)]) -> String {
    let root = scratch(label);
    let _lock = katabatic::lock::acquire(&root).unwrap();
    let dashboard = dashboard_with_a_running_child(&root, true);
    seed_events(&root, events);
    let response = dashboard.get(&format!(
        "/?request={ASKED_REQUEST}&abort={}",
        child_id_of(7)
    ));
    assert!(response.starts_with("HTTP/1.1 200"), "{response}");
    section_html(body_of(&response), "Running").to_string()
}

const ASKED_REQUEST: &str = "01945f2c-0000-7000-8000-0000000000aa";

#[test]
fn a_running_card_shows_an_abort_request_with_no_answer_as_waiting() {
    let running = running_after_an_abort_was_asked("abort-state-waiting", &[]);
    assert!(
        running.contains("Abort asked: waiting for Katabatic"),
        "{running}"
    );
}

#[test]
fn a_running_card_shows_an_accepted_abort_request_as_aborting_since_its_time() {
    let accepted = Event::RequestAccepted {
        request: ASKED_REQUEST.into(),
        kind: katabatic::requests::Kind::Abort.into(),
        target: child_id_of(7),
        origin: katabatic::requests::Origin::Dashboard.into(),
    };
    let running = running_after_an_abort_was_asked(
        "abort-state-accepted",
        &[("2026-01-02T03:06:07Z", accepted)],
    );
    assert!(running.contains("Aborting since 03:06"), "{running}");
    assert!(!running.contains("waiting for Katabatic"), "{running}");
}

fn refused_abort(reason: katabatic::requests::Refusal) -> Event {
    Event::RequestRefused {
        request: ASKED_REQUEST.into(),
        kind: Some(katabatic::requests::Kind::Abort.into()),
        target: Some(child_id_of(7)),
        origin: Some(katabatic::requests::Origin::Dashboard.into()),
        reason: reason.into(),
    }
}

#[test]
fn a_running_card_shows_a_refused_abort_request_with_the_reason_in_words() {
    let running = running_after_an_abort_was_asked(
        "abort-state-refused",
        &[(
            "2026-01-02T03:06:07Z",
            refused_abort(katabatic::requests::Refusal::Stale),
        )],
    );
    assert!(
        running.contains("Abort refused: Request is too old"),
        "{running}"
    );
    assert!(!running.contains("waiting for Katabatic"), "{running}");
}

#[test]
fn an_answer_to_a_request_that_is_not_an_abort_of_that_child_shows_nothing_on_its_card() {
    let check_now = Event::RequestAccepted {
        request: ASKED_REQUEST.into(),
        kind: katabatic::requests::Kind::CheckNow.into(),
        target: "demo".into(),
        origin: katabatic::requests::Origin::Dashboard.into(),
    };
    let other_child = Event::RequestAccepted {
        request: ASKED_REQUEST.into(),
        kind: katabatic::requests::Kind::Abort.into(),
        target: child_id_of(8),
        origin: katabatic::requests::Origin::Dashboard.into(),
    };
    for (label, event) in [("check-now", check_now), ("other-child", other_child)] {
        let running = running_after_an_abort_was_asked(
            &format!("abort-state-mismatch-{label}"),
            &[("2026-01-02T03:06:07Z", event)],
        );
        assert!(!running.contains("Aborting since"), "{label}: {running}");
        assert!(!running.contains("Abort asked"), "{label}: {running}");
        assert!(!running.contains("Abort refused"), "{label}: {running}");
    }
}

#[test]
fn an_answer_for_a_child_with_no_running_card_tops_the_running_section() {
    let root = scratch("abort-state-no-card");
    let _lock = katabatic::lock::acquire(&root).unwrap();
    let dashboard = dashboard_with_a_running_child(&root, true);
    seed_events(
        &root,
        &[(
            "2026-01-02T03:06:07Z",
            Event::RequestRefused {
                request: ASKED_REQUEST.into(),
                kind: Some(katabatic::requests::Kind::Abort.into()),
                target: Some(child_id_of(8)),
                origin: Some(katabatic::requests::Origin::Dashboard.into()),
                reason: katabatic::requests::Refusal::NoSuchChild.into(),
            },
        )],
    );
    let response = dashboard.get(&format!(
        "/?request={ASKED_REQUEST}&abort={}",
        child_id_of(8)
    ));
    let running = section_html(body_of(&response), "Running");
    assert!(
        running.starts_with("<p class=\"note\">Abort refused: no running Child</p>"),
        "{running}"
    );
    let card = running.split("<li").nth(1).unwrap();
    assert!(!card.contains("Abort refused"), "{card}");
}

#[test]
fn a_paused_project_says_paused_until_its_end_on_the_ledger_and_its_card() {
    let ends = "2026-01-02T03:04:05Z";
    let until = timed(ends, "2026-01-02 03:04:05 UTC", "Fri 2 Jan 03:04");
    let paused = |name: &str| ProjectStatus {
        pause: Some(PauseStatus {
            made: Some("2026-01-01T00:00:00Z".to_string()),
            origin: Some(katabatic::requests::Origin::Cli {
                user: "operator".to_string(),
            }),
            ends: ends.to_string(),
        }),
        ..project_status(name)
    };
    let projects = vec![
        paused("napping"),
        paused_project("partial"),
        ProjectStatus {
            enabled: false,
            ..paused_project("off")
        },
        ProjectStatus {
            asleep: true,
            ..paused_project("sleepy")
        },
        ProjectStatus {
            held: vec![HeldCause::Box],
            ..paused_project("stuck")
        },
        ProjectStatus {
            backing_off: Some(BackingOffStatus {
                failures: 2,
                next_trial: None,
            }),
            ..paused_project("backoff")
        },
        project_status("unset"),
    ];
    let ledger = root_page_of_projects(projects.clone());
    assert_eq!(
        pill_texts(&ledger, "Projects"),
        [
            "napping Paused until Fri 2 Jan 03:04",
            "partial Paused until Fri 2 Jan 03:04",
            "off disabled",
            "sleepy asleep",
            "stuck Paused until Fri 2 Jan 03:04",
            "backoff Paused until Fri 2 Jan 03:04",
            "unset idle"
        ]
    );
    let page = cards_page_of(projects);
    assert_eq!(
        facts_of(&page, "napping"),
        [format!("Paused until {until}")]
    );
    assert_eq!(
        facts_of(&page, "stuck"),
        [
            "Held until its Box is built.".to_string(),
            format!("Paused until {until}")
        ]
    );
}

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

/// A Project's `<li>` in the Ledger's Projects section.
fn place_on_ledger(ledger: &str, name: &str) -> String {
    section_html(ledger, "Projects")
        .split("<li>")
        .skip(1)
        .find(|item| item.contains(&format!(">{name}</a>")))
        .unwrap_or_else(|| panic!("no place for {name}: {ledger}"))
        .split("</li>")
        .next()
        .unwrap()
        .to_string()
}

/// A Project's card on the Projects page.
fn card_on_projects(projects: &str, name: &str) -> String {
    projects
        .split(CARD)
        .skip(1)
        .find(|card| {
            card.split_once("<h2>")
                .is_some_and(|(_, rest)| rest.starts_with(&format!("{name} ")))
        })
        .unwrap_or_else(|| panic!("no card for {name}: {projects}"))
        .split("</article>")
        .next()
        .unwrap()
        .to_string()
}

/// The forms a Project's place on the Ledger and its card on the Projects page hold, as the
/// actions they post to, in page order.
fn project_form_actions(dashboard: &Dashboard, name: &str) -> (Vec<String>, Vec<String>) {
    let forms = |html: &str| -> Vec<String> {
        html.split("<form method=\"post\" action=\"")
            .skip(1)
            .map(|form| form.split('"').next().unwrap().to_string())
            .collect()
    };
    let place = place_on_ledger(body_of(&dashboard.get("/")), name);
    let card = card_on_projects(body_of(&dashboard.get("/projects")), name);
    (forms(&place), forms(&card))
}

/// A Project's place on the Ledger and its card on the Projects page at the query
/// `?request=<id>&<action>=<project>`, with `events` seeded.
fn project_after_a_request(
    label: &str,
    action: &str,
    project: &str,
    events: &[(&str, Event)],
) -> (String, String) {
    let root = scratch(label);
    // An empty Events database is only made by a first event, so there is always one.
    seed_events(
        &root,
        &[(
            "2026-01-02T03:04:05Z",
            child_started("idle-one", 0, 7, "work"),
        )],
    );
    let dashboard = dashboard_with_projects_at(&root, label, project_actions_projects(), true);
    seed_events(&root, events);
    let query = format!("?request={ASKED_REQUEST}&{action}={project}");
    let ledger = dashboard.get(&format!("/{query}"));
    let projects = dashboard.get(&format!("/projects{query}"));
    assert!(ledger.starts_with("HTTP/1.1 200"), "{ledger}");
    assert!(projects.starts_with("HTTP/1.1 200"), "{projects}");
    (
        place_on_ledger(body_of(&ledger), project),
        card_on_projects(body_of(&projects), project),
    )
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
fn a_projects_place_shows_a_check_now_request_as_waiting_then_accepted_or_refused() {
    use katabatic::requests::Kind;
    let waiting = project_after_a_request("check-now-waiting", "check-now", "failing", &[]);
    assert!(
        waiting.0.contains("Check asked: waiting for Katabatic"),
        "{}",
        waiting.0
    );
    let accepted = project_after_a_request(
        "check-now-accepted",
        "check-now",
        "failing",
        &[(
            "2026-01-02T03:06:07Z",
            answered_project_request(true, Kind::CheckNow, "failing"),
        )],
    );
    assert!(
        accepted.0.contains("Check accepted at 03:06"),
        "{}",
        accepted.0
    );
    assert!(
        !accepted.0.contains("waiting for Katabatic"),
        "{}",
        accepted.0
    );
    let refused = project_after_a_request(
        "check-now-refused",
        "check-now",
        "failing",
        &[(
            "2026-01-02T03:06:07Z",
            answered_project_request(false, Kind::CheckNow, "failing"),
        )],
    );
    assert!(
        refused.0.contains("Check refused: Project is Paused"),
        "{}",
        refused.0
    );
    assert!(
        !refused.0.contains("waiting for Katabatic"),
        "{}",
        refused.0
    );
}

#[test]
fn a_projects_card_shows_a_try_again_request_as_waiting_then_accepted_or_refused() {
    use katabatic::requests::Kind;
    let waiting = project_after_a_request("try-again-waiting", "try-again", "failing", &[]);
    assert!(
        waiting.1.contains("Try again asked: waiting for Katabatic"),
        "{}",
        waiting.1
    );
    let accepted = project_after_a_request(
        "try-again-accepted",
        "try-again",
        "failing",
        &[(
            "2026-01-02T03:06:07Z",
            answered_project_request(true, Kind::TryAgain, "failing"),
        )],
    );
    assert!(
        accepted.1.contains("Try again accepted at 03:06"),
        "{}",
        accepted.1
    );
    assert!(
        !accepted.1.contains("waiting for Katabatic"),
        "{}",
        accepted.1
    );
    let refused = project_after_a_request(
        "try-again-refused",
        "try-again",
        "failing",
        &[(
            "2026-01-02T03:06:07Z",
            answered_project_request(false, Kind::TryAgain, "failing"),
        )],
    );
    assert!(
        refused.1.contains("Try again refused: Project is Paused"),
        "{}",
        refused.1
    );
    // The same card answers a check-now the same way.
    let check = project_after_a_request(
        "check-now-card",
        "check-now",
        "failing",
        &[(
            "2026-01-02T03:06:07Z",
            answered_project_request(true, Kind::CheckNow, "failing"),
        )],
    );
    assert!(check.1.contains("Check accepted at 03:06"), "{}", check.1);
}

#[test]
fn a_project_request_shows_only_on_the_named_project_and_only_for_its_own_kind() {
    use katabatic::requests::Kind;
    let (place, card) =
        project_after_a_request("project-request-named", "check-now", "failing", &[]);
    assert!(place.contains("waiting for Katabatic") && card.contains("waiting for Katabatic"));
    // Another Project, whose name the query does not carry, shows nothing.
    let root = scratch("project-request-other");
    seed_events(
        &root,
        &[(
            "2026-01-02T03:04:05Z",
            child_started("idle-one", 0, 7, "work"),
        )],
    );
    let dashboard = dashboard_with_projects_at(
        &root,
        "project-request-other",
        project_actions_projects(),
        true,
    );
    let query = format!("?request={ASKED_REQUEST}&check-now=failing");
    let ledger = dashboard.get(&format!("/{query}"));
    let projects = dashboard.get(&format!("/projects{query}"));
    for name in ["idle-one", "napping"] {
        let place = place_on_ledger(body_of(&ledger), name);
        let card = card_on_projects(body_of(&projects), name);
        assert!(!place.contains("Check asked"), "{name}: {place}");
        assert!(!card.contains("Check asked"), "{name}: {card}");
    }
    // An answer to another kind of Request, or of another Project, shows nothing.
    for answer in [
        answered_project_request(true, Kind::TryAgain, "failing"),
        answered_project_request(true, Kind::CheckNow, "idle-one"),
    ] {
        let (place, card) = project_after_a_request(
            "project-request-mismatch",
            "check-now",
            "failing",
            &[("2026-01-02T03:06:07Z", answer)],
        );
        for html in [place, card] {
            for words in ["Check asked", "Check accepted", "Check refused"] {
                assert!(!html.contains(words), "{html}");
            }
            assert!(!html.contains("waiting for Katabatic"), "{html}");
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

#[test]
fn only_the_projects_pages_forms_name_the_page_they_post_from() {
    let dashboard = dashboard_with_projects(
        "project-forms-name-their-page",
        project_actions_projects(),
        true,
    );
    let forms = |html: &str| html.matches("<form method=\"post\"").count();
    let field = "<input type=\"hidden\" name=\"page\" value=\"projects\">";
    let ledger = body_of(&dashboard.get("/")).to_string();
    let projects = body_of(&dashboard.get("/projects")).to_string();
    assert!(!ledger.contains("name=\"page\""), "{ledger}");
    assert_eq!(
        projects.matches(field).count(),
        forms(&projects),
        "{projects}"
    );
    assert!(forms(&projects) > 0);
}

#[test]
fn a_project_offers_the_actions_its_state_allows_on_the_ledger_and_its_card() {
    let root_lock = scratch("project-actions-lock");
    let _lock = katabatic::lock::acquire(&root_lock).unwrap();
    let dashboard = dashboard_with_projects("project-actions", project_actions_projects(), true);
    for (name, expected) in [
        ("idle-one", vec!["/check-now", "/pause"]),
        ("failing", vec!["/check-now", "/try-again", "/pause"]),
        ("napping", vec!["/check-now", "/resume"]),
    ] {
        let (place, card) = project_form_actions(&dashboard, name);
        assert_eq!(place, expected, "{name} on the Ledger");
        assert_eq!(card, expected, "{name} on its card");
    }
    let page = body_of(&dashboard.get("/projects")).to_string();
    assert!(
        page.contains("<input type=\"hidden\" name=\"project\" value=\"failing\">"),
        "{page}"
    );
    assert!(!page.contains("name=\"length\""), "{page}");
    assert!(page.contains("name=\"token\" value=\""), "{page}");
}

#[test]
fn each_project_action_is_a_glyph_button_named_by_its_wording() {
    let root_lock = scratch("project-actions-glyphs-lock");
    let _lock = katabatic::lock::acquire(&root_lock).unwrap();
    let dashboard =
        dashboard_with_projects("project-actions-glyphs", project_actions_projects(), true);
    for path in ["/", "/projects"] {
        let page = body_of(&dashboard.get(path)).to_string();
        for (action, wording) in [
            ("check-now", "Check for work now"),
            ("try-again", "Try again now"),
            ("pause", "Pause"),
            ("resume", "Resume"),
        ] {
            let form = format!("<form method=\"post\" action=\"/{action}\">");
            let buttons: Vec<&str> = page
                .split(&form)
                .skip(1)
                .map(|rest| {
                    let button = rest.split_once("<button").expect("a button").1;
                    button.split("</button>").next().unwrap()
                })
                .collect();
            assert!(!buttons.is_empty(), "{path} has no {action}: {page}");
            for button in buttons {
                let (attributes, inside) = button.split_once('>').unwrap();
                assert!(
                    attributes.contains(&format!("aria-label=\"{wording}\"")),
                    "{path} {action}: {button}"
                );
                assert!(!attributes.contains("title="), "{path} {action}: {button}");
                assert!(inside.starts_with("<svg"), "{path} {action}: {button}");
                assert!(inside.ends_with("</svg>"), "{path} {action}: {button}");
                assert!(inside.contains("currentColor"), "{path} {action}: {button}");
                assert!(!inside.contains("<title"), "{path} {action}: {button}");
                // Outside the SVG's tags there is no text for a reader to see.
                let mut text = String::new();
                let mut in_tag = false;
                for c in inside.chars() {
                    match c {
                        '<' => in_tag = true,
                        '>' => in_tag = false,
                        c if !in_tag => text.push(c),
                        _ => {}
                    }
                }
                assert_eq!(text.trim(), "", "{path} {action}: {button}");
            }
        }
    }
}

#[test]
fn a_disabled_project_is_offered_neither_pause_nor_resume() {
    let root_lock = scratch("project-actions-disabled-lock");
    let _lock = katabatic::lock::acquire(&root_lock).unwrap();
    let dashboard = dashboard_with_projects(
        "project-actions-disabled",
        vec![
            ProjectStatus {
                enabled: false,
                ..project_status("off")
            },
            ProjectStatus {
                enabled: false,
                ..paused_project("off-paused")
            },
        ],
        true,
    );
    for name in ["off", "off-paused"] {
        let (place, card) = project_form_actions(&dashboard, name);
        assert_eq!(place, ["/check-now"], "{name} on the Ledger");
        assert_eq!(card, ["/check-now"], "{name} on its card");
        let page = body_of(&dashboard.get("/projects")).to_string();
        let card = card_on_projects(&page, name);
        for wording in ["Pause", "Resume"] {
            assert!(
                !card.contains(&format!("aria-label=\"{wording}\"")),
                "{card}"
            );
        }
    }
}

#[test]
fn with_katabatic_not_running_check_and_try_again_are_disabled_but_pause_and_resume_are_not() {
    let dashboard =
        dashboard_with_projects("project-actions-stopped", project_actions_projects(), true);
    for path in ["/", "/projects"] {
        let page = body_of(&dashboard.get(path)).to_string();
        for (action, label, disabled) in [
            ("check-now", "Check for work now", true),
            ("try-again", "Try again now", true),
            ("pause", "Pause", false),
            ("resume", "Resume", false),
        ] {
            let form = format!("<form method=\"post\" action=\"/{action}\">");
            let button = if disabled {
                format!("aria-label=\"{label}\" disabled><svg ")
            } else {
                format!("aria-label=\"{label}\"><svg ")
            };
            let forms: Vec<&str> = page
                .split(&form)
                .skip(1)
                .map(|rest| rest.split("</form>").next().unwrap())
                .collect();
            assert!(!forms.is_empty(), "{path} has no {action}: {page}");
            for form in forms {
                assert!(form.contains(&button), "{path} {action}: {form}");
                assert_eq!(
                    form.contains("Katabatic is not running"),
                    disabled,
                    "{path} {action}: {form}"
                );
            }
        }
    }
}

#[test]
fn with_actions_off_no_project_has_an_action_on_either_page() {
    let root_lock = scratch("project-actions-off-lock");
    let _lock = katabatic::lock::acquire(&root_lock).unwrap();
    let dashboard =
        dashboard_with_projects("project-actions-off", project_actions_projects(), false);
    for path in ["/", "/projects"] {
        let page = body_of(&dashboard.get(path)).to_string();
        for action in [
            "<form",
            "<button type=\"submit\"",
            "name=\"token\"",
            "/check-now",
            "/try-again",
            "/pause",
            "/resume",
        ] {
            assert!(!page.contains(action), "{path} has {action}: {page}");
        }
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
fn a_projects_history_reads_its_own_requests_and_pauses_as_sentences() {
    use katabatic::requests::{Kind, Origin, Refusal};
    let request =
        |kind, target: &str, accepted| match answered_project_request(accepted, kind, target) {
            Event::RequestRefused {
                request,
                kind,
                target,
                origin,
                ..
            } => Event::RequestRefused {
                request,
                kind,
                target,
                origin,
                reason: Refusal::NotBackingOff.into(),
            },
            accepted => accepted,
        };
    let root = root_with_events(&[
        history_started(ago(900), "demo", 1, "work"),
        history_ended(ago(800), "demo", 1, 11, "complete"),
        (ago(700), request(Kind::CheckNow, "demo", true)),
        (ago(600), request(Kind::TryAgain, "demo", false)),
        (
            ago(500),
            Event::Paused {
                project: "demo".into(),
                made: None,
                origin: Some(Origin::Dashboard.into()),
                ends: "2026-01-02T05:00:00Z".into(),
            },
        ),
        (
            ago(400),
            Event::Resumed {
                project: "demo".into(),
            },
        ),
        (
            ago(300),
            Event::PauseExpired {
                project: "demo".into(),
                ends: "2026-01-02T05:00:00Z".into(),
            },
        ),
        (ago(200), request(Kind::CheckNow, "other", true)),
    ]);
    let page = root_page_of_root_at(&root, "/?project=demo");
    let rows = pill_texts(&page, "History");
    let expected = [
        "Project's pause ended at 2026-01-02T05:00:00Z",
        "Project resumed before its pause ended",
        "Project paused until 2026-01-02T05:00:00Z, made on the Dashboard",
        "Request to try demo again refused, made on the Dashboard: Project is not Backing off",
        "Request to check demo now accepted, made on the Dashboard",
        "demo #11 work",
    ];
    assert_eq!(rows.len(), expected.len(), "{rows:#?}");
    for (row, sentence) in rows.iter().zip(expected) {
        assert!(row.contains(sentence), "{sentence}: {row}");
    }
    let general = pill_texts(&root_page_of_root(&root), "History");
    assert_eq!(general.len(), 1, "{general:#?}");
}

#[test]
fn a_projects_events_sit_among_its_children_by_finish_time_not_start() {
    let root = root_with_events(&[
        history_started(ago(900), "demo", 1, "work"),
        // The pause came while Child 1 ran, so by start it is newer; by finish it is older.
        (
            ago(600),
            Event::Resumed {
                project: "demo".into(),
            },
        ),
        history_ended(ago(300), "demo", 1, 11, "complete"),
        history_started(ago(250), "demo", 2, "work"),
        history_ended(ago(100), "demo", 2, 12, "complete"),
    ]);
    let page = root_page_of_root_at(&root, "/?project=demo");
    let rows = pill_texts(&page, "History");
    let expected = ["demo #12 work", "demo #11 work", "Project resumed"];
    assert_eq!(rows.len(), expected.len(), "{rows:#?}");
    for (row, sentence) in rows.iter().zip(expected) {
        assert!(row.contains(sentence), "{sentence}: {row}");
    }
}

#[test]
fn a_projects_older_page_shows_only_the_events_within_its_finish_span() {
    let resumed = |at| {
        (
            at,
            Event::Resumed {
                project: "demo".into(),
            },
        )
    };
    let root = root_with_events(&[
        history_started(ago(2000), "demo", 1, "work"),
        history_started(ago(1900), "demo", 2, "work"),
        history_ended(ago(1500), "demo", 2, 12, "complete"),
        history_ended(ago(1000), "demo", 1, 11, "complete"),
        history_started(ago(800), "demo", 3, "work"),
        // The pause came while Child 3 ran, so it finished before Child 3 did: it belongs on
        // the page below Child 3, though it is after Child 3's start.
        resumed(ago(750)),
        history_ended(ago(700), "demo", 3, 13, "complete"),
    ]);
    let first = root_page_of_root_at(&root, "/?project=demo&size=1");
    let rows = pill_texts(&first, "History");
    assert_eq!(rows.len(), 1, "{rows:#?}");
    assert!(rows[0].contains("demo #13 work"), "{rows:#?}");
    let second = root_page_of_root_at(&root, &older_href(&first).unwrap());
    let rows = pill_texts(&second, "History");
    let expected = ["Project resumed", "demo #11 work"];
    assert_eq!(rows.len(), expected.len(), "{rows:#?}");
    for (row, sentence) in rows.iter().zip(expected) {
        assert!(row.contains(sentence), "{sentence}: {row}");
    }
}

#[test]
fn a_projects_history_has_no_day_heading_for_an_event_it_cannot_read() {
    let root = root_with_events(&[
        history_started(ago(900), "demo", 1, "work"),
        history_ended(ago(800), "demo", 1, 11, "complete"),
    ]);
    // A Project's pause, but of a marker this Dashboard was not built for, on a day of its own.
    seed_event_lines(
        &root,
        &[(
            "a".into(),
            "{\"schema\":99,\"at\":\"2020-03-04T05:06:07Z\",\"event\":\"paused\",\
             \"project\":\"demo\"}\n"
                .into(),
        )],
    );
    let page = root_page_of_root_at(&root, "/?project=demo");
    let history = section_html(&page, "History");
    assert_eq!(history.matches("<h3>").count(), 1, "{history}");
}

/// The Running section's markup with the one Child (number 1) open.
fn open_running_card(tracker: Option<&str>) -> String {
    running_card(tracker, &format!("/?open={}", child_id_of(1)))
}

/// The page's markup from the Running section on, for the one Child (number 1) at `query`.
fn running_card(tracker: Option<&str>, query: &str) -> String {
    let status = Status {
        children: vec![unstarted(child_status(1, "demo", 0, "work", Some("10")))],
        projects: tracker
            .map(|scope| ProjectStatus {
                tracker: Some(TrackerStatus {
                    name: "github".to_string(),
                    scope: scope.to_string(),
                }),
                ..project_status("demo")
            })
            .into_iter()
            .collect(),
        ..status_with(1, vec![busy_slot(0, "demo", 1)])
    };
    let started = ("2026-01-02T03:04:05Z", child_started("demo", 0, 1, "work"));
    let page = seeded_page_of_status(&status, &[started], query);
    let from = page
        .find(&section_open("Running"))
        .unwrap_or_else(|| panic!("{page}"));
    page[from..].to_string()
}

#[test]
fn an_open_running_card_links_its_line_to_close_and_keeps_close_in_the_logs() {
    let card = open_running_card(None);
    let line = card.find("<span class=\"run-line\">").unwrap();
    assert!(
        card[..line].ends_with("<a href=\"/\" aria-label=\"Close Child log\">"),
        "{card}"
    );
    assert!(!card.contains("card-open"), "{card}");
    assert!(
        card.contains("<a href=\"/\" class=\"close\">Close</a>"),
        "{card}"
    );
}

#[test]
fn a_shut_running_card_links_its_line_named_open_child_log() {
    let card = running_card(None, "/");
    let line = card.find("<span class=\"run-line\">").unwrap();
    let link = format!(
        "<a href=\"/?open={}\" aria-label=\"Open Child log\">",
        child_id_of(1)
    );
    assert!(card[..line].ends_with(&link), "{card}");
    assert!(!card.contains("card-open"), "{card}");
}

#[test]
fn an_open_running_card_with_a_linked_issue_has_a_close_overlay_and_keeps_close() {
    let card = open_running_card(Some("owner/repo"));
    assert!(card.contains(">#10<span"), "{card}");
    assert!(
        card.contains("<a class=\"card-open\" href=\"/\" aria-label=\"Close Child log\"></a>"),
        "{card}"
    );
    assert!(!card.contains("Open Child log"), "{card}");
    assert!(card.contains("class=\"close\">Close</a>"), "{card}");
}

/// A scrollable log view has to take keyboard focus (Firefox and Safari do not focus overflow
/// containers on their own) and needs a name for the screen reader that lands on it.
#[test]
fn the_raw_log_view_is_focusable_and_named() {
    let section = open_log_section_with("raw-focus", "just text\n", "&tab=1");
    let pre = section
        .split("<pre ")
        .nth(1)
        .unwrap_or_else(|| panic!("{section}"));
    let tag = pre.split('>').next().unwrap();
    assert!(tag.contains("tabindex=\"0\""), "{section}");
    assert!(tag.contains("aria-label=\"Raw log\""), "{section}");
}

#[test]
fn the_readable_log_view_is_focusable_and_named() {
    let section = open_pass_log_section(
        "readable-focus",
        &[serde_json::json!({"type":"result","subtype":"success"})],
    );
    let ol = section
        .split("<ol ")
        .nth(1)
        .unwrap_or_else(|| panic!("{section}"));
    let tag = ol.split('>').next().unwrap();
    assert!(tag.contains("tabindex=\"0\""), "{section}");
    assert!(tag.contains("aria-label=\"Readable log\""), "{section}");
}

#[test]
fn every_bar_of_the_last_24_hours_chart_can_take_keyboard_focus() {
    let current = current_half_hour();
    let start = current - 4 * HALF_HOUR;
    let page = usage_page(
        &[
            usage_started(start, "demo", 1),
            usage_ended(start + HALF_HOUR, "demo", 1),
        ],
        2,
    );
    // The hatched no-data bars before the oldest event focus too: a keyboard user reads them as
    // "no data" rather than skipping a gap.
    for at in [start - HALF_HOUR, start, current - HALF_HOUR] {
        let item = bar_item(&page, at);
        assert!(item.starts_with("<li tabindex=\"0\""), "{item}");
    }
    let bars = section_html(&page, "Last 24 hours").matches("<li").count();
    let focusable = section_html(&page, "Last 24 hours")
        .matches("<li tabindex=\"0\"")
        .count();
    assert_eq!((bars, focusable), (48, 48));
}

#[test]
fn every_bar_of_the_last_24_hours_chart_names_its_bucket_start() {
    let current = current_half_hour();
    let start = current - 4 * HALF_HOUR;
    let page = usage_page(
        &[
            usage_started(start, "demo", 1),
            usage_ended(start + HALF_HOUR, "demo", 1),
        ],
        2,
    );
    // The script finds a bar again after a swap by this, not by its place: the window moves on by a
    // half hour, so the same place is a different bucket. No-data bars carry it too.
    for at in [start - HALF_HOUR, start, current - HALF_HOUR] {
        let item = bar_item(&page, at);
        assert!(item.contains(&format!("data-start=\"{at}\"")), "{item}");
    }
    let section = section_html(&page, "Last 24 hours");
    assert_eq!(
        section.matches("<li").count(),
        section.matches("data-start=\"").count()
    );
}

#[test]
fn every_hours_figures_sit_inside_its_own_bar_for_screen_readers() {
    let current = current_half_hour();
    let start = current - 4 * HALF_HOUR;
    let page = usage_page(
        &[
            usage_started(start, "demo", 1),
            usage_ended(start + HALF_HOUR, "demo", 1),
        ],
        2,
    );
    // No second list: the bars themselves are what a screen reader reads.
    let section = section_html(&page, "Last 24 hours");
    assert_eq!(section.matches("<ol").count(), 1, "{section}");
    for (at, figures) in [
        (start - HALF_HOUR, "no data"),
        (start, "1.0 busy Slots (demo 1.0)"),
        (current - HALF_HOUR, "0.0 busy Slots"),
    ] {
        assert_eq!(
            bar_text(&page, at),
            format!("{}: {figures}", half_hour_range(at))
        );
    }
}

#[test]
fn every_document_declares_its_language_and_keeps_its_content_in_one_main() {
    let (root, _, _, _) = root_with_logs();
    let dashboard = dashboard_with_actions_at(&root);
    let child = format!("/child/{}", child_id_of(1));
    for (path, status) in [
        ("/", "HTTP/1.1 200"),
        ("/projects", "HTTP/1.1 200"),
        (child.as_str(), "HTTP/1.1 200"),
    ] {
        let response = dashboard.get(path);
        assert!(response.starts_with(status), "{path}: {response}");
        let page = body_of(&response);
        assert!(page.contains("<html lang=\"en\""), "{path}: {page}");
        assert_eq!(page.matches("<main").count(), 1, "{path}: {page}");
        assert_eq!(page.matches("</main>").count(), 1, "{path}: {page}");
        let main = page.split_once("<main").unwrap().1;
        let main = main.split_once("</main>").unwrap().0;
        assert!(!main.contains("<header"), "{path}: {page}");
        assert_eq!(page.matches("<h1").count(), 1, "{path}: {page}");
        assert!(
            main.trim_start_matches(">").trim_start().starts_with("<h1"),
            "{path}: {page}"
        );
    }
}

/// The header's live-updates paragraph of `page`, as rendered.
fn live_paragraph(page: &str) -> &str {
    let at = page.find("<p data-part=\"live\">").unwrap();
    &page[at..at + page[at..].find("</p>").unwrap() + "</p>".len()]
}

#[test]
fn the_header_offers_to_pause_live_updates_and_when_paused_to_resume() {
    let root = scratch("live-header");
    let unpaused = root_page_of_root_at(&root, "/?look=nord&project=x&tz=60");
    assert_eq!(
        live_paragraph(&unpaused),
        "<p data-part=\"live\">\
         <a href=\"/?look=nord&amp;project=x&amp;tz=60&amp;live=off\">Pause updates</a></p>"
    );
    let paused = root_page_of_root_at(&root, "/?look=nord&live=off&project=x&tz=60");
    assert_eq!(
        live_paragraph(&paused),
        "<p data-part=\"live\">Updates paused. \
         <a href=\"/?look=nord&amp;project=x&amp;tz=60\">Resume updates</a></p>"
    );
}

#[test]
fn only_live_off_pauses_live_updates() {
    let root = scratch("live-header-other");
    for query in ["?live=on", "?live=", "?live=offf", "?live=OFF"] {
        let page = root_page_of_root_at(&root, &format!("/{query}"));
        assert!(live_paragraph(&page).contains("Pause updates"), "{query}");
    }
}

#[test]
fn every_page_offers_the_live_updates_link_back_to_itself() {
    for (path, response) in other_pages_with("?tz=60&live=off") {
        let live = live_paragraph(&response);
        assert!(
            live.contains(&format!("<a href=\"{path}?tz=60\">Resume updates</a>")),
            "{path}: {live}"
        );
    }
    for (path, response) in other_pages_with("?tz=60") {
        let live = live_paragraph(&response);
        assert!(
            live.contains(&format!(
                "<a href=\"{path}?tz=60&amp;live=off\">Pause updates</a>"
            )),
            "{path}: {live}"
        );
    }
}

#[test]
fn a_childs_page_title_names_its_project_and_child() {
    let events = [("2026-01-02T03:00:00Z", child_started("<demo>", 1, 3, "k"))];
    let response = seeded_page(&events, &format!("/child/{}", child_id_of(3)));
    assert!(
        response.contains("<title>Child 3 of &lt;demo&gt;</title>"),
        "{response}"
    );
}

/// The `<section>` opening tags of `page`, each as its attribute text.
fn section_tags(page: &str) -> Vec<&str> {
    page.split("<section ")
        .skip(1)
        .map(|rest| rest.split('>').next().unwrap())
        .collect()
}

/// Every `href` of `page`, as rendered.
fn hrefs_of(page: &str) -> Vec<&str> {
    page.split("href=\"")
        .skip(1)
        .map(|tail| tail.split('"').next().unwrap())
        .collect()
}

#[test]
fn each_ledger_section_is_labelled_by_its_own_second_level_heading() {
    let page = root_page_of_status(&idle_status());
    for (title, part) in [
        ("Headline", "headline"),
        ("Slots", "slots"),
        ("Projects", "projects"),
        ("Last 24 hours", "last-24-hours"),
        ("Running", "running"),
        ("History", "history"),
    ] {
        assert_section_headed(&page, title, part);
    }
    let with_database = usage_page(&[], 1);
    for (title, part) in [("Last 24 hours", "last-24-hours"), ("History", "history")] {
        assert_section_headed(&with_database, title, part);
    }
}

fn assert_section_headed(page: &str, title: &str, part: &str) {
    let open = format!("<section aria-labelledby=\"{part}-heading\" data-part=\"{part}\">");
    let at = page
        .find(&open)
        .unwrap_or_else(|| panic!("no {title} section opening {open} in {page}"));
    let first_child = &page[at + open.len()..];
    let heading = format!("<h2 id=\"{part}-heading\"");
    assert!(
        first_child.starts_with(&heading) || first_child.starts_with(&format!("\n{heading}")),
        "{title} does not open with its heading: {first_child}"
    );
    let text = first_child.split_once('>').unwrap().1;
    assert!(
        text.split_once("</h2>").unwrap().0.ends_with(title),
        "{title}: {first_child}"
    );
    for tag in section_tags(page) {
        if tag.contains(&format!("data-part=\"{part}\"")) {
            assert!(!tag.contains("aria-label="), "{tag}");
        }
    }
}

#[test]
fn no_section_title_is_drawn_by_the_stylesheet() {
    let page = root_page_of_status(&idle_status());
    let style = &page[page.find("<style>").unwrap()..page.find("</style>").unwrap()];
    // The glyph buttons' tooltip is the one rule allowed to draw text from an attribute.
    let (before, rest) = style.split_once("button.glyph:hover::after").unwrap();
    let style = format!("{before}{}", rest.split_once('}').unwrap().1);
    assert!(!style.contains("content: attr("), "{style}");
    assert!(!style.contains("::before"), "{style}");
}

/// The levels of the headings in `html`, in order.
fn heading_levels(html: &str) -> Vec<char> {
    html.split("<h")
        .skip(1)
        .filter_map(|rest| rest.chars().next().filter(char::is_ascii_digit))
        .collect()
}

#[test]
fn history_day_headings_sit_one_level_below_their_sections_heading() {
    let root = root_with_events(&demo_children(3));
    let history_page = root_page_of_root(&root);
    let levels = heading_levels(section_with_heading(&history_page, "History"));
    assert!(levels.len() >= 2, "no day headings: {history_page}");
    assert_eq!(levels[0], '2', "{levels:?}");
    assert!(levels[1..].iter().all(|&l| l == '3'), "{levels:?}");
}

#[test]
fn each_documents_one_top_level_heading_names_it_and_hides_unless_the_page_shows_it() {
    let (root, _, _, _) = root_with_logs();
    let dashboard = dashboard_with_actions_at(&root);
    let child = format!("/child/{}", child_id_of(1));
    for (path, heading) in [
        ("/", "<h1 class=\"visually-hidden\">Katabatic</h1>"),
        ("/projects", "<h1 class=\"visually-hidden\">Projects</h1>"),
        (child.as_str(), "<h1>Child 1 of "),
    ] {
        let response = dashboard.get(path);
        let page = body_of(&response);
        let main = page.split_once("<main>").unwrap().1.trim_start();
        assert!(main.starts_with(heading), "{path}: {main}");
    }
}

#[test]
fn no_paragraph_carries_a_label_and_the_fixed_theme_icon_names_the_theme() {
    let mut pages: Vec<(String, String)> = Vec::new();
    for query in ["", "?look=nord"] {
        for (path, response) in other_pages_with(query) {
            pages.push((format!("{path}{query}"), body_of(&response).to_string()));
        }
        pages.push((format!("/{query}"), ledger_page_at(&format!("/{query}"))));
    }
    for (path, page) in &pages {
        for opening in page.split("<p").skip(1) {
            // `<p>` and `<p ...>`, not `<pre>` or `<path>`.
            if !opening.starts_with(' ') && !opening.starts_with('>') {
                continue;
            }
            let tag = &opening[..opening.find('>').unwrap()];
            assert!(!tag.contains("aria-label"), "{path}: <p{tag}>");
        }
    }
    let nord = pages
        .iter()
        .find(|(path, _)| path == "/?look=nord")
        .unwrap();
    assert!(
        theme_element(&nord.1).contains("aria-label=\"Theme: Dark only\" title=\"Dark only\""),
        "{}",
        nord.1
    );
}

#[test]
fn every_link_that_keeps_the_look_keeps_paused_live_updates() {
    for (path, response) in other_pages_with("?live=off&tz=60&look=nord") {
        let resume = format!("{path}?tz=60&amp;look=nord");
        for href in hrefs_of(&response) {
            if href.contains("look=nord") && href != resume {
                assert!(href.contains("live=off"), "{path}: {href}");
            }
        }
    }
}

#[test]
fn every_ledger_link_that_keeps_the_look_keeps_paused_live_updates() {
    const OPEN: u64 = 9000;
    const CLOSED: u64 = 9001;
    let dir = scratch("paused-ledger-links");
    let (child_log, pass_log) = (dir.join("child.log"), dir.join("pass.log"));
    fs::write(&child_log, "child text\n").unwrap();
    fs::write(&pass_log, JSON_LOG).unwrap();
    let mut events = demo_children(30);
    events.push((
        ago(60),
        with_child_log(
            child_started("demo", 0, OPEN, "work"),
            child_log.to_str().unwrap(),
        ),
    ));
    events.push((
        ago(50),
        box_started_event("demo", OPEN, pass_log.to_str().unwrap()),
    ));
    // A card is a stretched `card-open` link only for a linked issue, and the open Child's own card is no link.
    events.push((
        ago(40),
        with_child_log(
            child_started("demo", 1, CLOSED, "work"),
            child_log.to_str().unwrap(),
        ),
    ));
    let root = root_with_events(&events);
    let status = Status {
        children: vec![
            unstarted(child_status(OPEN, "demo", 0, "work", Some("42"))),
            unstarted(child_status(CLOSED, "demo", 1, "work", Some("43"))),
        ],
        projects: vec![tracked_project("demo", "github")],
        ..status_with(
            2,
            vec![busy_slot(0, "demo", OPEN), busy_slot(1, "demo", CLOSED)],
        )
    };
    status::write(&root, fixed_status_time(), &status).unwrap();
    let open = child_id_of(OPEN);
    let page = root_page_of_root_at(
        &root,
        &format!("/?live=off&tz=60&look=nord&size=20&open={open}&tab=1"),
    );

    // Each kind of link the Ledger renders, so the walk below cannot pass with one missing.
    for marker in [
        "<a class=\"card-open\" href=\"",
        "<a data-open href=\"",
        "<a data-older href=\"",
        "\" class=\"close\">",
        "\" class=\"view\">",
    ] {
        assert!(page.contains(marker), "{marker}: {page}");
    }
    let (text, _) = view_toggle(&page).unwrap_or_else(|| panic!("{page}"));
    assert_eq!(text, "as written", "{page}");

    let resume = format!("/?tz=60&amp;look=nord&amp;size=20&amp;open={open}&amp;tab=1");
    let mut walked = 0;
    for href in hrefs_of(&page) {
        if href.contains("look=nord") && href != resume {
            assert!(href.contains("live=off"), "{href}");
            walked += 1;
        }
    }
    assert!(walked > 20, "{walked} links walked: {page}");
}

#[test]
fn a_through_past_the_depth_cap_renders_to_the_cap_and_says_so() {
    let logs = scratch("through-capped");
    let root = root_with_events(&children_four_to_a_day(1005, &logs));
    let dashboard = Dashboard::start(&root, &["--listen", "127.0.0.1:0"]);
    let page =
        body_of(&dashboard.get(&format!("/?size=20&through={}", child_id_of(0)))).to_string();
    // Children 1004 down to 5 are the thousand newest.
    assert_eq!(
        history_numbers(&page),
        (1005..2005).rev().collect::<Vec<_>>()
    );
    let section = section_html(&page, "History");
    assert!(
        section.contains("<p data-capped>History shows at most 1000 Children at once.</p>"),
        "{section}"
    );
    assert_eq!(
        older_href(&page).unwrap(),
        format!("/?size=20&before={}", child_id_of(5))
    );
}

#[test]
fn a_through_that_reaches_the_oldest_child_ends_the_history_with_no_older_child() {
    let logs = scratch("through-end");
    let root = root_with_events(&children_four_to_a_day(30, &logs));
    let dashboard = Dashboard::start(&root, &["--listen", "127.0.0.1:0"]);
    let page =
        body_of(&dashboard.get(&format!("/?size=10&through={}", child_id_of(0)))).to_string();
    assert_eq!(history_numbers(&page).len(), 30);
    let section = section_html(&page, "History");
    assert!(
        section
            .trim_end()
            .ends_with("</ul>\n<p>No older Child.</p>"),
        "{section}"
    );
    assert_eq!(older_href(&page), None);
    assert!(!section.contains("data-capped"), "{section}");
}

#[test]
fn the_older_link_of_a_through_address_pages_on_past_the_last_row_shown() {
    let logs = scratch("through-older");
    let root = root_with_events(&children_four_to_a_day(60, &logs));
    let dashboard = Dashboard::start(&root, &["--listen", "127.0.0.1:0"]);
    let page =
        body_of(&dashboard.get(&format!("/?size=20&through={}", child_id_of(40)))).to_string();
    assert_eq!(history_numbers(&page).len(), 20);
    let href = older_href(&page).unwrap();
    assert_eq!(href, format!("/?size=20&before={}", child_id_of(40)));
    let older = body_of(&dashboard.get(&href)).to_string();
    assert_eq!(
        history_numbers(&older),
        (1020..1040).rev().collect::<Vec<_>>()
    );
}

#[test]
fn a_projects_through_history_keeps_every_request_and_pause_in_the_span_it_shows() {
    let logs = scratch("through-project-events");
    let mut events = children_four_to_a_day(60, &logs);
    // Fifty pauses ending, all within the hour after Child 10 starts, more than the size.
    for minute in 0..50 {
        events.push((
            1_767_225_600 + 10 * 6 * 3600 + 120 + minute * 60,
            Event::Resumed {
                project: "demo".into(),
            },
        ));
    }
    let root = root_with_events(&events);
    let dashboard = Dashboard::start(&root, &["--listen", "127.0.0.1:0"]);
    let page = body_of(&dashboard.get(&format!(
        "/?project=demo&size=20&through={}",
        child_id_of(10)
    )))
    .to_string();
    let rows = pill_texts(&page, "History");
    let resumed = rows
        .iter()
        .filter(|row| row.contains("Project resumed"))
        .count();
    assert_eq!(resumed, 50, "{rows:#?}");
}

#[test]
fn a_through_naming_no_child_renders_to_the_depth_cap_with_no_older_child() {
    let logs = scratch("through-unknown");
    let root = root_with_events(&children_four_to_a_day(30, &logs));
    let dashboard = Dashboard::start(&root, &["--listen", "127.0.0.1:0"]);
    let page =
        body_of(&dashboard.get(&format!("/?size=10&through={}", child_id_of(99)))).to_string();
    assert_eq!(
        history_numbers(&page),
        (1000..1030).rev().collect::<Vec<_>>()
    );
    assert_eq!(older_href(&page), None);
    let section = section_html(&page, "History");
    assert!(!section.contains("data-capped"), "{section}");
}

#[test]
fn a_through_naming_no_child_past_the_depth_cap_renders_to_the_cap_and_says_so() {
    let logs = scratch("through-unknown-capped");
    let root = root_with_events(&children_four_to_a_day(1005, &logs));
    let dashboard = Dashboard::start(&root, &["--listen", "127.0.0.1:0"]);
    let page =
        body_of(&dashboard.get(&format!("/?size=20&through={}", child_id_of(9999)))).to_string();
    assert_eq!(
        history_numbers(&page),
        (1005..2005).rev().collect::<Vec<_>>()
    );
    let section = section_html(&page, "History");
    assert!(section.contains("<p data-capped>"), "{section}");
    assert_eq!(
        older_href(&page).unwrap(),
        format!("/?size=20&before={}", child_id_of(5))
    );
}

#[test]
fn a_through_that_is_the_last_child_the_cap_allows_is_not_capped() {
    let logs = scratch("through-at-cap");
    let root = root_with_events(&children_four_to_a_day(1005, &logs));
    let dashboard = Dashboard::start(&root, &["--listen", "127.0.0.1:0"]);
    let page =
        body_of(&dashboard.get(&format!("/?size=20&through={}", child_id_of(5)))).to_string();
    assert_eq!(
        history_numbers(&page),
        (1005..2005).rev().collect::<Vec<_>>()
    );
    let section = section_html(&page, "History");
    assert!(!section.contains("data-capped"), "{section}");
    assert_eq!(
        older_href(&page).unwrap(),
        format!("/?size=20&before={}", child_id_of(5))
    );
}

#[test]
fn a_through_that_finished_after_every_child_of_a_before_page_is_dropped_for_a_plain_page() {
    let logs = scratch("through-finish-order");
    let mut events = children_four_to_a_day(1005, &logs);
    // Child 0 is the oldest by id but finishes after every other.
    events.retain(|(_, event)| !matches!(event, Event::ChildEnded { child: 0, .. }));
    events.push(history_ended(
        1_767_225_600 + 1005 * 6 * 3600,
        "demo",
        0,
        1000,
        "complete",
    ));
    events.sort_by_key(|(at, _)| *at);
    let root = root_with_events(&events);
    let dashboard = Dashboard::start(&root, &["--listen", "127.0.0.1:0"]);
    let page = body_of(&dashboard.get(&format!(
        "/?size=20&before={}&through={}",
        child_id_of(500),
        child_id_of(0)
    )))
    .to_string();
    assert_eq!(
        history_numbers(&page),
        (1480..1500).rev().collect::<Vec<_>>()
    );
    let section = section_html(&page, "History");
    assert!(!section.contains("data-capped"), "{section}");
    assert_eq!(
        older_href(&page).unwrap(),
        format!("/?size=20&before={}", child_id_of(480))
    );
}

/// These tests hand-write a status file, each pinning a shape the real writer never writes that
/// the status reader tolerates; a test may set that shape beside a written one it contrasts with.
mod hand_written_status {
    use super::*;

    type SlotSpec<'a> = (&'a str, Option<&'a str>, Option<u64>);

    /// A status document with `slots` as `(state, project, child)` triples.
    fn status_document(
        size: u64,
        slots: &[SlotSpec],
        children: serde_json::Value,
        leftovers: serde_json::Value,
    ) -> serde_json::Value {
        let slots: Vec<_> = slots
            .iter()
            .enumerate()
            .map(|(slot, (state, project, child))| {
                serde_json::json!({"slot": slot, "state": state, "project": project, "child": child})
            })
            .collect();
        serde_json::json!({
            "schema": 1,
            "at": "2026-01-02T03:04:05Z",
            "katabatic": {"spindriftVersion": "1.4.2", "build": "/nix/store/x-katabatic"},
            "pool": {"size": size, "slots": slots},
            "children": children,
            "leftovers": leftovers,
            "projects": [],
        })
    }

    /// The root page for a status document served from a scratch State root.
    fn root_page_of(document: &serde_json::Value) -> String {
        let file = scratch("ledger").join("status.json");
        fs::write(&file, serde_json::to_string(document).unwrap()).unwrap();
        root_page_for(&file)
    }

    fn root_page_written(at: &str) -> String {
        let mut document = status_document(
            1,
            &[("free", None, None)],
            serde_json::json!([]),
            serde_json::json!([]),
        );
        document["at"] = at.into();
        root_page_of(&document)
    }

    fn page_of_projects(name: &str, projects: serde_json::Value) -> String {
        let document = serde_json::json!({
            "schema": 1,
            "at": "2026-01-02T03:04:05Z",
            "katabatic": {"spindriftVersion": "1.4.2"},
            "pool": {"size": 1, "slots": []},
            "children": [],
            "leftovers": [],
            "projects": projects,
        });
        let status = scratch(name).join("input.json");
        fs::write(&status, document.to_string()).unwrap();
        page_for(&status, "/projects")
    }

    #[test]
    fn an_unreadable_status_time_carries_no_instant() {
        let page = root_page_written("not a time");
        assert!(page.contains("<p data-part=\"status-age\">"), "{page}");
        assert!(!page.contains("data-ago=\""), "{page}");
    }

    #[test]
    fn an_unreadable_status_time_is_said_so_and_escaped() {
        let page = root_page_written("<b>yesterday</b>");
        assert_eq!(
            status_age(&page),
            "Status written at an unreadable time: <b>yesterday</b>"
        );
        assert!(!page.contains("<b>yesterday"), "{page}");
    }

    #[test]
    fn an_unreadable_status_file_is_said_so_with_a_200_and_no_ledger() {
        let root = scratch("unreadable-status");
        fs::create_dir(root.join("status.json")).unwrap();
        assert_explained_instead_of_the_ledger(&root, "The status file cannot be read:");
    }

    #[test]
    fn an_unreadable_status_file_is_said_so_on_projects_in_place_of_the_cards() {
        let root = scratch("projects-unreadable");
        fs::create_dir(root.join("status.json")).unwrap();
        assert_projects_explained_instead_of_cards(&root, "The status file cannot be read:");
    }

    #[test]
    fn a_finished_child_opens_in_history_when_the_status_file_cannot_be_read() {
        let events = two_finished_work_children();
        let root = scratch("open-unreadable-status");
        fs::create_dir(root.join("status.json")).unwrap();
        seed_events(&root, &events);
        let page = root_page_of_root_at(&root, "/?open=01945f2c-0000-7000-8000-000000000002");
        let history = history_with_nested(&page);
        // The explanation renders above History, not inside it.
        let explanation = page
            .find("The status file cannot be read:")
            .unwrap_or_else(|| panic!("{page}"));
        assert!(
            explanation < page.find(&section_open("History")).unwrap(),
            "{page}"
        );
        assert!(
            !history.contains("The status file cannot be read:"),
            "{history}"
        );
        let logs = history
            .find("<ul aria-label=\"Logs\">")
            .unwrap_or_else(|| panic!("{page}"));
        assert!(logs > history.find(">#8 work<").unwrap(), "{history}");
        assert!(logs < history.find(">#7 work<").unwrap(), "{history}");
        assert!(
            history.contains("<span class=\"missing\">missing</span>"),
            "{history}"
        );
    }

    #[test]
    fn malformed_json_is_shown_raw_and_escaped() {
        let root = scratch("malformed-status");
        fs::write(root.join("status.json"), "{\"schema\": 1, <script>").unwrap();
        let dashboard = Dashboard::start(&root, &["--listen", "127.0.0.1:0"]);
        let response = dashboard.get("/");
        assert!(response.starts_with("HTTP/1.1 200"), "{response}");
        assert!(response.contains("not valid JSON"), "{response}");
        assert!(
            response.contains("<pre>{&quot;schema&quot;: 1, &lt;script&gt;</pre>"),
            "{response}"
        );
        assert!(!response.contains("<script>"), "{response}");
    }

    #[test]
    fn a_status_file_with_another_marker_is_explained_instead_of_the_ledger() {
        let root = scratch("another-marker");
        fs::copy(
            concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/tests/fixtures/dashboard/unknown-marker/status.json"
            ),
            root.join("status.json"),
        )
        .unwrap();
        assert_explained_instead_of_the_ledger(
            &root,
            "The status file is shown raw, not interpreted.",
        );
    }

    #[test]
    fn a_status_file_with_unknown_fields_renders_normally() {
        let fixture = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/fixtures/dashboard/unknown-field/status.json"
        );
        assert!(
            fs::read_to_string(fixture)
                .unwrap()
                .contains("futureSlotField")
        );
        assert_renders_headline_and_slots(std::path::Path::new(fixture));
    }

    #[test]
    fn a_status_file_with_another_marker_is_shown_raw() {
        let fixture = std::path::Path::new(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/fixtures/dashboard/unknown-marker/status.json"
        ));
        let page = root_page_for(fixture);
        assert!(page.contains(NOT_BUILT_FOR), "{page}");
        assert!(page.contains("<pre>"), "{page}");
        assert!(
            page.contains("&lt;b&gt;raw &amp; unescaped&lt;/b&gt;"),
            "{page}"
        );
        assert!(!page.contains("<b>raw"), "{page}");
        assert!(!page.contains("<table>"), "{page}");
        for label in ["Headline", "Slots", "Projects"] {
            assert!(!has_section(&page, label), "{label} in {page}");
        }
        assert!(has_section(&page, "Last 24 hours"), "{page}");
    }

    #[test]
    fn unknown_fields_and_held_causes_do_not_stop_the_project_cards() {
        let fixture = std::path::Path::new(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/fixtures/dashboard/unknown-field/status.json"
        ));
        let text = fs::read_to_string(fixture).unwrap();
        assert!(text.contains("futureProjectField"));
        assert!(text.contains("sleeping-on-it"));
        assert_renders_a_card_per_project(fixture);
        let page = page_for(fixture, "/projects");
        assert!(page.contains("sleeping-on-it"), "{page}");
    }

    #[test]
    fn a_status_file_with_another_marker_is_shown_raw_on_projects_too() {
        let fixture = std::path::Path::new(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/fixtures/dashboard/unknown-marker/status.json"
        ));
        let page = page_for(fixture, "/projects");
        assert!(page.contains(NOT_BUILT_FOR), "{page}");
        assert!(
            page.contains("&lt;b&gt;raw &amp; unescaped&lt;/b&gt;"),
            "{page}"
        );
        assert!(!page.contains("<b>raw"), "{page}");
        assert!(!page.contains("<table>"), "{page}");
        assert!(!page.contains(CARD), "{page}");
    }

    #[test]
    fn the_history_still_shows_when_the_status_file_cannot_be_shown() {
        let unknown_marker = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/fixtures/dashboard/unknown-marker/status.json"
        );
        for state in ["absent", "unreadable", "raw"] {
            let root = root_with_events(&[
                history_started(ago(20), "demo", 1, "work"),
                history_ended(ago(10), "demo", 1, 7, "complete"),
            ]);
            match state {
                "unreadable" => fs::create_dir(root.join("status.json")).unwrap(),
                "raw" => drop(fs::copy(unknown_marker, root.join("status.json")).unwrap()),
                _ => {}
            }
            let page = root_page_of_root(&root);
            let rows = pill_texts(&page, "History");
            assert_eq!(rows.len(), 1, "{state}: {page}");
            assert!(rows[0].contains("demo #7 work"), "{state}: {rows:?}");
            assert!(!has_section(&page, "Headline"), "{state}: {page}");
        }
    }

    #[test]
    fn a_known_held_cause_reads_as_a_sentence_and_an_unknown_one_shows_by_name() {
        let page = page_of_projects(
            "held-sentences",
            serde_json::json!([
                {
                    "name": "held",
                    "held": [
                        {"cause": "box"},
                        {"cause": "runtime", "reason": "needs <b>nix</b>"},
                        {"cause": "runtime", "reason": "ends with a stop."},
                        {"cause": "runtime"},
                        {"cause": "model-account"},
                        {"cause": "sleeping-on-it"},
                        {"cause": "<i>odd</i>"},
                        {}
                    ]
                }
            ]),
        );
        assert_eq!(
            facts_of(&page, "held"),
            [
                "Held until its Box is built.",
                "Held for its Runtime: needs &lt;b&gt;nix&lt;/b&gt;.",
                "Held for its Runtime: ends with a stop.",
                "Held for its Runtime.",
                "Held while its Model account waits out a limit.",
                "sleeping-on-it",
                "&lt;i&gt;odd&lt;/i&gt;",
                "unknown cause",
            ]
        );
    }

    #[test]
    fn a_foreign_claims_stamp_is_a_card_time_and_one_that_is_not_a_timestamp_is_escaped() {
        let page_stamped = |name: &str, query: &str, stamped: &str| {
            let document = serde_json::json!({
                "schema": 1,
                "at": "2026-01-02T03:04:05Z",
                "katabatic": {"spindriftVersion": "1.4.2"},
                "pool": {"size": 1, "slots": []},
                "children": [],
                "leftovers": [],
                "projects": [{
                    "name": "claimed",
                    "enabled": true,
                    "held": [{
                        "cause": "foreign-claim",
                        "issues": [{"kind": "work", "issue": "7"}],
                        "stampedAt": stamped
                    }]
                }],
            });
            let status = scratch(name).join("input.json");
            fs::write(&status, document.to_string()).unwrap();
            page_for(&status, &format!("/projects{query}"))
        };
        let page = page_stamped("stamp-time", "?tz=60", "2026-01-02T03:00:00Z");
        let time = timed(
            "2026-01-02T03:00:00Z",
            "2026-01-02 04:00:00",
            "Fri 2 Jan 04:00",
        );
        assert_eq!(
            facts_of(&page, "claimed"),
            [format!(
                "Held for a Foreign claim on work 7, stamped {time}."
            )]
        );
        let page = page_stamped("stamp-raw", "", "<soon>");
        assert_eq!(
            facts_of(&page, "claimed"),
            ["Held for a Foreign claim on work 7, stamped &lt;soon&gt;."]
        );
    }

    #[test]
    fn a_project_from_a_writer_before_weight_and_cap_shows_only_its_running() {
        let page = page_of_projects(
            "before-weight",
            serde_json::json!([{"name": "older", "enabled": true, "running": 2}]),
        );
        assert_eq!(facts_of(&page, "older"), ["running 2"]);
    }

    #[test]
    fn a_null_enabled_reads_as_an_enabled_project() {
        let mut document = status_document(
            1,
            &[("idle", None, None)],
            serde_json::json!([]),
            serde_json::json!([]),
        );
        document["projects"] = serde_json::json!([{"name": "unasked", "enabled": null}]);
        let page = root_page_of(&document);
        assert_eq!(pill_texts(&page, "Projects"), ["unasked idle"]);
    }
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
    let dashboard = dashboard_with_projects("api-live-projects", api_live_projects(), true);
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
                    "ends": 1_767_323_045,
                },
            },
            {
                "name": "partial", "enabled": true, "asleep": false, "held": [],
                "pause": { "made": null, "origin": null, "ends": 1_767_323_045 },
            },
        ])
    );
}

#[test]
fn the_live_resource_gives_a_hold_cause_or_pause_origin_it_has_no_case_for_as_unknown_with_its_word()
 {
    let root = scratch("api-live-unknown");
    fs::write(
        root.join(status::FILE),
        r#"{"schema":1,"at":"2026-01-02T03:04:05Z","projects":[{"name":"odd","enabled":true,
            "held":[
                {"cause":"from-the-future","see":"https://forge.test/x","since":"2026-01-02T03:04:05Z"},
                {"cause":7},
                {"cause":"see https://forge.test/<b>x</b>"},
                {"no":"cause"}
            ],
            "pause":{"made":"2026-01-02T00:00:00Z","origin":{"via":"pigeon","user":"grey"},
                     "ends":"2026-01-02T03:04:05Z"}}]}"#,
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
    assert_eq!(
        live["projects"][0]["pause"]["origin"],
        serde_json::json!({ "via": "unknown", "user": "grey" })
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
            "waiting": { "reset": 1_767_396_600 },
        }])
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
            "phase": null, "building": false, "ciWait": null, "waiting": null,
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
            "phase": null, "building": false, "ciWait": null, "waiting": null,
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
        assert_eq!(live["versions"].as_object().unwrap().len(), 2, "{live}");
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

/// The token in the app page's `katabatic-token` meta element, if it has one.
fn app_page_token(dashboard: &Dashboard) -> Option<String> {
    let page = body_of(&dashboard.get("/events")).to_string();
    let rest = page
        .split_once("<meta name=\"katabatic-token\" content=\"")?
        .1;
    Some(rest.split_once('"')?.0.to_string())
}

#[test]
fn with_actions_on_the_apps_page_carries_the_form_pages_token_in_a_meta_element() {
    let root = scratch("app-token");
    let _lock = katabatic::lock::acquire(&root).unwrap();
    let dashboard = dashboard_with_a_running_child(&root, true);
    let token = app_page_token(&dashboard).expect("no katabatic-token meta element");
    assert_eq!(token, page_token(&dashboard));
    let page = dashboard.get("/events");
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
